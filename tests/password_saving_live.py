"""Verify Astra's WebView2 password-saving preferences on a non-input desktop.

    python -B tests/isolated_checks.py --exe target/release/astra.exe \
        --out out/password-saving --seconds 60 password_saving_live

The loopback pages contain no input fields. This test reads the WebView2
preference through Astra's native tools and never opens a credential vault.
"""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

from credential_storage_live import CredentialRun
from features import IDOK, WM_COMMAND
from isolated_checks import check_desktop
from msaa_live import ROLE_PUSH_BUTTON, client_for, require
from origin_live import (
    CREDENTIAL_STORAGE, DC_HASDEFID, DM_GETDEFID, EXISTING_PASSWORDS,
    IDCANCEL, PASSWORD_OFF, PASSWORD_TOOLS,
)
from smoke import SmokeFailure, loopback_fixture
from wizard import disposable_workspace


TITLE = "WebView2 password saving"
PASSWORD_ON = "WebView2 password autosave is on. General autofill is off."
SAVING_RESULT = {
    True: "WebView2 password saving is on for this Astra profile.",
    False: ("WebView2 password saving is off for this Astra profile. "
            "Previously saved passwords can still autofill until you remove them."),
}


class PasswordSavingRun(CredentialRun):
    profile_name = "Password Saving Fixture"

    def context(self):
        return self.browser.state(self.frame), self.tab_count()

    def require_context(self, before):
        require(self.browser.frames() == [self.frame] and self.context() == before,
                "The password preference action changed the browsing context")

    def require_default_no(self, prompt):
        require(self.scalar(prompt, DM_GETDEFID) == ((DC_HASDEFID << 16) | IDCANCEL),
                "The password preference confirmation does not default to No")

    def set_saving(self, *, enabled, accept):
        before = self.context()
        verb = "Turn on" if enabled else "Turn off"
        menu = self.open_password_tools()
        action = f"{verb} WebView2 password saving…"
        self.select_row(menu, action)
        prompt = self.dialog(TITLE)
        text = self.detail(prompt)
        require(text.startswith(f"{verb} WebView2 password saving for the Astra profile {self.profile_name}?"),
                "The password-saving confirmation did not name the current Astra profile")
        if enabled:
            require("every website in this profile" in text
                    and "offer to save passwords after sign-in" in text,
                    "The password-saving confirmation omitted the scope or save prompt")
        else:
            require(EXISTING_PASSWORDS in text,
                    "The turn-off confirmation did not explain existing-password autofill")
        self.require_default_no(prompt)
        self.browser.post(prompt, WM_COMMAND, IDOK if accept else IDCANCEL)
        self.wait("the password-saving confirmation to close", lambda: prompt not in self.windows())
        if accept:
            result = self.dialog(TITLE)
            require(self.detail(result) == SAVING_RESULT[enabled],
                    "WebView2 did not confirm the requested password-saving state")
            self.close_dialog(result)
        else:
            picker = self.dialog(PASSWORD_TOOLS)
            require(action in self.list_rows(picker)[1]
                    and not any(self.title(hwnd) == TITLE for hwnd in self.windows()),
                    "Declining changed the available action or produced a completion dialog")
            self.close_dialog(picker)
        self.require_context(before)

    def visit(self, page, *, private=False):
        url = self.fixture.url(page)
        before = self.fixture.beacons(page)
        suffix = "Astra Private" if private else "Astra"
        expected = f"Astra Fixture {page.title()} — {suffix}", url
        self.browser.navigate(self.frame, url)
        self.wait(f"committed loopback page {page}", lambda: self.fixture.beacons(page) > before
                  and self.browser.state(self.frame) == expected)

    def new_view(self):
        count = self.tab_count()
        with client_for(self, self.frame) as client:
            button = client.find(client.children(), "New tab", ROLE_PUSH_BUTTON)
            client.invoke(button)
        self.wait("a new native tab", lambda: self.tab_count() == count + 1
                  and self.browser.state(self.frame) == ("New tab — Astra", ""))

    def read_current_view(self, expected):
        before = self.context()
        origin = self.fixture.url("one").removesuffix("/smoke/one")
        # Site information reads the active view's runtime settings even with
        # multiple tabs. Always decline its Windows Credential Manager handoff.
        self.open_site_credentials(SimpleNamespace(origin=origin))
        prompt = self.dialog(CREDENTIAL_STORAGE)
        lines = self.detail(prompt).splitlines()
        require(lines and lines[0] == expected and EXISTING_PASSWORDS in lines
                and lines[-1] == "Open Windows Credential Manager?",
                "The current WebView2 view reported an unexpected password-saving or autofill state")
        self.require_default_no(prompt)
        self.browser.post(prompt, WM_COMMAND, IDCANCEL)
        self.wait("the Windows Credential Manager handoff to close", lambda: prompt not in self.windows())
        self.require_context(before)

    def exercise(self, checks):
        with self.start(label="fresh"):
            self.read_password_tools(PASSWORD_OFF)
            checks["default"] = "A fresh regular profile reported password saving and general autofill off."
            self.set_saving(enabled=True, accept=False)
            self.read_password_tools(PASSWORD_OFF)
            checks["decline"] = "The confirmation defaulted to No. Declining preserved the off setting."

            self.visit("one")
            self.read_current_view(PASSWORD_OFF)
            self.set_saving(enabled=True, accept=True)
            self.read_current_view(PASSWORD_ON)
            checks["enable"] = "Confirmed opt-in took effect in the existing WebView2 view."
            self.new_view()
            self.visit("two")
            self.read_current_view(PASSWORD_ON)
            checks["new_view"] = "A newly created WebView2 view reported saving on and general autofill off."

        other = PasswordSavingRun(self.args, self.fixture, self.profile)
        other.profile_name = "Other Password Saving Fixture"
        with other.start(label="other-profile"):
            other.read_password_tools(PASSWORD_OFF)
        checks["other_profile"] = "A separate regular profile under the same Astra data root reported off."

        with self.start(private=True):
            self.check_private_menu()
            self.visit("three", private=True)
            self.read_current_view(PASSWORD_OFF)
        checks["private"] = "Private Tools disabled password preferences, and its WebView2 view reported off."

        with self.start(label="restarted-on"):
            self.read_password_tools(PASSWORD_ON)
            self.visit("four")
            self.read_current_view(PASSWORD_ON)
            checks["restarted_on"] = "Profile status and the new WebView2 view reported on after relaunch."
            self.set_saving(enabled=False, accept=False)
            self.read_current_view(PASSWORD_ON)
            checks["decline_disable"] = "Declining to turn saving off preserved the existing opt-in."
            self.set_saving(enabled=False, accept=True)
            self.read_current_view(PASSWORD_OFF)
            checks["disable"] = "Confirmed opt-out returned the live WebView2 view to off."

        with self.start(label="restarted-off"):
            self.read_password_tools(PASSWORD_OFF)
        checks["restarted_off"] = "The same profile reported off after the final relaunch."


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
    args.out.mkdir(parents=True, exist_ok=False)
    with args.exe.open("rb") as executable:
        sha256 = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "sha256": sha256,
        "scope": "Profile preference and live runtime readback using disposable state and form-free loopback pages",
        "checks": {},
    }
    try:
        with disposable_workspace() as profile, loopback_fixture() as fixture:
            PasswordSavingRun(args, fixture, profile).exercise(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
