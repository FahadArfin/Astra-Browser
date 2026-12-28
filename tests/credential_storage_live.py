"""Verify the password-only clear command on a disposable non-input desktop."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as wt
import hashlib
import json
from pathlib import Path
import subprocess
import sys

from address_ops_live import MF_BYPOSITION, MF_UNAVAILABLE, OBJID_CLIENT, MenuBarInfo
from features import IDOK, VK_ESCAPE, WM_COMMAND
from isolated_checks import check_desktop
from msaa_live import require
from origin_live import DC_HASDEFID, DM_GETDEFID, IDCANCEL, PASSWORD_OFF, PASSWORD_TOOLS, OriginRun, local_origin
from smoke import Browser, SmokeFailure, bind
from msaa_live import click_main_menu
from wizard import WM_CHAR, disposable_workspace


PROFILE = "Credential Fixture"
TITLE = "Remove saved WebView2 passwords"
ACTION = f"{TITLE}…"
COMPLETED = "WebView2 reported that saved passwords were cleared for this profile."


class CredentialRun(OriginRun):
    profile_name = PROFILE

    @contextmanager
    def start(self, *, private=False, label=None):
        label = label or ("private" if private else "regular")
        output = self.args.out / label
        output.mkdir()
        launch_args = ("--profile", self.profile_name, "--no-address-menu-clipboard")
        if private:
            launch_args += ("--private",)
        self.browser = Browser(self.native, self.args.exe, self.profile, output, restore=False,
                               launch_args=launch_args)
        try:
            self.frame = self.wait(f"{label} Astra start page", self.first_frame)
            self.wait(f"blank {label} browsing context", lambda: self.browser.state(self.frame)
                      == (f"New tab — Astra{' Private' if private else ''}", ""))
            yield
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()
        require(self.browser.process.poll() == 0, f"The disposable {label} Astra process failed to exit cleanly")

    def remove_passwords(self, *, accept):
        before = self.browser.state(self.frame), self.tab_count()
        self.select_row(self.open_password_tools(), ACTION)
        prompt = self.dialog(TITLE)
        content = self.detail(prompt)
        require(content.startswith(f"Remove all saved WebView2 passwords from the Astra profile {self.profile_name}?")
                and "every website" in content and "cannot be undone" in content,
                "The confirmation omitted the named profile, all-site scope, or permanence")
        require(all(text in content for text in (
            "Other Astra profiles", "Windows Credential Manager", "password manager extensions",
        )), "The confirmation omitted other credential stores")
        require(self.scalar(prompt, DM_GETDEFID) == ((DC_HASDEFID << 16) | IDCANCEL),
                "The credential deletion confirmation does not default to No")
        self.browser.post(prompt, WM_COMMAND, IDOK if accept else IDCANCEL)
        self.wait("the credential deletion confirmation to close", lambda: prompt not in self.windows())
        if accept:
            result = self.dialog(TITLE)
            require(self.detail(result) == COMPLETED, "WebView2 did not confirm the password-only clear")
            self.close_dialog(result)
        else:
            menu = self.dialog(PASSWORD_TOOLS)
            require(not any(self.title(hwnd) == TITLE for hwnd in self.windows()),
                    "Declining password deletion produced a result dialog")
            self.close_dialog(menu)
        require(self.browser.frames() == [self.frame]
                and (self.browser.state(self.frame), self.tab_count()) == before,
                "The credential action changed the fixture's frame, tab count, or current page")

    def check_private_menu(self):
        def popup(exclude=None):
            return next((hwnd for hwnd in self.windows()
                         if hwnd != exclude and self.class_name(hwnd) == "#32768"), None)

        click_main_menu(self.browser, self.frame)
        main = self.wait("private Astra main menu", popup)
        self.browser.post(main, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait("private Astra Tools submenu", lambda: popup(main))
        try:
            user = ctypes.WinDLL("user32", use_last_error=True)
            menu_info = bind(user, "GetMenuBarInfo", wt.BOOL, wt.HWND, wt.LONG, wt.LONG,
                             ctypes.POINTER(MenuBarInfo))
            item_count = bind(user, "GetMenuItemCount", ctypes.c_int, wt.HMENU)
            item_text = bind(user, "GetMenuStringW", ctypes.c_int, wt.HMENU, wt.UINT,
                             wt.LPWSTR, ctypes.c_int, wt.UINT)
            item_state = bind(user, "GetMenuState", wt.UINT, wt.HMENU, wt.UINT, wt.UINT)
            info = MenuBarInfo(size=ctypes.sizeof(MenuBarInfo))
            require(menu_info(tools, OBJID_CLIENT, 0, ctypes.byref(info)) and info.menu,
                    "Could not read the owned Tools submenu")
            states = []
            for index in range(item_count(info.menu)):
                label = ctypes.create_unicode_buffer(256)
                item_text(info.menu, index, label, len(label), MF_BYPOSITION)
                if label.value.replace("&", "").startswith(PASSWORD_TOOLS):
                    states.append(item_state(info.menu, index, MF_BYPOSITION))
            require(len(states) == 1 and states[0] != 0xFFFFFFFF and states[0] & MF_UNAVAILABLE,
                    "Private Tools did not show Passwords and autofill as unavailable")
        finally:
            for menu in (tools, main):
                if menu in self.windows():
                    self.browser.stroke(menu, VK_ESCAPE, True)
                    self.wait("private menu to close", lambda: menu not in self.windows())

    def run(self, first, second):
        with self.start():
            self.remove_passwords(accept=True)
            self.read_password_tools(PASSWORD_OFF)
            self.probe(first, "seed", "seeded")
            self.probe(second, "seed", "seeded")
            self.read_password_tools(PASSWORD_OFF)
            self.probe(first, "read", "stored")
            self.probe(second, "read", "stored")
            for accept in (False, True):
                self.remove_passwords(accept=accept)
                self.probe(first, "read", "stored")
                self.probe(second, "read", "stored")
        with self.start(private=True):
            self.check_private_menu()
        return {
            "default_choice": "No",
            "blank_start": "WebView2 reported successful completion with the start page and tab count unchanged.",
            "live_tab": "Decline produced no completion dialog. Accept produced WebView2 success.",
            "preference_status": "Native start and a live tab reported both preferences off and explained existing-password autofill and removal.",
            "site_data": "Both loopback origins retained synthetic cookies and local storage after status, decline and accept.",
            "private_start": "Passwords and autofill was disabled in the native Tools menu.",
            "credential_data": "No credentials were seeded or inspected. The fixture did not measure deletion of an existing password.",
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    check_desktop()
    args.timeout = 6
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {}}
    try:
        with (disposable_workspace() as profile,
              local_origin("127.0.0.1", 1) as first,
              local_origin("localhost", 2) as second):
            report["checks"]["ASTRA-0622"] = CredentialRun(args, first, profile).run(first, second)
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
