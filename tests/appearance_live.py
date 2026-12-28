"""Exercise Astra's native appearance settings on an isolated Windows desktop."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import time
import winreg

from isolated_checks import check_desktop
from performance_settings import CB_ERR, CB_SELECTSTRING, SETTINGS_TITLE, START_FRESH, SettingsBrowser
from smoke import (
    PW_RENDERFULLCONTENT, Smoke, SmokeFailure, WM_CLOSE, WM_SETTEXT, bind, loopback_fixture, win_error,
)
from titlebar import BUTTON_HITS, HTCAPTION, TitleBar
from visual import edit_rect, pixel, resize
from wheel_live import IsolatedWheel
from wizard import BM_CLICK, IDOK, assert_equal, disposable_workspace, read_session


THEME_CONTROL = 110
ACCENT_CONTROL = 111
MICA_CONTROL = 112
COMPACT_CONTROL = 115
COLOR_FIELDS = (706, 707, 708)  # Win32 ChooseColor RGB edit controls.
ACCENT = (201, 47, 131)
ACCENT_HEX = "#C92F83"
WM_ENTERSIZEMOVE = 0x0231
WM_EXITSIZEMOVE = 0x0232
GW_OWNER = 4
SPI_GETHIGHCONTRAST = 0x0042
HCF_HIGHCONTRASTON = 1
COLOR_WINDOW = 5


class HighContrast(ctypes.Structure):
    _fields_ = [("size", wintypes.UINT), ("flags", wintypes.DWORD),
                ("default_scheme", wintypes.LPWSTR)]


def windows_appearance(user):
    # All Windows appearance reads are observational and use the current session.
    info = HighContrast(size=ctypes.sizeof(HighContrast))
    query = bind(user, "SystemParametersInfoW", wintypes.BOOL, wintypes.UINT,
                 wintypes.UINT, wintypes.LPVOID, wintypes.UINT)
    if not query(SPI_GETHIGHCONTRAST, info.size, ctypes.byref(info), 0):
        raise win_error("SPI_GETHIGHCONTRAST")
    if info.flags & HCF_HIGHCONTRASTON:
        color = bind(user, "GetSysColor", wintypes.DWORD, ctypes.c_int)(COLOR_WINDOW)
        return {"contrast": True, "window_rgb": [(color >> shift) & 255 for shift in (0, 8, 16)]}
    registry_path = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, registry_path) as registry:
            value, kind = winreg.QueryValueEx(registry, "AppsUseLightTheme")
    except FileNotFoundError:
        value, kind = 1, winreg.REG_DWORD
    theme = "dark" if kind == winreg.REG_DWORD and value == 0 else "light"
    return {"contrast": False, "app_theme": theme}


class AppearanceBrowser(SettingsBrowser):
    def settings(self, isolated):
        self.menu_command("s")
        dialog = self.dialog(SETTINGS_TITLE)
        isolated.window_thread(self, dialog)
        return dialog

    def select_theme(self, dialog, label):
        choice = self.control(dialog, THEME_CONTROL)
        value = ctypes.create_unicode_buffer(label)
        if self.send(choice, CB_SELECTSTRING, CB_ERR, value) == CB_ERR:
            raise SmokeFailure(f"Missing browser theme {label!r}")
        assert_equal(self.mode(choice), label, "Selected browser theme")

    def set_checkbox(self, dialog, control_id, checked):
        control = self.control(dialog, control_id)
        if self.checkbox_state(control) != checked:
            self.post(control, BM_CLICK)
        self.wait(f"appearance checkbox {control_id} to become {checked}",
                  lambda: self.checkbox_state(control) == checked)

    def choose_accent(self, isolated, settings):
        get_owner = bind(isolated.user, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        button = self.control(settings, ACCENT_CONTROL)
        self.post(button, BM_CLICK)

        def color_picker():
            return next((hwnd for hwnd in self.owned_windows()
                         if self.class_of(hwnd) == "#32770" and get_owner(hwnd, GW_OWNER) == settings), None)

        picker = self.wait("the native color picker owned by Astra Settings", color_picker)
        isolated.window_thread(self, picker)
        for control_id, channel in zip(COLOR_FIELDS, ACCENT):
            edit = self.control(picker, control_id)
            assert_equal(self.class_of(edit), "Edit", f"Color field {control_id} class")
            if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(str(channel))):
                raise SmokeFailure(f"Color picker rejected {channel} in field {control_id}")
            assert_equal(self.edit_text(edit), str(channel), f"Color field {control_id} value")
        self.post(self.control(picker, IDOK), BM_CLICK)
        self.wait("native color picker to close", lambda: not self.owns(picker))
        assert_equal(self.edit_text(button).rstrip("\u2026"), ACCENT_HEX, "Selected browser accent")

    def save(self, dialog):
        self.post(self.control(dialog, IDOK), BM_CLICK)
        self.wait("Astra Settings to save", lambda: not self.owns(dialog))


def accent_pixels(capture, dark):
    # The native new-tab mark uses the configured accent mixed with foreground ink.
    ink = (242, 244, 251) if dark else (27, 36, 54)
    rgb = [(77 * accent + 23 * base + 50) // 100 for accent, base in zip(ACCENT, ink)]
    bgr = bytes(reversed(rgb))
    count = 0
    offset = capture.pixels.find(bgr)
    while offset >= 0:
        count += offset % 4 == 0
        offset = capture.pixels.find(bgr, offset + 1)
    return count


def geometry(smoke, title, edit, *, during_resize=False):
    left, top, right, bottom = title.bounds(title.frame)
    origin_x, origin_y = title.screen_point(0, 0)
    if not 0 <= origin_y - top <= title.px(5):
        raise SmokeFailure("The client area does not start in the integrated title bar")
    address = edit_rect(smoke, title.frame, edit)
    address["left"] -= origin_x
    address["top"] -= origin_y
    client_width = title.client_width()
    if not 0 <= address["left"] < address["left"] + address["width"] <= client_width:
        return None  # WM_SIZE can reach the frame before the address layout has settled.
    # The tab-search button sits between the horizontal drag grip and caption buttons.
    gap_x, gap_y = title.screen_point(client_width - title.px(210), title.px(20))
    caption_hits = {name: title.hit(point) for name, point in title.buttons().items()}
    gap_hit = title.hit((gap_x, gap_y))
    # The app suppresses caption targets while its published bounds are stale.
    if not during_resize and (caption_hits != BUTTON_HITS or gap_hit != HTCAPTION):
        return None
    return {
        "window_size": [right - left, bottom - top],
        "client_origin_in_capture": [origin_x - left, origin_y - top],
        "client_width": client_width,
        "address_edit_in_client": address,
        "caption_hits": caption_hits,
        "caption_gap_in_capture": [gap_x - left, gap_y - top],
        "caption_gap_hit": gap_hit,
        "address_hit": title.verify_address(edit),
    }


def capture(smoke, title, edit, name, theme, windows, *, expect_accent=True, during_resize=False):
    attempts = {}

    def inspect(image, state, flags):
        if [image.width, image.height] != state["window_size"]:
            return None
        x, y = state["caption_gap_in_capture"]
        color = pixel(image, x, y)
        if windows["contrast"]:
            correct = list(color) == windows["window_rgb"]
            accent_count = None
        else:
            correct = max(color) < 80 if theme == "dark" else min(color) > 185
            accent_count = accent_pixels(image, theme == "dark")
            correct = correct and (accent_count >= 12 if expect_accent else accent_count < 12)
        # Two native caption-button centers are sampled away from the window edges.
        left, top, _, _ = title.bounds(title.frame)
        glyph_colors = {}
        for button in ("maximize", "close"):
            cx, cy = title.buttons()[button]
            radius = title.px(7)
            colors = {pixel(image, dx - left, dy - top)
                      for dx in range(cx - radius, cx + radius + 1)
                      for dy in range(cy - radius, cy + radius + 1)}
            glyph_colors[button] = len(colors)
        result = {**state, "requested_palette": theme, "caption_gap_rgb": color,
                  "custom_accent_pixels": accent_count, "caption_color_counts": glyph_colors,
                  "print_window_flags": flags}
        attempts[flags] = image, result
        if correct and all(count >= 2 for count in glyph_colors.values()):
            return image, result
        return None

    def painted():
        state = geometry(smoke, title, edit, during_resize=during_resize)
        if not state:
            return None
        capture_error = None
        for flags in (PW_RENDERFULLCONTENT, 0):
            try:
                image = smoke.browser.capture(title.frame, flags)
            except OSError as error:
                capture_error = error
                continue
            if result := inspect(image, state, flags):
                return result
        if not attempts and capture_error:
            raise capture_error
        return None

    try:
        image, result = smoke.wait(f"native appearance pixels in {name}", painted)
    except SmokeFailure:
        for flags, (image, result) in attempts.items():
            filename = f"attempted-{name}-{flags}"
            image.save(smoke.args.out / f"{filename}.png")
            (smoke.args.out / f"{filename}.json").write_text(
                json.dumps(result, indent=2) + "\n", encoding="utf-8",
            )
        raise
    filename = f"{name}.png"
    image.save(smoke.args.out / filename)
    return {**result, "screenshot": filename}


def exercise(smoke, isolated, database, report):
    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame with a native edit", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    smoke.blank_tab(frame)
    title = TitleBar(smoke, frame)
    edit = browser.address(frame)
    wide = title.px(1000), title.px(680)
    resize(smoke, frame, *wide)

    windows = report["windows_appearance"] = windows_appearance(isolated.user)
    report["dpi"] = title.dpi
    system_theme = windows.get("app_theme", "contrast")
    cases = report["captures"] = {}
    baseline = cases["system_before"] = capture(
        smoke, title, edit, "system-before", system_theme, windows, expect_accent=False,
    )

    dialog = browser.settings(isolated)
    assert_equal(browser.mode(browser.control(dialog, THEME_CONTROL)), "Follow system", "Initial theme")
    assert_equal(browser.checkbox_state(browser.control(dialog, COMPACT_CONTROL)), False, "Initial density")
    browser.select_theme(dialog, "Light")
    browser.set_checkbox(dialog, MICA_CONTROL, False)
    browser.set_checkbox(dialog, COMPACT_CONTROL, True)
    browser.choose_accent(isolated, dialog)
    browser.save(dialog)

    def compact_layout():
        return edit_rect(smoke, frame, edit)["top"] - title.screen_point(0, 0)[1] < (
            baseline["address_edit_in_client"]["top"] - title.px(5)
        )

    smoke.wait("compact address edit to move up within the client", compact_layout)
    cases["light_compact"] = capture(smoke, title, edit, "light-compact", "light", windows)

    dialog = browser.settings(isolated)
    browser.select_theme(dialog, "Dark")
    browser.save(dialog)
    cases["dark_compact"] = capture(smoke, title, edit, "dark-compact", "dark", windows)

    dialog = browser.settings(isolated)
    browser.select_theme(dialog, "Follow system")
    browser.save(dialog)
    cases["system_compact"] = capture(smoke, title, edit, "system-compact", system_theme, windows)
    widths = [cases["system_compact"]["address_edit_in_client"]["width"]]
    resize_samples = report["live_resize"] = []

    def narrower_address():
        current = edit_rect(smoke, frame, edit)["width"]
        return current if current < widths[-1] else None

    browser.scalar(frame, WM_ENTERSIZEMOVE)
    try:
        # These messages and SetWindowPos use only the disposable browser HWND.
        for width_dip, height_dip in ((850, 630), (650, 570)):
            resize(smoke, frame, title.px(width_dip), title.px(height_dip))
            widths.append(smoke.wait("address edit to narrow during resize", narrower_address))
            resize_samples.append(capture(
                smoke, title, edit, f"resizing-{width_dip}", system_theme, windows, during_resize=True,
            ))
    finally:
        browser.scalar(frame, WM_EXITSIZEMOVE)
    resize(smoke, frame, *wide)
    smoke.wait("address edit to recover its original width",
               lambda: edit_rect(smoke, frame, edit)["width"] == widths[0])
    restored = smoke.wait("restored native caption geometry", lambda: geometry(smoke, title, edit))
    assert_equal(restored, {key: cases["system_compact"][key] for key in restored}, "Restored chrome geometry")
    report["restored_geometry"] = restored

    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")
    saved = read_session(database)
    if not saved or (0, 0, 0) not in saved[0]:
        raise SmokeFailure("The disposable profile has no SQLite settings row")
    settings = saved[0][(0, 0, 0)]
    expected = {"theme": "system", "accent": int(ACCENT_HEX[1:], 16), "compact": True, "mica": False}
    persisted = {key: settings.get(key) for key in expected}
    assert_equal(persisted, expected, "Persisted appearance preferences")
    report["persisted"] = persisted


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 3
    began = time.monotonic()
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "executable": str(args.exe),
        "sha256": checksum,
        "status": "failed",
        "scope": (
            "One isolated desktop at its current DPI and Windows appearance. When contrast is active, "
            "pixel checks cover the system palette and the picker is verified through its control and SQLite. "
            "The resize samples exercise native layout while the sizing state is active. Desktop presentation, "
            "Snap flyout, Mica appearance, cross-monitor transitions, and frame pacing are outside this check."
        ),
    }
    try:
        with disposable_workspace() as workspace, loopback_fixture() as server:
            profile = workspace / "data"
            database = profile / "profiles" / "Default" / "session.sqlite3"
            smoke = Smoke(args, profile, server)
            browser = AppearanceBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, database, report)
            finally:
                browser.cleanup()
        report["status"] = "passed"
        print("PASS  Native appearance controls, title bar pixels, compact layout, and in-progress resize")
    except (OSError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - began, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
