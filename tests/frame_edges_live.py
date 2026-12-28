"""Check restored frame coverage, paint and resizing on an isolated Windows desktop.

Run with --exe and a fresh --out directory. Use the disposable native New Tab
page so the probe can read the frame without involving a web renderer.
"""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import sys
from types import SimpleNamespace

from appearance_live import HCF_HIGHCONTRASTON, SPI_GETHIGHCONTRAST, THEME_CONTROL, THEME_PREVIEWS, HighContrast
from caption_paint_live import ABOUT_TITLE, IDCLOSE, TDM_CLICK_BUTTON, PopupTransitions, WM_CHAR, wait_for
from frame_effects_live import physical_pixels
from isolated_desktop import run_on_desktop
from performance_settings import CB_ERR, CB_SELECTSTRING
from settings_tab import (
    BM_CLICK, close_settings_tab, control_checked, get_settings_control, notify_combo_changed,
    select_settings_category, settings_status, wait_for_settings_tab,
)
from site_efficiency import OwnedBrowser, runner
from smoke import WM_CLOSE, SmokeFailure, bind, win_error
from titlebar import HTCLIENT, TitleBar


DWMWA_EXTENDED_FRAME_BOUNDS = 9
CLR_INVALID = 0xFFFFFFFF
MODES = {"regular": "bookmarks_return", "private": "about_return"}


def rgb(color):
    return tuple((color >> shift) & 255 for shift in (0, 8, 16))


class FrameEdges:
    def __init__(self, browser, frame):
        self.browser, self.frame = browser, frame
        self.title = TitleBar(SimpleNamespace(browser=browser, native=browser.native), frame)
        user = ctypes.WinDLL("user32", use_last_error=True)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        dwm = ctypes.WinDLL("dwmapi")
        self.get_window_dc = bind(user, "GetWindowDC", w.HDC, w.HWND)
        self.release_dc = bind(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.get_pixel = bind(gdi, "GetPixel", w.DWORD, w.HDC, ctypes.c_int, ctypes.c_int)
        self.dwm_attribute = bind(dwm, "DwmGetWindowAttribute", ctypes.c_long,
                                  w.HWND, w.DWORD, w.LPVOID, w.DWORD)
        query = bind(user, "SystemParametersInfoW", w.BOOL, w.UINT, w.UINT, w.LPVOID, w.UINT)
        contrast = HighContrast(size=ctypes.sizeof(HighContrast))
        if not query(SPI_GETHIGHCONTRAST, contrast.size, ctypes.byref(contrast), 0):
            raise win_error("SPI_GETHIGHCONTRAST")
        self.high_contrast = bool(contrast.flags & HCF_HIGHCONTRASTON)

    def bounds(self):
        self.browser.require_owned(self.frame)
        if self.title.is_zoomed(self.frame) or self.title.is_iconic(self.frame):
            raise SmokeFailure("The owned Astra frame is not in its restored state")
        return self.title.bounds(self.frame)

    def observe(self, phase):
        window = self.bounds()
        client = self.title.client_bounds()
        gaps = {"left": client[0] - window[0], "right": window[2] - client[2],
                "bottom": window[3] - client[3]}
        phase.update(window_bounds=window, client_bounds=client, client_edge_gaps=gaps,
                     geometry="failed" if any(gaps.values()) else "passed")
        try:
            phase["resize_hits"] = self.title.resize_hits()
            left, top, right, bottom = window
            middle_x, middle_y = (left + right) // 2, (top + bottom) // 2
            inset = self.title.px(12)
            points = {"left": (left + inset, middle_y), "right": (right - 1 - inset, middle_y),
                      "bottom": (middle_x, bottom - 1 - inset)}
            phase["interior_hits"] = {name: self.title.expect_hit(f"Interior near {name}", point, HTCLIENT)
                                      for name, point in points.items()}
        except SmokeFailure as error:
            phase["hit_test_error"] = str(error)

        phase["paint"] = self.paint(window)
        if (window, client) != (self.bounds(), self.title.client_bounds()):
            raise SmokeFailure("Astra's geometry changed while the frame edge strips were sampled")

    def paint(self, window):
        if self.high_contrast:
            return {"status": "skipped_high_contrast"}
        self.browser.require_owned(self.frame)
        visible = w.RECT()
        hr = self.dwm_attribute(self.frame, DWMWA_EXTENDED_FRAME_BOUNDS,
                                ctypes.byref(visible), ctypes.sizeof(visible))
        if hr < 0:
            return {"status": "unverified", "reason": f"DWM frame bounds HRESULT 0x{hr & 0xFFFFFFFF:08x}"}

        # A window DC covers the HWND's bounds, including invisible resize
        # pixels outside its DWM surface. Intersect with the visible frame and
        # keep every sampled strip well clear of DWM's rounded corners.
        left, top, right, bottom = window
        x0, x1 = max(left, visible.left) - left, min(right, visible.right) - left
        y0, y1 = max(top, visible.top) - top, min(bottom, visible.bottom) - top
        width, height = x1 - x0, y1 - y0
        px = self.title.px
        if min(width, height) < px(160):
            return {"status": "unverified", "reason": "The frame is too small to sample away from corners"}

        y_positions = range(y0 + height // 3, y0 + 3 * height // 4, px(13))
        x_positions = range(x0 + width // 4, x0 + 3 * width // 4, px(13))
        dc = self.get_window_dc(self.frame)
        if not dc:
            return {"status": "unverified", "reason": str(win_error("GetWindowDC"))}
        try:
            strips = {
                "left": self.strip(dc, y_positions, lambda depth, y: (x0 + depth, y)),
                "right": self.strip(dc, y_positions, lambda depth, y: (x1 - 1 - depth, y)),
                "bottom": self.strip(dc, x_positions, lambda depth, x: (x, y1 - 1 - depth)),
            }
        finally:
            self.release_dc(self.frame, dc)
        statuses = {strip["status"] for strip in strips.values()}
        paint_status = "failed" if "failed" in statuses else "unverified"
        if statuses == {"passed"}:
            paint_status = "passed"
        return {"status": paint_status, "visible_frame_bounds": [visible.left, visible.top,
                                                                visible.right, visible.bottom],
                "edges": strips}

    def strip(self, dc, along, point):
        px = self.title.px
        lines = []
        run = longest = 0
        # Pair each edge pixel with one farther inside on the same scan line.
        # This keeps textured wallpaper from being mistaken for a white band.
        for depth in range(px(1), px(12)):
            reference_depth = depth + px(18)
            valid = dark = white = unexpected_white = 0
            for position in along:
                edge = self.get_pixel(dc, *point(depth, position))
                reference = self.get_pixel(dc, *point(reference_depth, position))
                if CLR_INVALID in (edge, reference):
                    continue
                edge, reference = rgb(edge), rgb(reference)
                valid += 1
                dark += 12 <= max(reference) < 192
                white += min(edge) >= 240
                unexpected_white += min(edge) >= 240 and min(reference) < 216
            trusted = valid * 5 >= len(along) * 4 and dark * 5 >= len(along) * 4
            bright_band = trusted and unexpected_white * 10 >= len(along) * 7
            run = run + 1 if bright_band else 0
            longest = max(longest, run)
            lines.append({"depth": depth, "reference_depth": reference_depth, "valid_pairs": valid,
                          "dark_reference_pairs": dark, "white_edge_pairs": white,
                          "unexpected_white_pairs": unexpected_white, "trusted": trusted})
        result = {"status": "unverified", "sample_pairs_per_depth": len(along), "strip": lines,
                  "longest_white_band_pixels": longest}
        if longest >= px(2):
            result["status"] = "failed"
        elif all(sample["trusted"] for sample in lines):
            result["status"] = "passed"
        return result


def select_dark_theme(browser, frame, popup):
    browser.post(popup.menu(), WM_CHAR, ord("s"), 1)  # &Settings
    pane = wait_for_settings_tab(browser, wait_for, frame)
    select_settings_category(browser, pane, "Appearance", wait_for)
    preview = get_settings_control(browser, pane, THEME_PREVIEWS["Dark"][0])
    already_dark = control_checked(browser, preview)
    if preview:
        browser.post(preview, BM_CLICK)
        wait_for("the dark theme radio", lambda: control_checked(browser, preview))
    else:
        control = wait_for("the theme control", lambda: get_settings_control(browser, pane, THEME_CONTROL))
        if browser.send(control, CB_SELECTSTRING, CB_ERR, ctypes.create_unicode_buffer("Dark")) == CB_ERR:
            raise SmokeFailure("The theme control has no Dark option")
        notify_combo_changed(browser, pane, control, THEME_CONTROL)
    if not already_dark:
        wait_for("the dark theme to apply", lambda: settings_status(browser, pane) == "Changes saved")
    close_settings_tab(browser, wait_for, frame, pane)


def observe_session(job, report, *, private):
    frame = wait_for("the owned Astra frame", lambda: job.main_window("Astra"))
    browser = OwnedBrowser(job, frame)
    probe = FrameEdges(browser, frame)
    popup = PopupTransitions(browser, frame)
    title = "New tab — Astra Private" if private else "New tab — Astra"
    wait_for("Astra's native New Tab page", lambda: job.owned_title(frame) == title)
    report.update(dpi=probe.title.dpi, high_contrast=probe.high_contrast)
    if not probe.high_contrast:
        select_dark_theme(browser, frame, popup)
        report["theme"] = "dark"
        wait_for("New Tab after changing the theme", lambda: job.owned_title(frame) == title)

    phases = report["phases"]
    probe.observe(phases.setdefault("startup", {}))
    name = ABOUT_TITLE if private else "Bookmarks"
    browser.post(popup.menu(), WM_CHAR, ord("a" if private else "b"), 1)
    dialog = wait_for(f"the frame-owned {name} surface", lambda: popup.popup("#32770", name))
    if private:
        wait_for("About to disable its owner", lambda: not popup.enabled(frame))
        report["about_modal"] = {"owner_disabled": True, "dialog_active": popup.active_window() == dialog}
        browser.post(dialog, TDM_CLICK_BUTTON, IDCLOSE)
    else:
        enabled = bool(popup.enabled(frame))
        report["bookmarks_flyout"] = {"owner_enabled": enabled, "dialog_active": popup.active_window() == dialog}
        if not enabled:
            raise SmokeFailure("The Bookmarks flyout disabled its Astra frame")
        browser.post(dialog, WM_CLOSE)
    wait_for(f"Astra to return from {name}", popup.returned)
    phase = MODES["private" if private else "regular"]
    returned = phases.setdefault(phase, {"owner_enabled": True, "frame_active": popup.active_window() == frame})
    probe.observe(returned)
    returned["restored_original_bounds"] = returned["window_bounds"] == phases["startup"]["window_bounds"]
    report["graceful_exit"] = job.graceful_exit("Astra")


def run(exe, desktop, report):
    profile = runner.disposable_profile()
    try:
        candidate = runner.Browser("Astra", exe, report["sha256"][:16])
        runner.verify_profile_policy(candidate)
        argv, env = runner.browser_command(candidate, profile, (), "fresh")
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking --proxy-server=http://127.0.0.1:9 --proxy-bypass-list=127.0.0.1"
        )
        with physical_pixels():
            api = runner.Windows()
            for mode, return_phase in MODES.items():
                sample = report["sessions"][mode] = {"phases": {}}
                private = mode == "private"
                try:
                    with runner.Job(api, [*argv, "--private"] if private else argv, env, desktop=desktop) as job:
                        observe_session(job, sample, private=private)
                except (OSError, RuntimeError) as error:
                    sample["error"] = str(error)
                sample["status"] = status(sample, return_phase)
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def status(report, return_phase):
    phases = report["phases"]
    if any(phase.get("geometry") == "failed" or phase.get("paint", {}).get("status") == "failed"
           for phase in phases.values()):
        return "failed_frame_edges"
    if any("hit_test_error" in phase for phase in phases.values()):
        return "failed_resize_hit_test"
    if phases.get(return_phase, {}).get("restored_original_bounds") is False:
        return "failed_popup_restore"
    if "error" in report or phases.keys() != {"startup", return_phase} or not report.get("graceful_exit"):
        return "inconclusive"
    if any(phase["paint"]["status"] == "unverified" for phase in phases.values()):
        return "geometry_passed_paint_unverified"
    return "passed"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or exe.name.lower() != "astra.exe" or not exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    args.out.mkdir(parents=True, exist_ok=False)
    with exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "sessions": {},
                  "desktop": "isolated_non_input",
                  "capture": "GetWindowDC/GetPixel within the owned HWND's DWM visible bounds"}
    try:
        run_on_desktop(lambda desktop: run(exe, desktop, report))
    except (OSError, RuntimeError) as error:
        report["error"] = str(error)
    statuses = [sample["status"] for sample in report["sessions"].values()]
    report["status"] = "inconclusive"
    if "error" not in report and report.get("profile_removed") and report["sessions"].keys() == MODES.keys():
        report["status"] = next((status for status in statuses if status != "passed"), "passed")
    result = args.out / "report.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(result, report["status"])
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
