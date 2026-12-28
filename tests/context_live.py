"""Verify Astra's native context-menu routing on a private Windows desktop."""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import sys

from frame_effects_live import physical_pixels
from hosted_gestures import post_right_click, verify_candidate
from isolated_desktop import run_on_desktop
from keyboard_nav import VK_ESCAPE
from msaa_live import ROLE_MENU_BUTTON, ROLE_PAGE_TAB, client_for, require
from settings_tab import SETTINGS_URL, close_settings_tab, wait_for_settings_tab
from site_efficiency import runner
from smoke import WM_SETTEXT, bind, win_error
from surfaces_live import BLANK, Review, wait_for
from titlebar import HTCLIENT, WM_LBUTTONDOWN, WM_LBUTTONUP, TitleBar, packed_point


WM_CONTEXTMENU = 0x007B
CWP_SKIPINVISIBLE = 0x0001


class ContextProbe(Review):
    def __init__(self, job, frame, out, *, hosted=False):
        super().__init__(job, frame, out, {})
        self.native = self.browser.native
        self.title = TitleBar(self, frame)
        self.hosted = hosted
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.to_client = bind(user, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.child_at = bind(user, "ChildWindowFromPointEx", w.HWND, w.HWND, w.POINT, w.UINT)

    def client_point(self, hwnd, point):
        self.browser.require_owned(hwnd)
        client = w.POINT(*point)
        if not self.to_client(hwnd, ctypes.byref(client)):
            raise win_error("ScreenToClient for the context-menu target")
        return client

    def popup(self):
        return next((hwnd for hwnd in self.windows() if self.api.class_name(hwnd) == "#32768"), None)

    def dismiss_popup(self, popup):
        self.browser.stroke(popup, VK_ESCAPE, True)
        require(runner.wait_for(lambda: not self.popup(), 3, 0.02), "The native menu did not close")

    def control_center(self, label, role):
        with client_for(self, self.frame) as client:
            control = client.find(client.children(), label, role, prefix=True)
            x, y, width, height = client.location(control)
        point = (x + width // 2, y + height // 2)
        self.title.expect_hit(label, point, HTCLIENT)
        return point

    def right_click(self, hwnd, point):
        # Each application path receives the context notification from the real
        # target HWND, using coordinates without moving the system pointer.
        client = self.client_point(hwnd, point)
        require(self.child_at(hwnd, client, CWP_SKIPINVISIBLE) == hwnd,
                f"Context-menu point {point} did not hit the intended window")
        if self.hosted:
            post_right_click(self.browser, hwnd, point)
        else:
            self.browser.post(hwnd, WM_CONTEXTMENU, hwnd, packed_point(*point))

    def expect_no_popup(self, name, hwnd, point, checks):
        require(not self.popup(), f"A menu was already open before checking {name}")
        self.right_click(hwnd, point)
        unexpected = runner.wait_for(self.popup, 0.30, 0.02)
        if unexpected:
            raise RuntimeError(f"Right-click on {name} opened a menu: {self.labels(unexpected)[1]}")
        checks[name] = {"point": point, "popup": False}

    def expect_popup(self, name, point, expected, checks):
        popup = runner.wait_for(self.popup, 3, 0.02)
        require(popup, f"No native menu opened for {name}")
        captions = [label.partition("\t")[0].replace("&", "") for label in self.labels(popup)[1] if label]
        require(expected <= set(captions), f"Unexpected {name} menu items: {captions}")
        checks[name] = {"point": point, "items": captions}
        return popup

    def run(self, checks):
        frame = self.frame
        wait_for("the native New Tab page", lambda: self.browser.state(frame) == BLANK)
        menu = self.control_center("Astra menu", ROLE_MENU_BUTTON)
        tab = self.control_center("New tab", ROLE_PAGE_TAB)
        rect = self.title.read_client_rect()
        blank = self.title.screen_point(self.title.px(12), rect.bottom - self.title.px(32))
        self.title.expect_hit("New Tab background", blank, HTCLIENT)
        self.expect_no_popup("new_tab_background", frame, blank, checks)
        self.expect_no_popup("toolbar_menu_button", frame, menu, checks)

        self.right_click(frame, tab)
        popup = self.expect_popup("tab_context_menu", tab, {"Duplicate tab", "Close tab"}, checks)
        self.dismiss_popup(popup)

        client = self.client_point(frame, menu)
        click = packed_point(client.x, client.y)
        self.browser.post(frame, WM_LBUTTONDOWN, 1, click)
        self.browser.post(frame, WM_LBUTTONUP, 0, click)
        popup = self.expect_popup("explicit_main_menu", menu, {"Settings", "Exit"}, checks)
        self.choose(popup, "Settings")

        pane = wait_for_settings_tab(self.browser, wait_for, frame)
        wait_for("the Settings page", lambda: self.browser.state(frame) == ("Settings — Astra", SETTINGS_URL))
        x, y, width, height = self.api.bounds(pane)
        # Try the gap beside the category rail, then the margin between the
        # Settings cards and the scrollbar. Check that the pane owns the point.
        candidates = ((x + column, y + row)
                      for column in (width * 3 // 10, width - self.title.px(19))
                      for row in (height // 2, height // 3, height * 2 // 3))
        blank = next((point for point in candidates
                      if self.child_at(pane, self.client_point(pane, point), CWP_SKIPINVISIBLE) == pane), None)
        require(blank, "Could not locate an uncovered part of the native Settings pane")
        self.expect_no_popup("settings_background", pane, blank, checks)
        close_settings_tab(self.browser, wait_for, frame, pane)
        wait_for("the original New Tab page", lambda: self.browser.state(frame) == BLANK)

        edit = self.browser.address(frame)
        require(edit, "The native address edit is missing")
        text = ctypes.create_unicode_buffer("https://example.test/?utm_source=context-live")
        require(self.browser.send(edit, WM_SETTEXT, 0, text), "Could not enter the address menu fixture text")
        x, y, width, height = self.api.bounds(edit)
        address_point = (x + width // 2, y + height // 2)
        self.right_click(edit, address_point)
        popup = self.expect_popup("address_edit_menu", address_point, {"Copy", "Select all"}, checks)
        self.dismiss_popup(popup)


def run(exe, out, desktop, report):
    candidate = runner.Browser("Astra", exe, report["sha256"][:16])
    runner.verify_profile_policy(candidate)
    profile = runner.disposable_profile()
    try:
        argv, env = runner.browser_command(candidate, profile, (), "fresh")
        argv.append("--no-address-menu-clipboard")
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking --proxy-server=http://127.0.0.1:9"
        )
        with physical_pixels(), runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
            frame = wait_for("the owned Astra frame", lambda: job.main_window("Astra"))
            probe = ContextProbe(job, frame, out, hosted=desktop is None)
            try:
                probe.run(report["checks"])
            finally:
                try:
                    if popup := probe.popup():
                        probe.dismiss_popup(popup)
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra")
            require(report["graceful_exit"], "The disposable Astra process did not exit gracefully")
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    require(report["profile_removed"], "The disposable Astra profile could not be removed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--hosted-display", action="store_true")
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or exe.name.lower() != "astra.exe" or not exe.is_file():
        parser.error("Provide an existing Astra.exe and run on Windows with 64-bit Python")
    out.mkdir(parents=True, exist_ok=False)
    with exe.open("rb") as executable:
        report = {"exe": str(exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
                  "desktop": "isolated_non_input", "status": "failed", "checks": {}}
    try:
        if args.hosted_display:
            verify_candidate(exe, report["sha256"])
            report["desktop"] = "hosted_input"
            run(exe, out, None, report)
        else:
            run_on_desktop(lambda desktop: run(exe, out, desktop, report))
        report["status"] = "passed"
    except (OSError, RuntimeError) as error:
        report["error"] = str(error)
    result = out / "report.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(result, report["status"], report.get("error", ""))
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
