"""Observe Astra tab controls and window state using a disposable loopback session."""

import argparse
from contextlib import closing, contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

from hosted_gestures import loopback_webview, verify_candidate
from isolated_checks import check_desktop
from keyboard_nav import GuiThreadInfo
from msaa_live import (
    Long, Pointer, ROLE_PAGE_TAB, S_FALSE, S_OK, STATE_PRESSED, STATE_SELECTED, Variant,
    byref, check, child_id, client_for, method, require,
)
from smoke import PW_RENDERFULLCONTENT, SmokeFailure, VK_CONTROL, WM_CLOSE, bind, win_error
from tabflows import (
    FixtureHandler, TabFlows, FixtureServer, GA_ROOT, MK_LBUTTON, VK_ESCAPE,
    WM_CANCELMODE, WM_CHAR, WM_CONTEXTMENU, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    fixture_html, fixture_title, mouse_coordinates,
)
from titlebar import TitleBar
from wheel_live import IsolatedWheel, WEBVIEW_HOST_CLASS


WM_SETTEXT, WM_GETTEXT, WM_COMMAND = 0x000C, 0x000D, 0x0111
BM_GETCHECK, BM_CLICK = 0x00F0, 0x00F5
LB_GETCOUNT, LB_GETTEXT, LB_GETTEXTLEN, LB_SETCURSEL = 0x018B, 0x0189, 0x018A, 0x0186
STATE_BUSY, STATE_EXPANDED, STATE_COLLAPSED = 0x800, 0x200, 0x400
GROUP = "127.0.0.1"
FOLDER = "Loopback group bookmarks"
SPLIT_DROP_HINT_CLASS = "AstraSplitDropHint"
NEW_TAB = "New tab"
AUDIO_PAGE = 2
AUDIO_ROUTE = "/tabflows/audio/"
DUPLICATE_DRAFT = "?duplicate-draft"
AUDIO_FIXTURE = """<script>
let context;
const report = state => fetch('/tabflows/audio/' + state, {cache: 'no-store'});
document.addEventListener('click', async event => {
    if (!event.isTrusted || !navigator.userActivation.hasBeenActive) return;
    try {
        if (context) {
            await context.close();
            await report('stopped');
            return;
        }
        context = new AudioContext();
        await context.resume();
        const signal = context.createOscillator();
        signal.frequency.value = 437;
        const gain = context.createGain();
        gain.gain.value = 0.015;
        signal.connect(gain).connect(context.destination);
        signal.start();
        // Bound the output even if the native check stops before the second click.
        signal.stop(context.currentTime + 12);
        await report('playing');
    } catch {
        await report('failed');
    }
});
</script>"""


class SlowAsset(FixtureHandler):
    def do_GET(self):
        if self.path.startswith(AUDIO_ROUTE):
            state = self.path.removeprefix(AUDIO_ROUTE)
            if state not in ("playing", "stopped", "failed"):
                self.send_error(404)
                return
            with self.server.lock:
                self.server.audio_state = state
            self.respond("text/plain", "", "no-store")
            return
        if self.path == f"/tabflows/page/{AUDIO_PAGE:02d}":
            with self.server.lock:
                self.server.documents[AUDIO_PAGE] += 1
                revision = self.server.documents[AUDIO_PAGE]
            page = fixture_html(AUDIO_PAGE, revision).replace("</body>", AUDIO_FIXTURE + "</body>")
            self.respond("text/html; charset=utf-8", page, "no-store")
            return
        if self.path in ("/tabflows/page/01", f"/tabflows/page/01{DUPLICATE_DRAFT}"):
            # The regular route stays static for the suspension check.
            with self.server.lock:
                self.server.documents[1] += 1
                revision = self.server.documents[1]
            title = fixture_title(1, revision)
            draft = (
                "<textarea>Initial note</textarea><script>"
                "document.querySelector('textarea').value = 'Edited fixture note';</script>"
                if self.path.endswith(DUPLICATE_DRAFT)
                else ""
            )
            self.respond(
                "text/html; charset=utf-8",
                f'<!doctype html><link rel="icon" href="data:,"><title>{title}</title><h1>{title}</h1>{draft}',
                "no-store",
            )
            return
        if self.path == "/tabflows/asset/03":
            self.server.requested.set()
            self.server.release.wait(8)
        super().do_GET()


class LocalTabs(FixtureServer):
    def __init__(self):
        self.requested = threading.Event()
        self.release = threading.Event()
        self.audio_state = None
        # FixtureServer initializes the shared document, asset and ready counters.
        super().__init__()
        self.RequestHandlerClass = SlowAsset

    def url(self, page):
        url = super().url(page)
        return url.replace("127.0.0.1", "localhost") if page == 3 else url


@contextmanager
def local_tabs():
    with LocalTabs() as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.release.set()
            server.shutdown()
            worker.join()


def description(client, child):
    value = Pointer()
    try:
        status = method(client.obj, 12, Variant, ctypes.POINTER(Pointer))(
            client.obj, child_id(child), byref(value)
        )
        check(status, "accDescription", (S_OK, S_FALSE))
        return ctypes.wstring_at(value, client.string_length(value)) if value.value else ""
    finally:
        client.free_string(value)


def bounds(client, child):
    x, y, w, h = (Long() for _ in range(4))
    integer = ctypes.POINTER(Long)
    check(
        method(client.obj, 22, integer, integer, integer, integer, Variant)(
            client.obj, byref(x), byref(y), byref(w), byref(h), child_id(child)
        ),
        "accLocation",
    )
    return x.value, y.value, w.value, h.value


class TabsLive(TabFlows):
    def __init__(self, args, profile, server):
        super().__init__(args, profile, server)
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, point = wintypes.HWND, wintypes.POINT
        self.owner = bind(user32, "GetWindow", hwnd, hwnd, wintypes.UINT)
        self.screen_to_client = bind(
            user32, "ScreenToClient", wintypes.BOOL, hwnd, ctypes.POINTER(point)
        )
        self.screen_metric = bind(user32, "GetSystemMetrics", ctypes.c_int, ctypes.c_int)
        self.desktop_window = bind(user32, "GetDesktopWindow", hwnd)
        self.gui_thread_info = bind(
            user32, "GetGUIThreadInfo", wintypes.BOOL, wintypes.DWORD, ctypes.POINTER(GuiThreadInfo)
        )
        self.dialog_item = bind(user32, "GetDlgItem", hwnd, hwnd, ctypes.c_int)
        self.set_window_pos = bind(
            user32, "SetWindowPos", wintypes.BOOL, hwnd, hwnd,
            ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.UINT,
        )

    def passed(self, name, detail):
        self.checks[name] = {"status": "passed", "detail": detail}
        print(f"PASS  {name}", flush=True)

    def case(self, name, action):
        try:
            action()
        except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
            self.checks[name] = {"status": "failed", "detail": str(error)}
            print(f"FAIL  {name}: {error}", file=sys.stderr, flush=True)
            if dialog := self.window("#32770"):
                self.browser.post(dialog, WM_CLOSE)
                self.wait("the case's owned dialog to dismiss", lambda: not self.browser.owns(dialog))
            self.browser.post(self.frame, WM_CANCELMODE)

    def rows(self, kind):
        path = self.profile / "profiles" / "Default" / "session.sqlite3"
        if not path.is_file():
            return []
        with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=0.1)) as db:
            return [
                (owner, json.loads(payload))
                for owner, payload in db.execute(
                    "SELECT owner, payload FROM session_rows WHERE kind = ? ORDER BY owner, position",
                    (kind,),
                )
            ]

    def layout(self):
        with client_for(self, self.frame) as client:
            return {
                client.name(child): (
                    client.integer(13, "accRole", child),
                    client.integer(14, "accState", child),
                )
                for child in client.children()
            }

    def control(self, client, label):
        matches = [child for child in client.children() if client.name(child).startswith(label)]
        require(len(matches) == 1, f"Expected one native control matching {label!r}: {matches}")
        return matches[0]

    def invoke(self, label):
        with client_for(self, self.frame) as client:
            client.invoke(self.control(client, label))

    def tab_name(self, page):
        if page == 1:
            with self.server.lock:
                revision = self.server.documents[page]
            return fixture_title(page, revision)
        ready = self.server.observed(page)
        require(ready is not None, f"Fixture page {page} has not completed navigation")
        return fixture_title(page, ready.document)

    def active(self, page):
        if page != 1:
            return super().active(page)

        def loaded():
            title = self.tab_name(page)
            if self.browser.state(self.frame) != (f"{title} \u2014 Astra", self.server.url(page)):
                return None
            role, state = self.layout().get(title, (0, 0))
            return role == ROLE_PAGE_TAB and not state & STATE_BUSY

        return self.wait("the static fixture in a finished native tab", loaded)

    def tab_rect(self, page, frame=None):
        with client_for(self, frame or self.frame) as client:
            child = client.find(client.children(), self.tab_name(page), ROLE_PAGE_TAB)
            return bounds(client, child)

    def control_rect(self, label):
        with client_for(self, self.frame) as client:
            return client.location(self.control(client, label))

    def window(self, cls, *, title=None, exclude=None):
        matches = []

        @self.native.enumerator
        def visit(hwnd, _):
            if hwnd != exclude and self.browser.owns(hwnd) and self.native.visible(hwnd):
                name = ctypes.create_unicode_buffer(64)
                self.native.class_name(hwnd, name, len(name))
                if name.value == cls:
                    if title is None:
                        matches.append(hwnd)
                    elif self.owner(hwnd, 4) == self.frame:  # GW_OWNER
                        caption = ctypes.create_unicode_buffer(256)
                        self.native.window_title(hwnd, caption, len(caption))
                        if caption.value == title:
                            matches.append(hwnd)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return matches[0] if len(matches) == 1 else None

    def menu(self, mnemonic, item=None, *, tab=None, confirm=False):
        if tab is None:
            self.invoke("Astra menu")
        else:
            x, y, w, h = self.tab_rect(tab)
            self.browser.post(
                self.frame, WM_CONTEXTMENU, self.frame, mouse_coordinates((x + w // 2, y + h // 2))
            )
        root = self.wait("an owned native menu", self.popup)
        self.browser.post(root, WM_CHAR, ord(mnemonic), 1)
        if item is not None:
            child = self.wait("an owned native submenu", lambda: self.window("#32768", exclude=root))
            self.browser.post(child, WM_CHAR, ord(item), 1)
            if confirm:
                # The W mnemonic highlights the first of two matches.
                self.browser.key(child, 0x0D)  # VK_RETURN
        self.wait("the native menus to dismiss", lambda: not self.popup() and not self.window("#32768", exclude=root))

    def dialog(self, title):
        return self.wait(title, lambda: self.window("#32770", title=title))

    def item(self, dialog, identifier):
        control = self.dialog_item(dialog, identifier)
        require(control and self.browser.owns(control) and self.native.visible(control),
                f"Dialog control {identifier} is missing or hidden")
        return control

    def control_text(self, control):
        value = ctypes.create_unicode_buffer(512)
        self.browser.send(control, WM_GETTEXT, len(value), value)
        return value.value

    def dialog_text(self, dialog):
        edit = self.native.find_child(dialog, None, "Edit", None)
        return self.control_text(edit) if edit else ""

    def submit(self, title, text):
        dialog = self.dialog(title)
        edit = self.native.find_child(dialog, None, "Edit", None)
        require(edit, f"{title!r} has no edit control")
        value = ctypes.create_unicode_buffer(text)
        require(self.browser.send(edit, WM_SETTEXT, 0, value), f"Could not type in {title!r}")
        self.browser.post(dialog, WM_COMMAND, 1)  # IDOK

    def choose_only_match(self, title, expected_prefix):
        dialog = self.dialog(title)
        results = self.native.find_child(dialog, None, "ListBox", None)
        require(results, f"{title!r} has no results list")
        count = self.browser.send(results, LB_GETCOUNT, 0, ctypes.c_int())
        require(count == 1, f"Expected exactly one filtered result, found {count}")
        size = self.browser.send(results, LB_GETTEXTLEN, 0, ctypes.c_int())
        require(0 < size < 1024, f"Unexpected result label length {size}")
        label = ctypes.create_unicode_buffer(size + 1)
        require(self.browser.send(results, LB_GETTEXT, 0, label) == size, "Could not read the search result")
        require(label.value.startswith(expected_prefix), f"Search returned {label.value!r}")
        require(self.browser.send(results, LB_SETCURSEL, 0, ctypes.c_int()) == 0, "Could not select the search result")
        self.browser.post(dialog, WM_COMMAND, 1)  # IDOK
        return label.value

    def loading(self):
        self.browser.key(self.frame, ord("T"), VK_CONTROL)
        self.wait("a blank third tab", lambda: self.browser.state(self.frame) == ("New tab \u2014 Astra", ""))
        self.browser.navigate(self.frame, self.server.url(3))
        try:
            self.wait("the third page to request its blocked asset", self.server.requested.is_set)

            def loading_tab():
                layout = self.layout()
                if not any(name.startswith("Stop loading") for name in layout):
                    return None
                mask = STATE_SELECTED | STATE_BUSY
                return next(
                    (name for name, (role, state) in layout.items() if role == ROLE_PAGE_TAB and state & mask == mask),
                    None,
                )

            title = self.wait("a busy native tab and Stop loading control", loading_tab)
            require(self.server.observed(3) is None, "The gated page already reported pageshow")
        finally:
            self.server.release.set()

        self.active(3)
        final = self.layout()
        require(not final[self.tab_name(3)][1] & STATE_BUSY, "Finished tab still reports busy")
        require(any(name.startswith("Reload") for name in final), "Reload did not return after loading")
        self.passed("Tab loading indicator", {"busy_tab": title, "completed_tab": self.tab_name(3)})

    def tab_description(self, title):
        with client_for(self, self.frame) as client:
            return description(client, client.find(client.children(), title, ROLE_PAGE_TAB))

    def audio_crop(self):
        x, y, width, height = self.tab_rect(AUDIO_PAGE)
        outer = wintypes.RECT()
        if not self.native.window_rect(self.frame, byref(outer)):
            raise win_error("GetWindowRect")
        dpi = self.get_dpi(self.frame)
        # The ordinary horizontal tab paints a 20-DIP speaker slot before the close button.
        right = x + width - outer.left - (6 * dpi + 48) // 96 - (24 * dpi + 48) // 96
        left = right - (20 * dpi + 48) // 96
        top = y - outer.top + height // 4
        bottom = y - outer.top + height - height // 4
        capture = self.browser.capture(self.frame, PW_RENDERFULLCONTENT, top_height=bottom)
        require(0 <= left < right <= capture.width and 0 <= top < bottom <= capture.height,
                "The tab's speaker mark is outside the captured frame")
        return tuple(
            capture.pixels[offset:offset + 3]
            for row in range(top, bottom)
            for offset in range((row * capture.width + left) * 4, (row * capture.width + right) * 4, 4)
        )

    def audio_indicator(self):
        title = self.tab_name(AUDIO_PAGE)
        quiet_title = self.tab_name(1)
        hosted = self.args.hosted_display
        if hosted:
            from permissions_live import HostedPermissionInput

            input_target = HostedPermissionInput()
            self.browser.require_owned(self.frame)
            if input_target.foreground() != self.frame:
                input_target.activate(self.frame)
            self.wait("the owned audio fixture to gain foreground", lambda: input_target.foreground() == self.frame)
        else:
            input_target = IsolatedWheel()

        def selected():
            role, state = self.layout().get(title, (0, 0))
            return role == ROLE_PAGE_TAB and state & (STATE_SELECTED | STATE_BUSY) == STATE_SELECTED

        self.wait("the selected audio fixture to finish loading", selected)

        def click_fixture():
            target, point = self.wait("the fixture's owned WebView2 render widget",
                                      lambda: input_target.target(self.browser, self.frame))
            if hosted:
                require(input_target.foreground() == self.frame, "The audio fixture lost its owned foreground frame")
                self.check_drag_point(self.frame, (point.x, point.y))
            if not self.screen_to_client(target, byref(point)):
                raise win_error("ScreenToClient(audio fixture)")
            coords = mouse_coordinates((point.x, point.y))
            for message in (WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP):
                flags = MK_LBUTTON if message == WM_LBUTTONDOWN else 0
                if not self.native.post_message(target, message, flags, coords):
                    raise win_error("PostMessageW(audio fixture)")

        def observe(label, fixture_state, accept):
            def visible():
                with self.server.lock:
                    state = self.server.audio_state
                require(state != "failed", "The fixture could not start or stop its Web Audio signal")
                if state != fixture_state or self.tab_description(title) != label:
                    return None
                require(self.tab_description(quiet_title) == "", "The silent tab reported an audio status")
                pixels = self.audio_crop()
                return pixels if accept(pixels) else None

            return self.wait(f"tab description {label!r} and its corresponding speaker pixels", visible,
                             diagnostic=lambda: {"fixture": self.server.audio_state,
                                                 "description": self.tab_description(title)})

        def changes(before, after):
            require(len(before) == len(after), "The tab changed size during the audio check")
            return sum(a != b for a, b in zip(before, after))

        silent = observe("", None, bool)
        click_fixture()
        playing = observe("Audio playing", "playing", lambda crop: changes(silent, crop) >= 4)
        self.menu("m", tab=AUDIO_PAGE)
        muted = observe("Muted", "playing", lambda crop: changes(playing, crop) >= 4
                        and changes(silent, crop) >= 4)
        self.menu("m", tab=AUDIO_PAGE)
        observe("Audio playing", "playing", lambda crop: crop == playing)
        click_fixture()
        observe("", "stopped", lambda crop: crop == silent)
        self.passed("Tab audio indicator", {
            "tab": title,
            "observed_descriptions": ["", "Audio playing", "Muted", "Audio playing", ""],
            "changed_speaker_pixels": {"silent_to_playing": changes(silent, playing),
                                       "playing_to_muted": changes(playing, muted)},
            "silent_neighbor": quiet_title,
        })

    def sleeping(self):
        title = self.tab_name(1)
        self.menu("y", "s", tab=1)  # Tab memor&y → &Sleep tab

        def suspended():
            if refusal := self.window("#32770", title="Suspend tab"):
                raise SmokeFailure(self.dialog_text(refusal) or "Astra refused to suspend the static fixture")
            text = self.tab_description(title)
            return text if text.startswith("Sleeping") else None

        sleeping = self.wait("the tab's Sleeping description", suspended, diagnostic=lambda: self.tab_description(title))
        self.active(3)
        self.passed("Tab suspension indicator", {"tab": title, "description": sleeping})

    def search(self):
        title = self.tab_name(1)
        self.invoke("Search tabs")
        dialog = self.dialog("Search tabs")
        edit = self.native.find_child(dialog, None, "Edit", None)
        value = ctypes.create_unicode_buffer("tAb fLoW 01 /tabflows/page/01")
        require(edit and self.browser.send(edit, WM_SETTEXT, 0, value), "Could not filter tabs")
        result = self.choose_only_match("Search tabs", title)
        self.active(1)
        self.wait("the selected tab to stop reporting Sleeping", lambda: not self.tab_description(title).startswith("Sleeping"))
        self.passed("Tab search", {"filtered_result": result, "selected_url": self.server.url(1)})

    def group(self):
        self.menu("t", "o")  # &Tabs and workspaces → &Organize tabs by site
        suggestions = self.dialog("Suggested tab groups")
        require(not self.rows(5), "Opening the suggestions created a group before approval")
        self.browser.post(suggestions, WM_CLOSE)
        self.wait("the canceled suggestions to close", lambda: not self.window("#32770", title="Suggested tab groups"))
        require(not self.rows(5), "Canceling the suggestions created a group")

        self.menu("t", "o")
        self.choose_only_match("Suggested tab groups", f"{GROUP}  ·  2 tabs")
        review = self.dialog("Create tab group?")
        text = self.dialog_text(review)
        for page in (1, 2):
            require(self.server.url(page) in text, f"The review omitted page {page}")
        self.browser.post(review, WM_COMMAND, 1)  # IDOK

        def saved_group(collapsed):
            groups = [group for _, group in self.rows(5)]
            return groups[0] if len(groups) == 1 and groups[0]["collapsed"] == collapsed else None

        group = self.wait("one approved tab group", lambda: saved_group(False))
        require(group["name"] == GROUP, f"Unexpected group {group}")
        members = [tab["url"] for _, tab in self.rows(4) if tab["group"] == group["id"]]
        require(members == [self.server.url(page) for page in (1, 2)], f"Wrong group membership {members}")
        self.case("Colored tab group", lambda: self.group_color(group, members))
        self.case("Collapsible tab group", lambda: self.group_fold(saved_group))
        self.case("Group bookmarking", lambda: self.group_bookmarks(members))

    def group_color(self, group, members):
        title = TitleBar(self, self.frame)
        observed = []

        def painted():
            tabs = [self.tab_rect(page) for page in (1, 2)]
            chip_x, _, chip_width, _ = self.control_rect(f"{GROUP} group")
            origin_x, origin_y, _, _ = title.bounds(self.frame)
            # The sample starts inside the chip's rail and crosses both tabs and their gap.
            left = chip_x + chip_width // 2 - origin_x
            right = tabs[-1][0] + tabs[-1][2] // 2 - origin_x
            bottom = tabs[0][1] - origin_y
            top = bottom - title.px(3)
            observed.clear()
            for flags in (PW_RENDERFULLCONTENT, 0):
                strip_bottom = max(y + height for _, y, _, height in tabs) - origin_y
                capture = self.browser.capture(self.frame, flags, top_height=strip_bottom)
                require(0 <= left < right <= capture.width and 0 <= top < bottom <= capture.height,
                        "The group rail is outside the owned capture")
                for row in range(top, bottom):
                    start = (row * capture.width + left) * 4
                    pixels = capture.pixels[start:start + (right - left) * 4]
                    blue, green, red = pixels[:3]
                    # Blue is the first automatic color. Astra can adjust its contrast for the theme.
                    matching = sum(pixels[offset:offset + 3] == pixels[:3] for offset in range(0, len(pixels), 4))
                    sample = {"flags": flags, "row": row, "rgb": (red, green, blue), "pixels": matching}
                    observed.append(sample)
                    if blue > max(red, green) + 25 and matching == right - left:
                        capture.save(self.args.out / "tab-group-strip.png")
                        return sample
            return None

        pixels = self.wait("the blue rail to span the chip, both tabs and their gaps", painted,
                           diagnostic=lambda: observed)
        self.passed("Colored tab group", {"color": group["color"], "painted_tabs": members, "pixels": pixels})

    def group_fold(self, saved_group):
        label = f"{GROUP} group"
        second = self.tab_name(2)
        before = self.layout()
        require(second in before and before[label][1] & STATE_EXPANDED, "Group was not initially expanded")
        self.invoke(label)

        def folded():
            current = self.layout()
            return second not in current and current[label][1] & STATE_COLLAPSED and saved_group(True)

        self.wait("the collapsed group to hide its inactive member", folded)
        self.invoke(label)

        def expanded():
            current = self.layout()
            return second in current and current[label][1] & STATE_EXPANDED and saved_group(False)

        self.wait("the re-expanded group to show both members", expanded)
        self.passed("Collapsible tab group", {"group": GROUP, "hidden_then_restored": second})

    def group_bookmarks(self, members):
        self.invoke(self.tab_name(1))
        self.active(1)
        self.menu("t", "b")  # &Tabs and workspaces → &Bookmark tab group
        self.submit("Bookmark tab group", FOLDER)

        def confirmation():
            dialog = self.window("#32770", title="Bookmark tab group")
            return dialog if dialog and self.dialog_text(dialog) == f"{len(members)} new bookmarks saved." else None

        saved = self.wait("the bookmark confirmation", confirmation)
        self.browser.post(saved, WM_COMMAND, 1)  # Close

        def bookmarked():
            links = [link for _, link in self.rows(10)]
            return links if len(links) == len(members) else None

        links = self.wait("group bookmark rows", bookmarked)
        require({(link["folder"], link["url"]) for link in links} == {(FOLDER, url) for url in members}, f"Wrong group bookmarks {links}")
        self.passed("Group bookmarking", {"folder": FOLDER, "links": members})

    def edit_group_chip(self, name):
        x, y, width, height = self.control_rect(f"{name} group")
        point = (x + width // 2, y + height // 2)
        self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, mouse_coordinates(point))
        editor = self.dialog("Edit tab group")
        title = TitleBar(self, self.frame)
        left, top, right, bottom = title.bounds(editor)
        gap = min(abs(top - y - height), abs(y - bottom))
        require(left < x + width and x < right and gap <= title.px(24),
                "The group editor did not open beside its chip")
        require(self.control_text(self.item(editor, 101)) == name, "The group chip opened the wrong editor")
        return editor

    def group_editor(self):
        initial_tabs = [(tab["id"], tab["group"]) for tab in self.committed_tabs()]
        member = next((tab for tab in self.committed_tabs() if tab["url"] == self.server.url(3)), None)
        require(member and member["group"] is None, "The third fixture tab should start ungrouped")
        original, renamed = "Reading list", "Research queue"

        def write_name(dialog, text):
            require(self.browser.send(self.item(dialog, 101), WM_SETTEXT, 0, ctypes.create_unicode_buffer(text)),
                    "Could not enter the group name")

        def choose_color(dialog, control_id, label):
            swatch = self.item(dialog, control_id)
            require(self.control_text(swatch) == label, f"Expected a {label} group swatch")
            self.browser.post(swatch, BM_CLICK)
            self.wait(f"the {label} swatch to be selected",
                      lambda: self.control_text(self.item(dialog, 102)) == label
                      and self.browser.send(swatch, BM_GETCHECK, 0, ctypes.c_int()) == 1)

        def saved(name, color):
            group = next((group for owner, group in self.rows(5) if owner == 0 and group["name"] == name), None)
            if not group or group["color"] != color or f"{name} group" not in self.layout():
                return None
            membership = [tab["id"] for tab in self.committed_tabs() if tab["group"] == group["id"]]
            return group if membership == [member["id"]] else None

        self.menu("g", "n", tab=3)  # Add tab to &group → &New group…
        create = self.dialog("New tab group")
        write_name(create, original)
        choose_color(create, 116, "Green")
        self.browser.post(self.item(create, 1), BM_CLICK)
        group = self.wait("the named group, color and member in the session and strip",
                          lambda: saved(original, "#477B35"))

        editor = self.edit_group_chip(original)
        require(self.control_text(self.item(editor, 102)) == "Green", "The editor lost the current color")
        write_name(editor, renamed)
        choose_color(editor, 111, "Purple")
        self.browser.key(self.item(editor, 101), 0x0D)  # Enter saves the inline editor
        updated = self.wait("the renamed and recolored group", lambda: saved(renamed, "#8B54C1"))
        require(updated["id"] == group["id"], "Editing replaced the original group")
        require(f"{original} group" not in self.layout(), "The old group name still appears in the tab strip")

        editor = self.edit_group_chip(renamed)
        require(self.control_text(self.item(editor, 102)) == "Purple", "The selected swatch was not saved")
        self.browser.capture(editor, PW_RENDERFULLCONTENT).save(self.args.out / "tab-group-editor.png")
        self.browser.post(self.item(editor, 122), BM_CLICK)
        self.wait("the group to disappear while its tab and existing groups remain",
                  lambda: f"{renamed} group" not in self.layout()
                  and all(saved_group["id"] != group["id"] for _, saved_group in self.rows(5))
                  and [(tab["id"], tab["group"]) for tab in self.committed_tabs()] == initial_tabs)
        self.passed("Tab group editor", {"group_id": group["id"], "tab_id": member["id"],
                                          "name": renamed, "color": updated["color"], "ungrouped": True})

    def chrome_spacing(self, *, vertical, compact):
        titlebar = TitleBar(self, self.frame)
        px = titlebar.px
        navigation_lanes = (
            ("Back", "Forward", "Reload", "Home"),
            ("Extensions", "Bookmarks", "Downloads", "Profiles", "Astra menu"),
        )
        names = set(navigation_lanes[0] + navigation_lanes[1])
        tabs, group_chips, navigation = [], [], {}
        new_tab = None
        with client_for(self, self.frame) as client:
            for child in client.children():
                if client.integer(13, "accRole", child) == ROLE_PAGE_TAB:
                    tabs.append(bounds(client, child))
                    continue
                name = client.name(child).partition("  (")[0]
                require(
                    name not in ("Split view", "Enter split view", "Exit split view"),
                    f"Unexpected split control in the toolbar: {name}",
                )
                if name == "New tab":
                    require(new_tab is None, "Duplicate New tab button")
                    new_tab = bounds(client, child)
                elif name in names:
                    require(name not in navigation, f"Duplicate navigation control {name}")
                    navigation[name] = bounds(client, child)
                elif name == f"{GROUP} group":
                    group_chips.append(bounds(client, child))

        require(len(tabs) >= 2 and new_tab is not None, "Expected at least two tabs and New tab")
        require(
            {"Back", "Reload", "Astra menu"} <= navigation.keys(),
            f"Missing navigation controls: {navigation}",
        )
        axis = int(vertical)
        tabs.sort(key=lambda rect: rect[axis])
        strip = [*tabs, new_tab]
        require(len({rect[1 - axis] for rect in strip}) == 1, f"Misaligned tab strip: {strip}")
        tab_gaps = [b[axis] - a[axis] - a[axis + 2] for a, b in zip(strip, strip[1:])]
        expected_gap = px(4)
        require(
            tab_gaps == [expected_gap] * len(tabs),
            f"Expected {expected_gap}px between tabs and before New tab, got {tab_gaps}",
        )

        side = px(30 if compact else 34)
        require(
            all(r[2:] == (side, side) for r in navigation.values()),
            f"Expected {side}px square navigation controls, got {navigation}",
        )
        require(
            len({r[1] for r in navigation.values()}) == 1,
            f"Misaligned navigation row: {navigation}",
        )
        nav_gaps = []
        for lane in navigation_lanes:
            visible = [name for name in lane if name in navigation]
            row = [navigation[name] for name in visible]
            gaps = [b[0] - a[0] - a[2] for a, b in zip(row, row[1:])]
            require(all(gap == px(2) for gap in gaps), f"Uneven navigation gaps for {visible}: {gaps}")
            nav_gaps.append({"controls": visible, "gaps_px": gaps})
        spacing = {"dpi": titlebar.dpi, "tab_gaps_px": tab_gaps, "navigation_lanes": nav_gaps}
        if vertical:
            origin_x, origin_y = titlebar.screen_point(0, 0)
            toolbar_height = px(40 if compact else 46)
            back_left = navigation["Back"][0]
            first_item = min([*tabs, *group_chips], key=lambda rect: rect[1])
            margins = {
                "client_left_to_tabs_px": tabs[0][0] - origin_x,
                "toolbar_bottom_to_first_item_px": first_item[1] - origin_y - toolbar_height,
                "tabs_to_back_button_px": [back_left - x - width for x, _, width, _ in strip],
            }
            expected = {
                "client_left_to_tabs_px": px(6),
                "toolbar_bottom_to_first_item_px": px(4),
                "tabs_to_back_button_px": [px(6) + px(8)] * len(strip),
            }
            require(margins == expected, f"Sidebar margins {margins}, expected {expected}")
            spacing["sidebar_margins"] = margins
        return spacing

    def settings(self):
        sidebar = "Keep tab sidebar collapsed"

        def sidebar_pressed(pressed):
            control = self.layout().get(sidebar)
            return control is not None and bool(control[1] & STATE_PRESSED) == pressed

        spacing = {"horizontal": self.chrome_spacing(vertical=False, compact=False)}
        self.invoke("Vertical tabs")
        self.wait("an expanded vertical sidebar", lambda: sidebar_pressed(False))
        expanded = self.tab_rect(1)
        spacing["vertical"] = self.chrome_spacing(vertical=True, compact=False)
        self.invoke(sidebar)
        self.wait("a collapsed vertical sidebar", lambda: sidebar_pressed(True))
        try:
            collapsed = self.tab_rect(1)
            require(collapsed[2] < expanded[2] // 2, f"The sidebar did not shrink: {expanded} → {collapsed}")
            spacing["vertical_collapsed"] = self.chrome_spacing(vertical=True, compact=False)
        finally:
            self.invoke(sidebar)
            self.wait("the sidebar to recover the original width",
                      lambda: sidebar_pressed(False) and self.tab_rect(1) == expanded)
        self.passed("Collapsible vertical sidebar", {"expanded_px": expanded[2], "collapsed_px": collapsed[2]})

        self.menu("v", "c")  # &View → &Compact mode

        def compact_rect():
            current = self.tab_rect(1)
            return current if current[2] < expanded[2] and current[3] < expanded[3] else None

        compact = self.wait("a shorter and narrower compact tab", compact_rect)
        spacing["vertical_compact"] = self.chrome_spacing(vertical=True, compact=True)
        self.menu("v", "c")
        self.wait("the ordinary tab bounds to return", lambda: self.tab_rect(1) == expanded)
        self.passed("Compact tab layout", {"normal_px": expanded[2:], "compact_px": compact[2:]})
        self.invoke("Vertical tabs")
        self.wait("horizontal tabs to be visible",
                  lambda: sidebar not in self.layout() and self.tab_rect(1)[2] > self.tab_rect(1)[3])
        self.passed("Consistent chrome spacing", spacing)

    def other_frame(self):
        frames = self.browser.frames()
        return next((frame for frame in frames if frame != self.frame), None) if len(frames) == 2 else None

    def window_transfers(self):
        url = self.server.url(3)
        initial = self.rows(4)
        require(len(initial) == 3 and all(owner == 0 for owner, _ in initial), "Expected three tabs in the original window")
        tab_id = next(tab["id"] for _, tab in initial if tab["url"] == url)
        self.menu("v", "n", tab=3)  # Mo&ve tab → Move to a &new window
        detached = self.wait("the detached native frame", self.other_frame)
        self.wait("the detached page to appear in the second frame", lambda: self.secondary_at(detached, 3))

        def detached_tab():
            rows = self.rows(4)
            ids = {(owner, tab["id"]) for owner, tab in rows}
            wanted = {(int(tab["id"] == tab_id), tab["id"]) for _, tab in initial}
            return len(rows) == 3 and ids == wanted

        self.wait("the same tab ID to be committed in the second window", detached_tab)
        self.passed("Detach to a new window", {"url": url, "tab_id": tab_id})

        self.browser.post(detached, WM_CLOSE)
        self.wait("the detached frame to close", lambda: self.browser.frames() == [self.frame])
        self.wait("the detached tab to enter the closed-window archive", lambda: any(tab["id"] == tab_id for _, tab in self.rows(8)))
        # Both Reopen Window and Workspaces use the W mnemonic in this submenu.
        self.menu("t", "w", confirm=True)
        reopened = self.wait(
            "the reopened native frame", self.other_frame,
            diagnostic=lambda: {"state": self.browser.state(self.frame), "open": self.rows(3), "closed": self.rows(7)},
        )
        self.wait("the reopened window to show its fixture", lambda: self.secondary_at(reopened, 3))
        self.wait("the archived tab ID to restore in a second window", detached_tab)
        self.passed("Reopen closed window", {"restored_tab_id": tab_id, "restored_url": url})

        self.move_to_original(reopened)
        self.active(3)
        self.wait("the empty source window to disappear", lambda: self.browser.frames() == [self.frame])

        def transferred():
            rows = self.rows(4)
            return len(rows) == 3 and {(owner, tab["id"]) for owner, tab in rows} == {(0, tab["id"]) for _, tab in initial}

        self.wait("the original tab IDs to be committed in the destination window", transferred)
        self.passed("Move tab between windows", {"moved_tab_id": tab_id, "destination_url": url})

    def secondary_at(self, frame, page):
        expected = (f"{self.tab_name(page)} \u2014 Astra", self.server.url(page))
        return self.browser.state(frame) == expected

    def place_drag_frames(self, *frames):
        # Keep the owned frames visible without activating or changing desktop.
        width = self.screen_metric(0) // 2 - 24  # SM_CXSCREEN
        height = min(560, self.screen_metric(1) - 80)  # SM_CYSCREEN
        require(width >= 400 and height >= 320, "The isolated desktop is too small for two visible Astra frames")
        for index, frame in enumerate(frames):
            self.browser.require_owned(frame)
            x = 12 + index * (width + 24)
            if not self.set_window_pos(frame, None, x, 30, width, height, 0x0014):
                raise win_error("SetWindowPos")
        return width, height

    def check_drag_point(self, frame, screen):
        hit = self.window_from_point(wintypes.POINT(*screen))
        if frame is None:
            require(hit in (None, self.desktop_window()), "The tear-off point is covered on the isolated desktop")
        else:
            self.browser.require_owned(frame)
            require(hit and self.root_window(hit, GA_ROOT) == frame, "An owned drag surface is covered")

    def drag_coordinates(self, frame, screen):
        point = wintypes.POINT(*screen)
        if not self.screen_to_client(frame, byref(point)):
            raise win_error("ScreenToClient")
        return mouse_coordinates((point.x, point.y))

    def start_drag(self, source, page, finish, destination=None):
        return self.drag_from(source, self.tab_rect(page, source), finish, destination)

    def drag_from(self, source, tab, finish, destination):
        x, y, width, height = tab
        start = (x + width // 2, y + height // 2)
        self.check_drag_point(source, start)
        self.check_drag_point(destination, finish)

        end = self.drag_coordinates(source, finish)
        self.browser.post(source, WM_LBUTTONDOWN, MK_LBUTTON, self.drag_coordinates(source, start))
        self.browser.post(source, WM_MOUSEMOVE, MK_LBUTTON, end)
        return end

    def drag_capture(self, frame):
        self.browser.require_owned(frame)
        thread = self.native.window_pid(frame, None)
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not thread or not self.gui_thread_info(thread, byref(info)):
            raise win_error("GetGUIThreadInfo for the owned drag frame")
        return info.capture == frame

    def split_edge_drag(self):
        frame = self.frame
        title = TitleBar(self, frame)
        width = min(title.px(1080), self.screen_metric(0) - 48)
        height = min(title.px(620), self.screen_metric(1) - 80)
        require(width >= title.px(700) and height >= title.px(320),
                "The isolated desktop is too small for two split panes")
        if not self.set_window_pos(frame, None, 24, 30, width, height, 0x0014):
            raise win_error("SetWindowPos for the split drag frame")
        original = {tab["url"]: tab["id"] for _, tab in self.rows(4)}
        tabs = {page: original.get(self.server.url(page)) for page in (1, 2)}
        require(all(tabs.values()), "Missing original split fixture tab IDs")

        def panes(left, right=None):
            require(self.browser.frames() == [frame], "Splitting changed the number of windows")
            require(not self.window("#32770"), "Splitting opened a modal dialog")
            window = self.rows(3)
            if len(window) != 1 or (window[0][1]["active"], window[0][1]["split"]) != (
                tabs[left], tabs.get(right)
            ):
                return None
            if self.browser.state(frame)[1] != self.server.url(left):
                return None
            hosts = []
            child = None
            while child := self.native.find_child(frame, child, WEBVIEW_HOST_CLASS, None):
                if self.browser.owns(child) and self.native.visible(child):
                    hosts.append((title.bounds(child), child))
            hosts.sort()
            if len(hosts) != (1 if right is None else 2):
                return None
            if any(min(x1 - x0, y1 - y0) < 100 for (x0, y0, x1, y1), _ in hosts):
                return None
            if right is not None:
                (left_bounds, _), (right_bounds, _) = hosts
                if left_bounds[2] > right_bounds[0] or abs(left_bounds[1] - right_bounds[1]) > 2:
                    return None
            return hosts

        def split_hints():
            hints = []

            @self.native.enumerator
            def visit(hwnd, _):
                if self.browser.owns(hwnd):
                    name = ctypes.create_unicode_buffer(64)
                    self.native.class_name(hwnd, name, len(name))
                    if name.value == SPLIT_DROP_HINT_CLASS:
                        hints.append(hwnd)
                return True

            if not self.native.enum_windows(visit, 0):
                raise win_error("EnumWindows")
            return hints

        def visible_hint():
            hints = split_hints()
            require(len(hints) <= 1, "Astra opened more than one split drag preview")
            if hints and self.native.visible(hints[0]):
                return hints[0]
            return None

        def begin_edge(single, on_left):
            ((left, top, right, bottom), _), = single
            inset = title.px(30)
            edge = left + inset if on_left else right - inset
            end = self.start_drag(frame, 1, (edge, (top + bottom) // 2), frame)
            self.wait("the split drag to capture the pointer", lambda: self.drag_capture(frame))
            side = "left" if on_left else "right"
            popup = self.wait(f"the {side} split drag preview to appear", visible_hint)
            require(self.owner(popup, 4) == frame, "The split drag preview has the wrong owner")  # GW_OWNER
            # The hint covers the native pane. Only the WebView child is inset at the resize edges.
            client = wintypes.RECT()
            if not self.get_client_rect(frame, byref(client)):
                raise win_error("GetClientRect for the split drag frame")
            pane_left, _ = title.screen_point(0, 0)
            pane_right, pane_bottom = title.screen_point(client.right, client.bottom)
            gap = title.px(6)
            mid = pane_left + (pane_right - pane_left - gap) // 2
            expected = ((pane_left, top, mid, pane_bottom) if on_left
                        else (mid + gap, top, pane_right, pane_bottom))
            actual = title.bounds(popup)
            require(actual == expected, f"Expected {side} split drag preview bounds {expected}, got {actual}")
            return end, actual

        require(not split_hints(), "A split drag preview exists before the first drag")
        page_two = self.wait("only fixture 2 visible", lambda: panes(2))
        cancelled, _ = begin_edge(page_two, True)
        self.browser.key(frame, VK_ESCAPE)
        self.wait("Escape to release the split drag capture", lambda: not self.drag_capture(frame))
        self.wait("Escape to remove the split drag preview", lambda: not split_hints())
        self.browser.post(frame, WM_LBUTTONUP, 0, cancelled)
        deadline = time.monotonic() + 0.35
        while time.monotonic() < deadline:
            require(panes(2) == page_two, "Releasing after Escape committed the split drag")
            require(not split_hints(), "Releasing after Escape restored the split drag preview")
            time.sleep(0.05)

        left_drop, left_preview = begin_edge(page_two, True)
        self.browser.post(frame, WM_LBUTTONUP, 0, left_drop)
        left_pair = self.wait("fixture 1 snapped to the left of fixture 2", lambda: panes(1, 2))
        require(left_pair[1][1] == page_two[0][1], "Fixture 2's controller did not move to the right")
        require(not split_hints(), "The split drag preview persisted after the left drop")

        self.browser.key(frame, 0xDC, VK_CONTROL)  # Ctrl+backslash
        page_one = self.wait("Ctrl+backslash to close the split", lambda: panes(1))
        right_drop, right_preview = begin_edge(page_one, False)
        self.browser.post(frame, WM_LBUTTONUP, 0, right_drop)
        right_pair = self.wait("fixture 1 snapped to the right of fixture 2", lambda: panes(2, 1))
        require(right_pair[1][1] == page_one[0][1], "Fixture 1's controller did not move to the right")
        require(not split_hints(), "The split drag preview persisted after the right drop")

        self.menu("v", "s")  # &View → &Split view
        self.wait("the View menu to close the split", lambda: panes(2))
        self.browser.key(frame, 0xDC, VK_CONTROL)  # Ctrl+backslash
        self.wait("Ctrl+backslash to open the split", lambda: panes(2, 1))
        self.browser.key(frame, 0xDC, VK_CONTROL)
        self.wait("Ctrl+backslash to restore fixture 2 alone", lambda: panes(2))
        self.menu("s", tab=1)  # Show in &split view
        self.wait("the tab context menu to open the split", lambda: panes(2, 1))
        self.browser.key(frame, 0xDC, VK_CONTROL)
        page_two = self.wait("the single pane before the reorder drag", lambda: panes(2))

        self.wait_order((1, 2))
        begin_edge(page_two, True)
        x, y, width, height = self.tab_rect(2)
        after_tab = (x + width * 3 // 4, y + height // 2)
        self.check_drag_point(frame, after_tab)
        end = self.drag_coordinates(frame, after_tab)
        self.browser.post(frame, WM_MOUSEMOVE, MK_LBUTTON, end)
        self.wait("a drag back to the tab strip to remove the split preview", lambda: not split_hints())
        require(self.drag_capture(frame), "Returning to the tab strip released the drag capture")
        self.browser.post(frame, WM_LBUTTONUP, 0, end)
        self.wait_order((2, 1))
        self.wait("fixture 1 alone after the tab reorder", lambda: panes(1))
        require(not split_hints(), "The split drag preview persisted after the tab reorder")
        require({tab["url"]: tab["id"] for _, tab in self.rows(4)} == original,
                "Splitting replaced or removed an original tab")
        self.passed("Snap a tab into split view", {
            "left_drop": {
                "pages": [1, 2], "bounds": [rect for rect, _ in left_pair], "preview_bounds": left_preview,
            },
            "right_drop": {
                "pages": [2, 1], "bounds": [rect for rect, _ in right_pair], "preview_bounds": right_preview,
            },
            "escape_cancelled": True,
            "preview_removed_for_reorder": True,
            "ctrl_backslash_toggled": True,
            "view_menu_closed": True,
            "tab_menu_opened": True,
        })

    def move_to_original(self, source):
        width, height = self.place_drag_frames(self.frame, source)
        target = self.to_screen((width // 2, height // 2))
        end = self.start_drag(source, 3, (target.x, target.y), self.frame)
        self.browser.post(source, WM_LBUTTONUP, 0, end)

    def covered_strip_drag(self, point):
        # A non-activating overlay can win WindowFromPoint without taking
        # capture. A captured move there must not spawn a floating frame.
        user = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, text, number = wintypes.HWND, wintypes.LPCWSTR, ctypes.c_int
        create = bind(user, "CreateWindowExW", hwnd, wintypes.DWORD, text, text, wintypes.DWORD,
                      number, number, number, number, hwnd, hwnd, hwnd, hwnd)
        destroy = bind(user, "DestroyWindow", wintypes.BOOL, hwnd)
        # WS_EX_NOACTIVATE | WS_EX_TOPMOST, WS_POPUP | WS_VISIBLE
        overlay = create(0x08000008, "BUTTON", "", 0x90000000, point[0] - 12, point[1] - 12,
                         24, 24, None, None, None, None)
        if not overlay:
            raise win_error("CreateWindowExW for drag overlay")
        try:
            require(self.window_from_point(wintypes.POINT(*point)) == overlay,
                    "Drag overlay did not cover the intended point")
            self.browser.post(self.frame, WM_MOUSEMOVE, MK_LBUTTON, self.drag_coordinates(self.frame, point))
            deadline = time.monotonic() + 0.4
            while time.monotonic() < deadline:
                require(self.drag_capture(self.frame) and self.browser.frames() == [self.frame],
                        "Moving under an overlay detached a tab or lost capture")
                time.sleep(0.02)
        finally:
            destroy(overlay)

    def drag_tear_off_and_insert(self):
        url = self.server.url(3)
        initial = self.rows(4)
        original = [(owner, tab["id"]) for owner, tab in initial]
        require(len(original) == 3 and all(owner == 0 for owner, _ in original),
                "Expected three tabs in the original window")
        tab_ids = {tab["url"]: tab["id"] for _, tab in initial}
        moved = tab_ids.get(url)
        anchor = tab_ids.get(self.server.url(2))
        require(moved is not None and anchor is not None, "Missing committed fixture tab IDs")
        self.active(3)

        _, height = self.place_drag_frames(self.frame)
        outside = (self.screen_metric(0) - 20, 30 + height // 2)
        # On a shared desktop, real clicks can interrupt a posted drag. A
        # second down must end the old gesture before its unrelated up arrives.
        x, y, w, h = self.tab_rect(2, self.frame)
        self.start_drag(self.frame, 3, (x + w // 2, y + h // 2), self.frame)
        self.wait("the interrupted drag to capture", lambda: self.drag_capture(self.frame))
        if not self.args.hosted_display:
            self.covered_strip_drag((x + w // 2 + 2, y + h // 2))
        interrupt = self.drag_coordinates(self.frame, outside)
        self.browser.post(self.frame, WM_MOUSEMOVE, 0, interrupt)
        self.browser.post(self.frame, WM_LBUTTONDOWN, MK_LBUTTON, interrupt)
        self.wait("a second press to cancel the old drag", lambda: not self.drag_capture(self.frame))
        self.browser.post(self.frame, WM_LBUTTONUP, 0, interrupt)
        self.active(3)
        require(self.browser.frames() == [self.frame] and
                [(owner, tab["id"]) for owner, tab in self.rows(4)] == original,
                "An interrupted drag changed the saved tab order or detached a tab")

        self.start_drag(self.frame, 3, outside)
        detached = self.wait("the live tab frame before release", self.other_frame)
        self.wait("the detached tab to own capture", lambda: self.drag_capture(detached))
        self.browser.post(detached, WM_LBUTTONUP, 0, self.drag_coordinates(detached, outside))
        self.wait("the torn-off tab in its new frame", lambda: self.secondary_at(detached, 3))

        def committed():
            return [(owner, tab["id"]) for owner, tab in self.rows(4)]

        remaining = [row for row in original if row[1] != moved]
        separated = [*remaining, (1, moved)]
        self.wait("the torn-off tab ID in the second window", lambda: committed() == separated)
        self.passed("Tear off tab by dragging", {"tab_id": moved, "destination_url": url})

        width, height = self.place_drag_frames(self.frame, detached)
        target = self.to_screen((width // 2, height // 2))
        cancelled = self.start_drag(detached, 3, (target.x, target.y), self.frame)
        self.wait("the dragging frame to capture the pointer", lambda: self.drag_capture(detached))
        self.browser.key(detached, VK_ESCAPE)
        self.wait("Escape to release native drag capture", lambda: not self.drag_capture(detached))
        self.browser.post(detached, WM_LBUTTONUP, 0, cancelled)
        deadline = time.monotonic() + 0.35
        while time.monotonic() < deadline:
            require(self.other_frame() == detached and committed() == separated,
                    "Releasing after Escape changed the drag source or committed tab placement")
            time.sleep(0.05)
        self.passed("Cancel tab drag with Escape", {"tab_id": moved, "capture_released": True})

        x, y, width, height = self.tab_rect(2)
        before_tab = (x + width // 5, y + height // 2)
        self.start_drag(detached, 3, before_tab, self.frame)
        self.wait("capture to transfer before mouse-up",
                  lambda: self.browser.frames() == [self.frame] and self.drag_capture(self.frame))
        self.active(3)
        x, y, width, height = self.tab_rect(2)
        across = self.drag_coordinates(self.frame, (x + width * 3 // 4, y + height // 2))
        self.browser.post(self.frame, WM_MOUSEMOVE, MK_LBUTTON, across)
        time.sleep(0.16)
        require(self.drag_capture(self.frame), "Snap lost the drag during continued reordering")
        self.browser.post(self.frame, WM_LBUTTONUP, 0, across)
        idx = remaining.index((0, anchor)) + 1
        crossed = [*remaining[:idx], (0, moved), *remaining[idx:]]
        self.wait("the snapped tab to pass its neighbor without another click", lambda: committed() == crossed)
        self.passed("Snap and continue dragging", {"tab_id": moved, "order": [tab for _, tab in crossed]})
        x, y, width, height = self.tab_rect(2)
        end = self.start_drag(self.frame, 3, (x + width // 5, y + height // 2), self.frame)
        self.browser.post(self.frame, WM_LBUTTONUP, 0, end)
        self.active(3)
        self.wait("the empty drag source to close", lambda: self.browser.frames() == [self.frame])
        index = remaining.index((0, anchor))
        expected = [*remaining[:index], (0, moved), *remaining[index:]]
        self.wait("the same tab ID inserted ahead of fixture tab 2", lambda: committed() == expected)
        self.passed("Insert tab into another window's strip", {"tab_id": moved, "order": [tab for _, tab in expected]})

        x, y, width, height = self.tab_rect(2)
        after_tab = (x + width * 3 // 4, y + height // 2)
        self.case("Live tab-strip drag motion", lambda: self.held_strip_motion(after_tab, expected))
        end = self.start_drag(self.frame, 3, after_tab, self.frame)
        self.browser.post(self.frame, WM_LBUTTONUP, 0, end)
        index += 1
        reordered = [*remaining[:index], (0, moved), *remaining[index:]]
        self.wait("the same tab ID reordered after fixture tab 2", lambda: committed() == reordered)
        require(self.browser.frames() == [self.frame], "Reordering opened another frame")
        self.passed("Reorder a tab within its window", {"tab_id": moved, "order": [tab for _, tab in reordered]})

    def held_strip_motion(self, after_tab, expected_order):
        frame = self.frame
        title = TitleBar(self, frame)
        px = title.px
        origin_x, origin_y, _, _ = title.bounds(frame)
        source = self.tab_rect(3)
        neighbor = self.tab_rect(2)
        source_x, y = source[0] - origin_x, source[1] - origin_y
        peer_x = neighbor[0] - origin_x
        title_end = min(source[2], neighbor[2], px(184)) - px(34)
        require(source_x < peer_x and title_end > px(82),
                "The fixture needs two ordinary horizontal tabs to sample their titles")

        def capture():
            return self.browser.capture(frame, PW_RENDERFULLCONTENT, top_height=y + source[3])

        def pixel(image, x, row):
            offset = (row * image.width + x) * 4
            return image.pixels[offset:offset + 3]

        def ink(image, at):
            # Sample the title interior, excluding the leading icon, close glyph and edges.
            background = pixel(image, at + px(44), y + px(5))
            return {
                (col, row)
                for row in range(px(8), source[3] - px(7))
                for col in range(px(32), title_end)
                if max(abs(a - b) for a, b in zip(pixel(image, at + col, y + row), background)) >= 50
            }

        def similarity(expected, actual):
            return len(expected & actual) / len(expected | actual)

        time.sleep(0.2)
        still = capture()
        source_ink, neighbor_ink = ink(still, source_x), ink(still, peer_x)
        require(len(source_ink) >= 25 and len(neighbor_ink) >= 25, "The captured tabs had no usable title pixels")
        middle = y + source[3] // 2
        def edges(image, left):
            return [pixel(image, col, middle) for col in (left + px(1), left + source[2] - px(2))]
        normal = edges(still, source_x)
        still.save(self.args.out / "tab-motion-before.png")

        first = (neighbor[0] + neighbor[2] // 4, after_tab[1])
        self.start_drag(frame, 3, first, frame)
        final = self.drag_coordinates(frame, after_tab)
        observed = {}

        def moving(point, *, slide=False):
            image = capture()
            # The new-tab button slides aside when the strip has spare room.
            pointer_x = point[0] - origin_x - source[2] // 2
            target = min(peer_x, pointer_x)
            # Accessibility bounds include rounded edges. Allow for DPI pixel rounding.
            dragged_title, target = max((similarity(source_ink, ink(image, col)), col)
                                        for col in range(target - px(2), pointer_x + px(2) + 1))
            edge = edges(image, target)
            peer_title = similarity(neighbor_ink, ink(image, source_x)) if slide else None
            observed.update(target=target, dragged_title=dragged_title, edge=edge, normal=normal, peer_title=peer_title)
            # The grouping preview tints the entire tab during the hold.
            # Both edges should match its current fill even midway through the fade.
            fill = pixel(image, target + px(44), y + px(5))
            return image if dragged_title >= 0.8 and edge == [fill, fill] and (
                peer_title is None or peer_title >= 0.8) else None

        try:
            self.wait("the in-strip tab drag to own capture", lambda: self.drag_capture(frame))
            first_image = self.wait("the lifted tab title and shape at the first pointer position",
                                    lambda: moving(first), diagnostic=lambda: observed)
            first_image.save(self.args.out / "tab-motion-held-first.png")
            self.check_drag_point(frame, after_tab)
            self.browser.post(frame, WM_MOUSEMOVE, MK_LBUTTON, final)
            last_image = self.wait("the lifted tab at the last slot and displaced neighbor at the old slot",
                                   lambda: moving(after_tab, slide=True), diagnostic=lambda: observed)
            last_image.save(self.args.out / "tab-motion-held-crossed.png")
        finally:
            self.browser.key(frame, VK_ESCAPE)
            self.wait("Escape to end the in-strip preview", lambda: not self.drag_capture(frame))
            self.browser.post(frame, WM_LBUTTONUP, 0, final)

        def restored():
            image = capture()
            return image if (similarity(source_ink, ink(image, source_x)) >= 0.8
                             and similarity(neighbor_ink, ink(image, peer_x)) >= 0.8
                             and edges(image, source_x) == normal) else None

        self.wait("the strip title positions and normal edges to return after Escape", restored).save(
            self.args.out / "tab-motion-cancelled.png")
        require(self.browser.frames() == [frame] and [(owner, tab["id"]) for owner, tab in self.rows(4)] == expected_order,
                "A cancelled in-strip drag moved tabs in the session")
        self.passed("Live tab-strip drag motion", {"pointer_positions": [first, after_tab],
                                                  "neighbor_slid": True, "escape_restored": True})

    def blank_tabs(self, frame):
        with client_for(self, frame) as client:
            return [
                (client.integer(14, "accState", child), client.location(child))
                for child in client.children()
                if client.integer(13, "accRole", child) == ROLE_PAGE_TAB and client.name(child) == NEW_TAB
            ]

    def blank_tear_off(self):
        frame = self.frame
        blank_state = (f"{NEW_TAB} \u2014 Astra", "")
        for count in (1, 2):
            self.browser.key(frame, ord("T"), VK_CONTROL)
            self.wait(f"{count} empty tabs in the strip and the selected start page",
                      lambda: len(self.blank_tabs(frame)) == count and self.browser.state(frame) == blank_state)
        self.invoke(f"Close {self.tab_name(1)}")

        def committed():
            return [(owner, tab["id"], tab["url"]) for owner, tab in self.rows(4)]

        def both_blank():
            rows = committed()
            return rows if len(rows) == 2 and all(owner == 0 and url == "" for owner, _, url in rows) else None

        initial = self.wait("exactly two saved blank tabs in one window", both_blank)
        _, remaining, _ = initial[0]
        _, moved, _ = initial[1]
        title = TitleBar(self, frame)
        width, height = self.place_drag_frames(frame)
        point = title.screen_point(width // 2 - title.px(25), height // 3)
        farther = title.screen_point(width // 2 + title.px(48), height // 3 - title.px(24))

        def begin(at):
            tabs = self.blank_tabs(frame)
            require(len(tabs) == 2 and tabs[1][0] & STATE_SELECTED, "The second blank tab must be active")
            self.drag_from(frame, tabs[1][1], at, frame)
            live = self.wait("a real frame before mouse-up", self.other_frame)
            self.wait("capture and a blank tab in the new frame",
                      lambda: self.drag_capture(live) and len(self.blank_tabs(live)) == 1)
            return live

        live = begin(farther)
        first = title.bounds(live)
        self.browser.post(live, WM_MOUSEMOVE, MK_LBUTTON, self.drag_coordinates(live, point))

        def following():
            bounds = title.bounds(live)
            drift = [abs((bounds[i] - first[i]) - (point[i] - farther[i])) for i in (0, 1)]
            return bounds if max(drift) <= title.px(2) else None

        followed = self.wait("the real frame to follow the pointer", following)
        self.browser.key(live, VK_ESCAPE)
        self.wait("Escape to restore the original window and tab IDs",
                  lambda: self.browser.frames() == [frame] and committed() == initial)
        live = begin(point)
        self.browser.post(live, WM_CANCELMODE)
        self.wait("cancel mode to restore the original window and tab IDs",
                  lambda: self.browser.frames() == [frame] and committed() == initial)
        detached = begin(point)
        self.browser.post(detached, WM_LBUTTONUP, 0, self.drag_coordinates(detached, point))
        self.wait("the detached tab to release capture", lambda: not self.drag_capture(detached))
        self.wait("the same two tab IDs in separate start-page windows",
                  lambda: committed() == [(0, remaining, ""), (1, moved, "")]
                  and all(self.browser.state(window) == blank_state and len(self.blank_tabs(window)) == 1
                          for window in (frame, detached)))
        require(self.other_frame() == detached, "Release replaced the live frame")
        self.passed("Tear off a blank tab over its own content", {
            "source_tab_id": remaining, "detached_tab_id": moved, "release": point,
            "new_frame": title.bounds(detached), "live_before": first, "live_after": followed,
            "escape_cancelled": True, "capture_cancelled": True,
        })

    def duplicate_cleanup(self):
        url = self.server.url(1) + DUPLICATE_DRAFT

        def copies(expected):
            ids = {tab["id"] for _, tab in self.rows(4) if tab["url"] == url}
            return ids if len(ids) == expected else None

        def open_copy(count):
            self.browser.key(self.frame, ord("T"), VK_CONTROL)
            self.wait("a new blank tab", lambda: self.browser.state(self.frame)[1] == "")
            self.browser.navigate(self.frame, url)
            self.wait("the draft fixture to finish navigation", lambda: self.browser.state(self.frame)
                      == (f"{self.tab_name(1)} \u2014 Astra", url))
            return self.wait(f"{count} saved draft copies", lambda: copies(count))

        first = open_copy(1)
        both = open_copy(2)
        (selected,) = both - first

        def request_cleanup(picker):
            results = self.native.find_child(picker, None, "ListBox", None)
            require(results, "Duplicate picker had no list")
            require(self.browser.send(results, LB_GETCOUNT, 0, ctypes.c_int()) == 2,
                    "Expected the close action and one duplicate group")
            size = self.browser.send(results, LB_GETTEXTLEN, 0, ctypes.c_int())
            require(0 < size < 256, f"Unexpected close action length {size}")
            label = ctypes.create_unicode_buffer(size + 1)
            require(self.browser.send(results, LB_GETTEXT, 0, label) == size,
                    "Could not read the close action")
            require(label.value == "Close all extra copies…", f"Unexpected close action {label.value!r}")
            require(self.browser.send(results, LB_SETCURSEL, 0, ctypes.c_int()) == 0,
                    "Could not choose duplicate cleanup")
            self.browser.post(picker, WM_COMMAND, 1)  # IDOK
            return self.dialog("Close duplicate tabs")

        self.menu("t", "d")  # &Tabs and workspaces → Find &duplicate tabs…
        confirmation = request_cleanup(self.dialog("Duplicate tabs"))
        self.browser.post(confirmation, WM_COMMAND, 2)  # IDCANCEL
        self.wait("the duplicate confirmation to dismiss", lambda: not self.browser.owns(confirmation))
        picker = self.dialog("Duplicate tabs")
        require(copies(2) == both, "Cancelling removed a duplicate draft")
        confirmation = request_cleanup(picker)
        self.browser.post(confirmation, WM_COMMAND, 1)  # IDOK

        def cleaned():
            require(not self.window("#32770", title="Close pages?"),
                    "Duplicate cleanup opened the retired generic close prompt")
            return not self.browser.owns(confirmation) and copies(1) == {selected}

        self.wait("only the selected copy to remain after the duplicate confirmation", cleaned)
        self.passed("Duplicate close confirmation", {
            "cancel_kept_copies": sorted(both),
            "confirmed_kept_selected": selected,
        })

    def run(self):
        with self.session("native-tabs", (1, 2)):
            self.case("Tab audio indicator", self.audio_indicator)
            self.case("Tab loading indicator", self.loading)
            self.case("Tab suspension indicator", self.sleeping)
            self.case("Tab search", self.search)
            self.case("Tab group setup", self.group)
            self.case("Tab group editor", self.group_editor)
            self.case("Tab layout", self.settings)
            self.case("Tab window transfer flow", self.window_transfers)
            self.case("Tab drag tear-off and strip insertion", self.drag_tear_off_and_insert)
            self.case("Duplicate close confirmation", self.duplicate_cleanup)
        with self.session("split-drag", (1, 2)):
            self.case("Snap a tab into split view", self.split_edge_drag)
        with self.session("blank-tear-off", (1,)):
            self.case("Tear off a blank tab over its own content", self.blank_tear_off)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--hosted-display", action="store_true")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(Pointer) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    args.timeout = 5 if args.hosted_display else 3
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"exe": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    if args.hosted_display:
        verify_candidate(args.exe, report["sha256"])
        report["desktop"] = "hosted_input"
    else:
        check_desktop()
    with (
        tempfile.TemporaryDirectory(prefix="astra-tabs-live-", ignore_cleanup_errors=True) as root,
        local_tabs() as server,
        loopback_webview(server, args.hosted_display),
    ):
        suite = TabsLive(args, Path(root).resolve(), server)
        report.update(status="failed", checks=suite.checks)
        try:
            suite.run()
            if all(check["status"] == "passed" for check in suite.checks.values()):
                report["status"] = "passed"
        except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
            report["failure"] = str(error)
            print(f"FAIL  {error}", file=sys.stderr, flush=True)
        finally:
            if args.hosted_display:
                with server.lock:
                    report["fixture"] = {"requests": sum(server.documents.values()), "ready": len(server.ready)}
            (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
