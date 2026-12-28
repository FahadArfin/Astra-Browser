"""Capture Astra's native tabs, menus, flyouts and dialogs on a private Windows desktop."""

import argparse
from collections import Counter
from contextlib import closing
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import sqlite3
import sys
import time
from types import SimpleNamespace

from isolated_desktop import run_on_desktop
from keyboard_nav import GuiThreadInfo
from msaa_live import ROLE_MENU_BUTTON, client_for
from settings_tab import (
    RESET_EDITS,
    SAVE_CHANGES,
    SETTINGS_CATEGORY_IDS,
    SETTINGS_CATEGORY_PICKER,
    SETTINGS_SEARCH,
    SETTINGS_URL,
    close_settings_tab,
    find_settings_tab,
    get_settings_control,
    select_settings_category,
    settings_category_is_current,
    wait_for_settings_tab,
)
from site_efficiency import OwnedBrowser, runner
from smoke import BitmapHeader, Capture, PW_RENDERFULLCONTENT, WM_CLOSE, bind, win_error


BLANK = "New tab — Astra", ""
GW_OWNER = 4
MF_BYPOSITION, MN_GETHMENU, WM_CHAR = 0x400, 0x1E1, 0x102
VK_END, VK_HOME = 0x23, 0x24
SRCCOPY = 0x00CC0020
PW_CLIENTONLY = 0x1
GWL_STYLE, WS_CAPTION = -16, 0x00C00000
LWA_ALPHA = 0x0002
SWP_NOMOVE, SWP_NOZORDER, SWP_NOACTIVATE, SWP_ASYNCWINDOWPOS = 0x2, 0x4, 0x10, 0x4000


def wait_for(description, observe):
    result = runner.wait_for(observe, 12, 0.04)
    if not result:
        raise RuntimeError(f"Timed out waiting for {description}")
    return result


class Review:
    def __init__(self, job, frame, out, captures):
        self.browser = OwnedBrowser(job, frame)
        self.api, self.frame = job.api, frame
        self.out, self.captures = out, captures
        self.thread = self.api.window_pid(frame, None)
        user = ctypes.WinDLL("user32", use_last_error=True)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        self.gui = bind(user, "GetGUIThreadInfo", w.BOOL, w.DWORD, ctypes.POINTER(GuiThreadInfo))
        self.menu_count = bind(user, "GetMenuItemCount", ctypes.c_int, w.HMENU)
        self.menu_label = bind(user, "GetMenuStringW", ctypes.c_int, w.HMENU, w.UINT,
                               w.LPWSTR, ctypes.c_int, w.UINT)
        self.submenu = bind(user, "GetSubMenu", w.HMENU, w.HMENU, ctypes.c_int)
        self.get_dc = bind(user, "GetDC", w.HDC, w.HWND)
        self.get_client = bind(user, "GetClientRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT))
        self.screen = bind(user, "ClientToScreen", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.release_dc = bind(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.dpi = bind(user, "GetDpiForWindow", w.UINT, w.HWND)
        self.enabled = bind(user, "IsWindowEnabled", w.BOOL, w.HWND)
        self.style = bind(user, "GetWindowLongW", w.LONG, w.HWND, ctypes.c_int)
        self.layered_attributes = bind(user, "GetLayeredWindowAttributes", w.BOOL, w.HWND,
                                       ctypes.POINTER(w.DWORD), ctypes.POINTER(w.BYTE), ctypes.POINTER(w.DWORD))
        self.position = bind(user, "SetWindowPos", w.BOOL, w.HWND, w.HWND,
                             ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, w.UINT)
        self.blit = bind(gdi, "BitBlt", w.BOOL, w.HDC, ctypes.c_int, ctypes.c_int,
                         ctypes.c_int, ctypes.c_int, w.HDC, ctypes.c_int, ctypes.c_int, w.DWORD)

    def windows(self):
        found = []

        @self.api.callback
        def visit(hwnd, _):
            if self.api.visible(hwnd) and self.api.window_pid(hwnd, None) == self.thread:
                found.append(hwnd)
            return True

        if not self.api.enum_windows(visit, 0):
            raise win_error("EnumWindows on the private desktop")
        return [hwnd for hwnd in found if self.browser.owns(hwnd)]

    def menus(self):
        # USER32 creates menus on the frame thread and tracks their HWNDs in its
        # popup loop. hwndMenuOwner associates them with this particular frame.
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not self.gui(self.thread, ctypes.byref(info)) or info.menu_owner != self.frame:
            return []
        return [hwnd for hwnd in self.windows() if self.api.class_name(hwnd) == "#32768"]

    def labels(self, hwnd):
        self.browser.require_owned(hwnd)
        handle = ctypes.c_size_t()
        if not self.api.send(hwnd, MN_GETHMENU, 0, 0, 0x23, 750, ctypes.byref(handle)):
            raise win_error("Read menu handle from owned popup")
        count = self.menu_count(handle.value)
        if not 0 < count <= 64:
            raise RuntimeError(f"Unexpected native menu item count {count}")
        labels = []
        for index in range(count):
            text = ctypes.create_unicode_buffer(512)
            self.menu_label(handle.value, index, text, len(text), MF_BYPOSITION)
            labels.append(text.value)
        return handle.value, labels

    def open_menu(self):
        with client_for(SimpleNamespace(browser=self.browser), self.frame) as client:
            client.invoke(client.find(client.children(), "Astra menu", ROLE_MENU_BUTTON, prefix=True))
        return wait_for("Astra's native menu", lambda: next(iter(self.menus()), None))

    def choose(self, hwnd, name, nested=False):
        handle, labels = self.labels(hwnd)
        captions = [label.partition("\t")[0] for label in labels]
        matches = [(index, label) for index, label in enumerate(captions) if label.replace("&", "") == name]
        if len(matches) != 1 or "&" not in matches[0][1]:
            raise RuntimeError(f"Missing native mnemonic for {name!r}")
        index, label = matches[0]
        key = label.split("&", 1)[1][0].lower()
        expected = self.submenu(handle, index) if nested else None
        if nested and not expected:
            raise RuntimeError(f"{name!r} is missing its native submenu")
        self.browser.post(hwnd, WM_CHAR, ord(key), 1)
        if nested:
            child = wait_for(f"the {name} submenu", lambda: next((item for item in self.menus() if item != hwnd), None))
            if self.labels(child)[0] != expected:
                raise RuntimeError(f"An unrelated menu opened in place of {name!r}")
            return child
        wait_for("the native menu to close", lambda: not self.menus())
        return None

    def dialog(self, name):
        return next((hwnd for hwnd in self.windows()
                     if self.api.get_window(hwnd, GW_OWNER) == self.frame
                     and self.api.class_name(hwnd) == "#32770"
                     and self.api.title(hwnd).startswith(name)), None)

    def wait_for_flyout_placement(self, hwnd, name):
        previous, stable_since = None, time.monotonic()

        def settled():
            nonlocal previous, stable_since
            self.browser.require_owned(hwnd)
            if not self.api.visible(hwnd) or self.api.get_window(hwnd, GW_OWNER) != self.frame:
                raise RuntimeError(f"The {name} flyout closed or changed owner before capture")
            bounds = self.api.bounds(hwnd)
            alpha, flags = w.BYTE(), w.DWORD()
            # Non-layered windows have no opacity attribute. Their position
            # must still remain stable across several polls.
            has_alpha = self.layered_attributes(hwnd, None, ctypes.byref(alpha), ctypes.byref(flags))
            opaque = not (has_alpha and flags.value & LWA_ALPHA) or alpha.value == 255
            now = time.monotonic()
            if bounds != previous or not opaque:
                previous, stable_since = bounds, now
            return bounds and opaque and now - stable_since >= 0.20

        wait_for(f"the {name} flyout to settle", settled)

    def capture_dialog(self, name, stem, *, flyout=False):
        surface = "flyout" if flyout else "dialog"
        dialog = wait_for(f"the frame-owned {name} {surface}", lambda: self.dialog(name))
        if flyout:
            self.browser.require_owned(dialog)
            if not self.enabled(self.frame) or self.style(dialog, GWL_STYLE) & WS_CAPTION:
                raise RuntimeError(f"The {name} flyout must leave the frame enabled and omit a native caption")
            self.wait_for_flyout_placement(dialog, name)
        self.capture(dialog, stem)
        if flyout:
            self.captures[stem].update(surface=surface, owner_enabled=True)
        self.browser.post(dialog, WM_CLOSE)
        wait_for(f"{name} to close", lambda: not self.dialog(name))

    def capture_settings(self):
        pane = wait_for_settings_tab(self.browser, wait_for, self.frame)
        desktop = self.api.bounds(pane)
        if not desktop or desktop[2] <= 810 or desktop[3] <= 570:
            raise RuntimeError(f"Desktop Settings capture needs a pane larger than 810×570 pixels, got {desktop}")
        sidebar = {}
        for name, control_id in SETTINGS_CATEGORY_IDS.items():
            sidebar[name] = wait_for(f"the {name} Settings sidebar button", lambda: (
                get_settings_control(self.browser, pane, control_id)
            ))
        search = wait_for("the Settings search field", lambda: get_settings_control(self.browser, pane, SETTINGS_SEARCH))
        dpi = self.dpi(self.frame)
        column_max = (810 * dpi + 48) // 96

        # The native dialog briefly has its template size before placement.
        # Wait for the real layout, not merely a visible child HWND.
        def desktop_layout():
            buttons = [self.api.bounds(button) for button in sidebar.values()]
            search_x, _, search_width, _ = self.api.bounds(search)
            return (
                all(first[1] + first[3] <= second[1] for first, second in zip(buttons, buttons[1:]))
                and all(left + width <= search_x for left, _, width, _ in buttons)
                and 0 < search_width <= column_max + 2
                and (desktop[2] < (1200 * dpi + 48) // 96 or abs(search_width - column_max) <= 2)
            )

        wait_for("the non-overlapping Settings rail and full search column", desktop_layout)
        for category in SETTINGS_CATEGORY_IDS:
            select_settings_category(self.browser, pane, category, wait_for)
            stem = "settings" if category == "Appearance" else f"settings-{category.lower()}"
            self.capture(self.frame, stem, settings=(pane, category))
        select_settings_category(self.browser, pane, "Appearance", wait_for)
        self.browser.key(sidebar["Appearance"], VK_END)
        wait_for("End to select About from the Settings sidebar", lambda: (
            settings_category_is_current(self.browser, pane, "About")
        ))
        self.browser.key(sidebar["About"], VK_HOME)
        wait_for("Home to select Profiles from the Settings sidebar", lambda: (
            settings_category_is_current(self.browser, pane, "Profiles")
        ))
        select_settings_category(self.browser, pane, "Appearance", wait_for)
        self.capture_resized_settings(pane)
        close_settings_tab(self.browser, wait_for, self.frame, pane)
        wait_for("the original blank tab", lambda: self.browser.state(self.frame) == BLANK)

    def capture_resized_settings(self, pane):
        self.browser.require_owned(self.frame)
        self.browser.require_owned(pane)
        desktop = self.api.bounds(self.frame)
        desktop_pane = self.api.bounds(pane)
        if not desktop or not desktop_pane:
            raise RuntimeError("Could not read the desktop Settings bounds")
        width, height = desktop[2:]
        narrow = width * 5 // 8  # 800 pixels at the standard 1280-pixel gallery width.
        compact = min(narrow, (500 * self.dpi(self.frame) + 48) // 96)
        settings = pane, "Appearance"
        flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS

        def resize(target_width):
            self.browser.require_owned(self.frame)
            if not self.position(self.frame, None, 0, 0, target_width, height, flags):
                raise win_error("Resize Astra's disposable frame")

        def narrowed(target_width):
            current = self.api.bounds(pane)
            frame = self.api.bounds(self.frame)
            return frame and current and frame[2:] == (target_width, height) and current[2] < desktop_pane[2]

        try:
            resize(narrow)
            wait_for("the resized frame and narrow Settings pane", lambda: narrowed(narrow))
            self.capture(self.frame, "settings-narrow", settings=settings)
            resize(compact)
            wait_for("the compact Settings category picker", lambda: (
                narrowed(compact) and get_settings_control(self.browser, pane, SETTINGS_CATEGORY_PICKER)
            ))
            select_settings_category(self.browser, pane, "Downloads", wait_for)
            select_settings_category(self.browser, pane, "Appearance", wait_for)
            self.capture(self.frame, "settings-compact", settings=settings)
        finally:
            resize(width)
        def restored():
            frame, current = self.api.bounds(self.frame), self.api.bounds(pane)
            return frame and current and frame[2:] == desktop[2:] and current[2:] == desktop_pane[2:]

        wait_for("the restored desktop Settings frame and pane", restored)
        self.capture(self.frame, "settings-desktop", settings=settings)

    def pixels(self, hwnd, width, height):
        self.browser.require_owned(hwnd)
        source = self.get_dc(hwnd)
        if not source:
            raise win_error("GetDC for Astra's frame client")
        native = self.browser.native
        dc = bitmap = previous = None
        try:
            dc = native.create_dc(source)
            if not dc:
                raise win_error("CreateCompatibleDC")
            header = BitmapHeader(ctypes.sizeof(BitmapHeader), width, -height, 1, 32)
            pixels = ctypes.c_void_p()
            bitmap = native.create_dib(dc, ctypes.byref(header), 0, ctypes.byref(pixels), None, 0)
            if not bitmap or not pixels.value:
                raise win_error("CreateDIBSection")
            selected = native.select_object(dc, bitmap)
            if not selected or selected == ctypes.c_void_p(-1).value:
                raise win_error("SelectObject")
            previous = selected
            if not self.blit(dc, 0, 0, width, height, source, 0, 0, SRCCOPY):
                raise win_error("BitBlt from Astra's frame client")
            if not native.flush():
                raise win_error("GdiFlush")
            return Capture(width, height, ctypes.string_at(pixels, width * height * 4))
        finally:
            if previous:
                native.select_object(dc, previous)
            if bitmap:
                native.delete_object(bitmap)
            if dc:
                native.delete_dc(dc)
            self.release_dc(hwnd, source)

    def printed_pixels(self, hwnd, width, height, flags):
        picture = self.browser.capture(hwnd, flags)
        if width == picture.width and height == picture.height:
            return picture
        if width > picture.width or height > picture.height:
            raise RuntimeError("PrintWindow returned fewer pixels than the requested client area")
        # PrintWindow's client origin is (0, 0), while the shared allocator
        # reserves the outer dimensions.
        stride = 4 * picture.width
        return Capture(width, height, b"".join(
            picture.pixels[row * stride:row * stride + 4 * width] for row in range(height)
        ))

    def settings_pixels(self, picture, pane):
        self.browser.require_owned(pane)
        pane_rect, pane_origin, frame_origin = w.RECT(), w.POINT(), w.POINT()
        if (not self.get_client(pane, ctypes.byref(pane_rect))
                or not self.screen(pane, ctypes.byref(pane_origin))
                or not self.screen(self.frame, ctypes.byref(frame_origin))):
            raise win_error("Locate the Settings client within Astra's frame")
        x, y = pane_origin.x - frame_origin.x, pane_origin.y - frame_origin.y
        width, height = pane_rect.right, pane_rect.bottom
        if not (0 < width <= picture.width and 0 < height <= picture.height
                and 0 <= x <= picture.width - width and 0 <= y <= picture.height - height):
            raise RuntimeError("The Settings client extends outside Astra's frame")
        child = self.printed_pixels(pane, width, height, PW_CLIENTONLY | PW_RENDERFULLCONTENT)
        if len(set(child.samples())) < 3:
            raise RuntimeError("PrintWindow did not render the Settings controls")

        # The frame DC clips its child windows. Fill the Settings rectangle with
        # the owned pane's client pixels at its actual position in the frame.
        pixels = bytearray(picture.pixels)
        stride = 4 * width
        for row in range(height):
            offset = 4 * ((y + row) * picture.width + x)
            pixels[offset:offset + stride] = child.pixels[row * stride:(row + 1) * stride]
        return Capture(picture.width, picture.height, bytes(pixels))

    def capture(self, hwnd, name, *, menu=False, settings=None):
        self.browser.require_owned(hwnd)
        bounds = self.api.bounds(hwnd)
        if not bounds or not all(0 < size <= 4096 for size in bounds[2:]):
            raise RuntimeError(f"Invalid window bounds for {name}")
        rect = w.RECT()
        if not self.get_client(hwnd, ctypes.byref(rect)):
            raise win_error("GetClientRect")
        width, height = bounds[2:] if menu else (rect.right, rect.bottom)
        if not 0 < width <= bounds[2] or not 0 < height <= bounds[3]:
            raise RuntimeError(f"Invalid client bounds for {name}")
        dpi = self.dpi(hwnd)
        if not dpi:
            raise win_error("GetDpiForWindow")
        method, flag = "GetDC/BitBlt (client)", None
        dialog = not menu and hwnd != self.frame
        if settings:
            pane, category = settings
            pane_bounds = self.api.bounds(pane)
            method = "GetDC/BitBlt (frame client) and PrintWindow (Settings client)"
        elif menu:
            method, flag = "PrintWindow/PW_RENDERFULLCONTENT", PW_RENDERFULLCONTENT
        elif dialog:
            method, flag = "PrintWindow/PW_CLIENTONLY|PW_RENDERFULLCONTENT", PW_CLIENTONLY | PW_RENDERFULLCONTENT

        earliest = time.monotonic() + 0.20
        previous = None

        def require_settings():
            if (not self.enabled(hwnd) or find_settings_tab(self.browser, hwnd) != pane
                    or self.api.bounds(pane) != pane_bounds
                    or not settings_category_is_current(self.browser, pane, category)):
                raise RuntimeError(f"Astra left the {category} Settings page during capture")
            if any(get_settings_control(self.browser, pane, control) for control in (SAVE_CHANGES, RESET_EDITS)):
                raise RuntimeError(f"Clean {category} Settings displayed save or reset actions")

        def settled_sample():
            nonlocal previous
            self.browser.require_owned(hwnd)
            if not self.api.visible(hwnd) or self.api.bounds(hwnd) != bounds:
                raise RuntimeError(f"The {name} window moved or closed during capture")
            if menu and hwnd not in self.menus():
                raise RuntimeError(f"The {name} popup is no longer owned by the frame")
            if dialog and self.api.get_window(hwnd, GW_OWNER) != self.frame:
                raise RuntimeError(f"The {name} dialog is no longer owned by the frame")
            if settings:
                require_settings()
            picture = (self.pixels(hwnd, width, height) if flag is None
                       else self.printed_pixels(hwnd, width, height, flag))
            if settings:
                picture = self.settings_pixels(picture, pane)
                require_settings()
            stable = time.monotonic() >= earliest and picture == previous
            previous = picture
            return picture if stable else None

        image = wait_for(f"settled {name} pixels", settled_sample)
        colors = Counter(image.samples())
        if len(colors) < 3:
            raise RuntimeError(f"{method} did not render the {name} controls")
        filename = f"{name}.png"
        image.save(self.out / filename)
        details = self.captures[name] = {
            "file": filename, "bounds": bounds, "dpi": dpi, "class": self.api.class_name(hwnd),
            "title": self.api.title(hwnd), "method": method, "sample_colors": colors.most_common(6),
            "status": "captured", "capture_size": [width, height],
        }
        if menu:
            details["items"] = [label for label in self.labels(hwnd)[1] if label]
        elif settings:
            details.update(category=category, pane_bounds=pane_bounds)

    def run(self):
        wait_for("the blank native new tab", lambda: self.browser.state(self.frame) == BLANK)
        self.capture(self.frame, "new-tab")

        menu = self.open_menu()
        self.capture(menu, "astra-menu", menu=True)
        tools = self.choose(menu, "Tools", nested=True)
        self.capture(tools, "tools-submenu", menu=True)
        self.choose(tools, "Extensions")
        self.capture_dialog("Extensions", "extensions", flyout=True)

        for command in ("Bookmarks", "Downloads"):
            wait_for("the original blank tab", lambda: self.browser.state(self.frame) == BLANK)
            self.choose(self.open_menu(), command)
            self.capture_dialog(command, command.lower(), flyout=True)

        self.choose(self.open_menu(), "Settings")
        self.capture_settings()

        self.choose(self.open_menu(), "About Astra and updates…")
        self.capture_dialog("About Astra and updates", "about")


def set_theme(profile, theme):
    database = (profile / "profiles" / "Default" / "session.sqlite3").resolve(strict=True)
    if not database.is_relative_to(profile):
        raise RuntimeError("The theme database escaped the disposable profile")
    settings_row = "WHERE kind=0 AND owner=0 AND position=0"
    with closing(sqlite3.connect(f"{database.as_uri()}?mode=rw", uri=True)) as db, db:
        row = db.execute(f"SELECT payload FROM session_rows {settings_row}").fetchone()
        if not row:
            raise RuntimeError("The disposable profile did not save its settings")
        settings = json.loads(row[0])
        settings["theme"] = theme
        db.execute(f"UPDATE session_rows SET payload=? {settings_row}", (json.dumps(settings),))


def run(exe, out, desktop, themes, report):
    candidate = runner.Browser("Astra", exe, report["sha256"][:16])
    runner.verify_profile_policy(candidate)
    profile = runner.disposable_profile()
    try:
        argv, env = runner.browser_command(candidate, profile, (), "fresh")
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking --proxy-server=http://127.0.0.1:9"
        )
        api = runner.Windows()
        first_run = [arg for arg in argv if arg != "--no-first-run"]
        with runner.Job(api, first_run, env, desktop=desktop) as job:
            frame = wait_for("the initial disposable frame", lambda: job.main_window("Astra"))
            review = Review(job, frame, out, report.setdefault("first_run", {}))
            welcome = wait_for("the first-run wizard", lambda: review.dialog("Astra setup"))
            review.capture(welcome, "welcome")
            review.browser.post(welcome, 0x0466, 101)  # TDM_CLICK_BUTTON, Start fresh
            wait_for("the new workspace", lambda: not review.dialog("Astra setup"))
            if not job.graceful_exit("Astra"):
                raise RuntimeError("The disposable profile did not close after first launch")

        with runner.Job(api, [*argv, "--settings"], env, desktop=desktop) as job:
            frame = wait_for("the Settings launch frame", lambda: job.main_window("Astra"))
            review = Review(job, frame, out, report.setdefault("launch", {}))
            pane = wait_for_settings_tab(review.browser, wait_for, frame)
            wait_for("the Settings tab address", lambda: review.browser.state(frame) == ("Settings — Astra", SETTINGS_URL))
            review.capture(frame, "settings-launch", settings=(pane, "Appearance"))
            close_settings_tab(review.browser, wait_for, frame, pane)
            wait_for("the launch tab after closing Settings", lambda: review.browser.state(frame) == BLANK)
            if not job.graceful_exit("Astra"):
                raise RuntimeError("Astra did not close after the Settings launch check")

        for theme in themes:
            captures = {}
            result = report["themes"][theme] = {"captures": captures, "status": "incomplete"}
            destination = out / theme
            destination.mkdir()
            try:
                set_theme(profile, theme)
                with runner.Job(api, argv, env, desktop=desktop) as job:
                    frame = wait_for("an owned Astra frame", lambda: job.main_window("Astra"))
                    Review(job, frame, destination, captures).run()
                    result["graceful_exit"] = job.graceful_exit("Astra")
                    if result["graceful_exit"] and all(item["status"] == "captured" for item in captures.values()):
                        result["status"] = "captured"
            except (OSError, RuntimeError, sqlite3.Error) as error:
                result["error"] = str(error)
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--theme", choices=("both", "dark", "light"), default="both")
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or exe.name.lower() != "astra.exe" or not exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    themes = ("dark", "light") if args.theme == "both" else (args.theme,)
    with exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
                  "desktop": "isolated_non_input",
                  "themes": {}, "status": "incomplete"}
    try:
        run_on_desktop(lambda desktop: run(exe, out, desktop, themes, report))
        if report["profile_removed"] and all(phase["status"] == "captured" for phase in report["themes"].values()):
            report["status"] = "captured"
    except (OSError, RuntimeError, sqlite3.Error) as error:
        report["error"] = str(error)
    result = out / "report.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(result, report["status"])
    return int(report["status"] != "captured")


if __name__ == "__main__":
    raise SystemExit(main())
