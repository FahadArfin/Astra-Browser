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

from isolated_checks import check_desktop
from msaa_live import (
    Long, Pointer, ROLE_PAGE_TAB, S_FALSE, S_OK, STATE_SELECTED, Variant,
    byref, check, child_id, client_for, method, require,
)
from smoke import PW_RENDERFULLCONTENT, SmokeFailure, VK_CONTROL, WM_CLOSE, bind, win_error
from tabflows import (
    FixtureHandler, TabFlows, FixtureServer, GA_ROOT, MK_LBUTTON, WM_CANCELMODE,
    WM_CHAR, WM_CONTEXTMENU, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    fixture_title, mouse_coordinates,
)


WM_SETTEXT, WM_GETTEXT, WM_COMMAND = 0x000C, 0x000D, 0x0111
LB_GETCOUNT, LB_GETTEXT, LB_GETTEXTLEN, LB_SETCURSEL = 0x018B, 0x0189, 0x018A, 0x0186
STATE_BUSY, STATE_EXPANDED, STATE_COLLAPSED = 0x800, 0x200, 0x400
GROUP = "127.0.0.1"
FOLDER = "Loopback group bookmarks"


class SlowAsset(FixtureHandler):
    def do_GET(self):
        if self.path == "/tabflows/page/01":
            # A static page is eligible for Astra's actual suspension path.
            # The scripted fixture used by the other tabs is intentionally guarded.
            with self.server.lock:
                self.server.documents[1] += 1
                revision = self.server.documents[1]
            title = fixture_title(1, revision)
            self.respond(
                "text/html; charset=utf-8",
                f'<!doctype html><link rel="icon" href="data:,"><title>{title}</title><h1>{title}</h1>',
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

    def menu(self, submenu, item, *, tab=None, confirm=False):
        if tab is None:
            self.invoke("Astra menu")
        else:
            x, y, w, h = self.tab_rect(tab)
            self.browser.post(
                self.frame, WM_CONTEXTMENU, self.frame, mouse_coordinates((x + w // 2, y + h // 2))
            )
        root = self.wait("an owned native menu", self.popup)
        self.browser.post(root, WM_CHAR, ord(submenu), 1)
        child = self.wait("an owned native submenu", lambda: self.window("#32768", exclude=root))
        self.browser.post(child, WM_CHAR, ord(item), 1)
        if confirm:
            # The W mnemonic highlights the first of two matches.
            self.browser.key(child, 0x0D)  # VK_RETURN
        self.wait("the native menus to dismiss", lambda: not self.popup() and not self.window("#32768", exclude=root))

    def dialog(self, title):
        return self.wait(title, lambda: self.window("#32770", title=title))

    def dialog_text(self, dialog):
        edit = self.native.find_child(dialog, None, "Edit", None)
        if not edit:
            return ""
        value = ctypes.create_unicode_buffer(512)
        self.browser.send(edit, WM_GETTEXT, len(value), value)
        return value.value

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
        self.submit("Search tabs", "tAb fLoW 01 /tabflows/page/01")
        result = self.choose_only_match("Open tabs", title)
        self.active(1)
        self.wait("the selected tab to stop reporting Sleeping", lambda: not self.tab_description(title).startswith("Sleeping"))
        self.passed("Tab search", {"filtered_result": result, "selected_url": self.server.url(1)})

    def group(self):
        self.menu("t", "o")  # &Tabs and workspaces → &Organize tabs

        def saved_group(collapsed):
            groups = [group for _, group in self.rows(5)]
            return groups[0] if len(groups) == 1 and groups[0]["collapsed"] == collapsed else None

        group = self.wait("one automatic tab group", lambda: saved_group(False))
        require(group["name"] == GROUP, f"Unexpected group {group}")
        members = [tab["url"] for _, tab in self.rows(4) if tab["group"] == group["id"]]
        require(members == [self.server.url(page) for page in (1, 2)], f"Wrong group membership {members}")
        self.case("Colored tab group", lambda: self.group_color(group, members))
        self.case("Collapsible tab group", lambda: self.group_fold(saved_group))
        self.case("Group bookmarking", lambda: self.group_bookmarks(members))

    def group_color(self, group, members):
        tabs = [self.tab_rect(page) for page in (1, 2)]
        outer = wintypes.RECT()
        if not self.native.window_rect(self.frame, byref(outer)):
            raise win_error("GetWindowRect")
        capture = self.browser.capture(
            self.frame, PW_RENDERFULLCONTENT,
            top_height=max(y + h for _, y, _, h in tabs) - outer.top,
        )
        rgb = bytes.fromhex(group["color"].removeprefix("#"))
        require(len(rgb) == 3, f"Invalid saved group color {group['color']!r}")
        for x, y, w, h in tabs:
            left, right = x - outer.left + w // 4, x - outer.left + 3 * w // 4
            bottom = y + h - outer.top
            require(0 <= left < right <= capture.width and 2 <= bottom <= capture.height, "Group tab is outside the owned capture")
            color_pixels = sum(
                capture.pixels[offset:offset + 3] == rgb[::-1]
                for row in (bottom - 2, bottom - 1)
                for offset in range((row * capture.width + left) * 4, (row * capture.width + right) * 4, 4)
            )
            require(color_pixels >= w // 4, f"Missing painted group color {group['color']} at {(x, y, w, h)}")
        self.passed("Colored tab group", {"color": group["color"], "painted_tabs": members})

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

    def settings(self):
        self.invoke("Use vertical tabs")
        self.wait("an expanded vertical sidebar", lambda: any(name.startswith("Collapse sidebar") for name in self.layout()))
        expanded = self.tab_rect(1)
        self.invoke("Collapse sidebar")
        self.wait("a collapsed vertical sidebar", lambda: any(name.startswith("Expand sidebar") for name in self.layout()))
        collapsed = self.tab_rect(1)
        require(collapsed[2] < expanded[2] // 2, f"The sidebar did not shrink: {expanded} → {collapsed}")
        self.invoke("Expand sidebar")
        self.wait("the sidebar to recover the original width", lambda: self.tab_rect(1) == expanded)
        self.passed("Collapsible vertical sidebar", {"expanded_px": expanded[2], "collapsed_px": collapsed[2]})

        self.menu("v", "c")  # &View → &Compact mode

        def compact_rect():
            current = self.tab_rect(1)
            return current if current[2] < expanded[2] and current[3] < expanded[3] else None

        compact = self.wait("a shorter and narrower compact tab", compact_rect)
        self.menu("v", "c")
        self.wait("the ordinary tab bounds to return", lambda: self.tab_rect(1) == expanded)
        self.passed("Compact tab layout", {"normal_px": expanded[2:], "compact_px": compact[2:]})
        self.invoke("Use horizontal tabs")
        self.wait("horizontal tabs to be visible", lambda: self.tab_rect(1)[2] > self.tab_rect(1)[3] and not any("sidebar" in name for name in self.layout()))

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

    def move_to_original(self, source):
        # Keep both owned frames visible without activating or changing desktop.
        width = self.screen_metric(0) // 2 - 24  # SM_CXSCREEN
        height = min(560, self.screen_metric(1) - 80)  # SM_CYSCREEN
        require(width >= 400 and height >= 320, "The isolated desktop is too small for two visible Astra frames")
        for frame, x in ((self.frame, 12), (source, width + 36)):
            self.browser.require_owned(frame)
            if not self.set_window_pos(frame, None, x, 30, width, height, 0x0014):
                raise win_error("SetWindowPos")
        x, y, w, h = self.tab_rect(3, source)
        start = (x + w // 2, y + h // 2)
        target = self.to_screen((width // 2, height // 2))
        for expected, screen in ((source, start), (self.frame, (target.x, target.y))):
            hit = self.window_from_point(wintypes.POINT(*screen))
            require(hit and self.root_window(hit, GA_ROOT) == expected, "An owned drag surface is covered")

        def local(screen):
            point = wintypes.POINT(*screen)
            if not self.screen_to_client(source, byref(point)):
                raise win_error("ScreenToClient")
            return mouse_coordinates((point.x, point.y))

        finish = local((target.x, target.y))
        self.browser.post(source, WM_LBUTTONDOWN, MK_LBUTTON, local(start))
        self.browser.post(source, WM_MOUSEMOVE, MK_LBUTTON, finish)
        self.browser.post(source, WM_LBUTTONUP, 0, finish)

    def run(self):
        with self.session("native-tabs", (1, 2)):
            self.case("Tab loading indicator", self.loading)
            self.case("Tab suspension indicator", self.sleeping)
            self.case("Tab search", self.search)
            self.case("Tab group setup", self.group)
            self.case("Tab layout", self.settings)
            self.case("Tab window transfer flow", self.window_transfers)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(Pointer) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    check_desktop()
    args.timeout = 3
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"exe": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    with (
        tempfile.TemporaryDirectory(prefix="astra-tabs-live-", ignore_cleanup_errors=True) as root,
        local_tabs() as server,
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
            (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
