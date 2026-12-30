"""Verify native Back and Forward history menus with local pages on a private desktop."""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import sys

from caption_paint_live import fixture_environment
from frame_effects_live import physical_pixels
from hosted_gestures import post_right_click, verify_candidate
from isolated_desktop import run_on_desktop
from keyboard_nav import GuiThreadInfo, VK_ESCAPE
from msaa_live import ROLE_PUSH_BUTTON, VK_DOWN, client_for, require
from site_efficiency import runner
from smoke import VK_RETURN, bind, loopback_fixture
from surfaces_live import BLANK, Review, wait_for
from titlebar import HTCLIENT, TitleBar, packed_point


WM_CONTEXTMENU = 0x007B
MF_HILITE, MF_UNAVAILABLE, INVALID_ITEM = 0x0080, 0x0003, 0xFFFFFFFF


def title(page):
    return f"Astra Fixture {page.title()}"


class TravelHistory(Review):
    def __init__(self, job, frame, out, *, hosted=False):
        super().__init__(job, frame, out, {})
        self.native = self.browser.native
        self.titlebar = TitleBar(self, frame)
        self.hosted = hosted
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.item_id = bind(user, "GetMenuItemID", w.UINT, w.HMENU, ctypes.c_int)
        self.item_state = bind(user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)

    def wait_for_page(self, server, page, previous_beacons):
        expected = (f"{title(page)} — Astra", server.url(page))
        wait_for(f"the {title(page)} document",
                 lambda: server.beacons(page) > previous_beacons and self.browser.state(self.frame) == expected)

    def open_history(self, name, pages, evidence):
        with client_for(self, self.frame) as client:
            button = client.find(client.children(), name, ROLE_PUSH_BUTTON)
            left, top, width, height = client.location(button)
        point = (left + width // 2, top + height // 2)
        self.titlebar.expect_hit(name, point, HTCLIENT)
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        active = bool(self.gui(self.thread, ctypes.byref(info)) and info.active == self.frame)
        evidence.update(button_bounds=(left, top, width, height), click=point,
                        frame_foreground=self.foreground() == self.frame, frame_active=active)
        require(not self.menus(), "A menu was already open before requesting navigation history")
        if self.hosted:
            post_right_click(self.browser, self.frame, point)
        else:
            self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, packed_point(*point))
        popup = runner.wait_for(lambda: next(iter(self.menus()), None), 3, 0.02)
        require(popup, f"Right-clicking {name} did not open a native history menu")

        self.browser.require_owned(popup)
        popup_bounds = self.api.bounds(popup)
        require(popup_bounds, f"Could not read the bounds of the {name} history menu")
        evidence["menu_bounds"] = popup_bounds
        tolerance = self.titlebar.px(8)
        require(abs(popup_bounds[0] - left) <= tolerance and abs(popup_bounds[1] - top - height) <= tolerance,
                f"The {name} history menu did not open below and aligned with its button")

        handle, labels = self.labels(popup)
        placeholder = "No earlier pages" if name == "Back" else "No later pages"
        expected = [title(page) for page in pages] or [placeholder]
        expected.extend(("", "Manage history"))
        evidence["labels"] = labels
        require(labels == expected, f"Unexpected {name} history labels: {labels}")
        commands = {label: self.item_id(handle, index) for index, label in enumerate(labels) if label}
        evidence["command_ids"] = commands
        require(len(set(commands.values())) == len(commands)
                and all(0 < command < INVALID_ITEM for command in commands.values()),
                f"The {name} entries do not have distinct native command IDs")
        for label, command in commands.items():
            state = self.item_state(handle, command, 0)  # MF_BYCOMMAND
            disabled = bool(state & MF_UNAVAILABLE)
            require(state != INVALID_ITEM and disabled == (label == placeholder),
                    f"The {label} history command has the wrong availability")
        return popup, handle, labels, commands

    def select_history_entry(self, menu, page, evidence):
        popup, handle, labels, commands = menu
        label = title(page)
        command = commands[label]
        # Highlight the row with USER32 and verify its native command ID before
        # activating it through the same menu loop as an interactive selection.
        for _ in range(labels.index(label) + 1):
            self.browser.stroke(popup, VK_DOWN, True)

        def highlighted():
            self.browser.require_owned(popup)
            state = self.item_state(handle, command, 0)
            return state != INVALID_ITEM and state & MF_HILITE

        require(runner.wait_for(highlighted, 2, 0.02), f"History command {command} for {label} did not highlight")
        self.browser.stroke(popup, VK_RETURN, True)
        require(runner.wait_for(lambda: not self.menus(), 3, 0.02), "The history menu did not close after selection")
        evidence["selected_command"] = command

    def run(self, server, evidence):
        wait_for("the native New Tab page", lambda: self.browser.state(self.frame) == BLANK)
        for page in ("one", "two", "three"):
            previous_beacons = server.beacons(page)
            self.browser.navigate(self.frame, server.url(page))
            self.wait_for_page(server, page, previous_beacons)

        back = evidence["back"] = {}
        menu = self.open_history("Back", ("two", "one"), back)
        previous_beacons = server.beacons("one")
        self.select_history_entry(menu, "one", back)
        self.wait_for_page(server, "one", previous_beacons)
        back["destination"] = server.url("one")

        forward = evidence["forward"] = {}
        menu = self.open_history("Forward", ("two", "three"), forward)
        previous_beacons = server.beacons("three")
        self.select_history_entry(menu, "three", forward)
        self.wait_for_page(server, "three", previous_beacons)
        forward["destination"] = server.url("three")

        no_forward = evidence["no_forward"] = {}
        popup, _, _, _ = self.open_history("Forward", (), no_forward)
        self.browser.stroke(popup, VK_ESCAPE, True)
        require(runner.wait_for(lambda: not self.menus(), 3, 0.02), "Escape did not dismiss the history menu")
        require(self.browser.state(self.frame) == (f"{title('three')} — Astra", server.url("three")),
                "Dismissing the history menu changed the current page")


def run(exe, out, desktop, report):
    candidate = runner.Browser("Astra", exe, report["sha256"][:16])
    runner.verify_profile_policy(candidate)
    profile = runner.disposable_profile()
    try:
        argv, env = runner.browser_command(candidate, profile, (), "fresh")
        with physical_pixels(), loopback_fixture() as server, runner.Job(
            runner.Windows(), argv, fixture_environment(env, server), desktop=desktop
        ) as job:
            frame = wait_for("the owned Astra frame", lambda: job.main_window("Astra"))
            probe = TravelHistory(job, frame, out, hosted=desktop is None)
            try:
                probe.run(server, report["checks"])
            finally:
                try:
                    if menus := probe.menus():
                        probe.browser.stroke(menus[0], VK_ESCAPE, True)
                        runner.wait_for(lambda: not probe.menus(), 2, 0.02)
                finally:
                    with server.lock:
                        report["fixture"] = {"requests": sum(server.documents.values()),
                                             "ready": sum(server.ready.values())}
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
