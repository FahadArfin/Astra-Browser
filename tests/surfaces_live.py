"""Capture Astra's native new tab, menus and dialogs on a private Windows desktop."""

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
from site_efficiency import OwnedBrowser, runner
from smoke import BitmapHeader, Capture, PW_RENDERFULLCONTENT, WM_CLOSE, bind, win_error


BLANK = "New tab — Astra", ""
GW_OWNER = 4
MF_BYPOSITION, MN_GETHMENU, WM_CHAR = 0x400, 0x1E1, 0x102
SRCCOPY = 0x00CC0020
PW_CLIENTONLY = 0x1
TAB_CONTROL, TCM_GETCURSEL, TCM_SETCURFOCUS = 100, 0x130B, 0x1330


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
        self.release_dc = bind(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.dpi = bind(user, "GetDpiForWindow", w.UINT, w.HWND)
        self.child = bind(user, "GetDlgItem", w.HWND, w.HWND, ctypes.c_int)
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

    def capture_dialog(self, name, stem):
        dialog = wait_for(f"the frame-owned {name} dialog", lambda: self.dialog(name))
        self.capture(dialog, stem)
        if stem == "settings":
            tabs = self.child(dialog, TAB_CONTROL)
            self.browser.require_owned(tabs)
            for index, page in enumerate(("startup", "performance", "privacy", "shortcuts", "filters"), 1):
                self.browser.require_owned(tabs)
                selected = ctypes.c_size_t()
                if not self.api.send(tabs, TCM_SETCURFOCUS, index, 0, 0x23, 750, ctypes.byref(selected)):
                    raise win_error("Select an Astra settings tab")
                if not self.api.send(tabs, TCM_GETCURSEL, 0, 0, 0x23, 750, ctypes.byref(selected)):
                    raise win_error("Read the Astra settings tab")
                if selected.value != index:
                    raise RuntimeError(f"Settings did not switch to {page}")
                self.capture(dialog, f"settings-{page}")
        self.browser.post(dialog, WM_CLOSE)
        wait_for(f"{name} to close", lambda: not self.dialog(name))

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

    def capture(self, hwnd, name, *, menu=False):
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
        if menu:
            method, flag = "PrintWindow/PW_RENDERFULLCONTENT", PW_RENDERFULLCONTENT
        elif dialog:
            method, flag = "PrintWindow/PW_CLIENTONLY|PW_RENDERFULLCONTENT", PW_CLIENTONLY | PW_RENDERFULLCONTENT

        earliest = time.monotonic() + 0.20
        previous = None

        def settled_sample():
            nonlocal previous
            self.browser.require_owned(hwnd)
            if not self.api.visible(hwnd) or self.api.bounds(hwnd) != bounds:
                raise RuntimeError(f"The {name} window moved or closed during capture")
            if menu and hwnd not in self.menus():
                raise RuntimeError(f"The {name} popup is no longer owned by the frame")
            if dialog and self.api.get_window(hwnd, GW_OWNER) != self.frame:
                raise RuntimeError(f"The {name} dialog is no longer owned by the frame")
            picture = self.pixels(hwnd, width, height) if flag is None else self.browser.capture(hwnd, flag)
            if width != picture.width or height != picture.height:
                # PrintWindow's client origin is (0, 0). The shared capture
                # allocator reserves the outer dimensions, so discard its padding.
                stride = 4 * picture.width
                picture = Capture(width, height, b"".join(
                    picture.pixels[row * stride:row * stride + 4 * width] for row in range(height)
                ))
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

    def run(self):
        wait_for("the blank native new tab", lambda: self.browser.state(self.frame) == BLANK)
        self.capture(self.frame, "new-tab")

        menu = self.open_menu()
        self.capture(menu, "astra-menu", menu=True)
        tools = self.choose(menu, "Tools", nested=True)
        self.capture(tools, "tools-submenu", menu=True)
        self.choose(tools, "Extensions")
        self.capture_dialog("Extensions", "extensions")

        for command, title in [("Bookmarks", "Bookmarks"), ("Downloads", "Downloads"),
                               ("Settings", "Astra Browser Settings")]:
            wait_for("the original blank tab", lambda: self.browser.state(self.frame) == BLANK)
            self.choose(self.open_menu(), command)
            self.capture_dialog(title, command.lower())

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
