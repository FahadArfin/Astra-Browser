"""Check Astra's native origin controls in a disposable, isolated loopback session."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

from features import FeatureRun, GW_OWNER, IDOK, LB_SETCURSEL, WM_COMMAND
from isolated_checks import check_desktop
from msaa_live import ROLE_PAGE_TAB, ROLE_PUSH_BUTTON, client_for, require
from keyboard_nav import GuiThreadInfo
from settings_tab import (
    close_settings_tab, get_settings_control, settings_category_is_current, wait_for_settings_tab,
)
from site_information import (
    COOKIES_AND_SITE_DATA, MORE_SITE_INFORMATION, SITE_INFORMATION, click_site_action,
    open_site_subpanel, site_panel,
)
from smoke import Browser, SmokeFailure, WM_GETTEXT, bind
from msaa_live import click_main_menu
from wizard import WM_CHAR


TITLE = "Astra Origin Fixture"
IDCANCEL = 2
DM_GETDEFID = 0x0400
DC_HASDEFID = 0x534B
CREDENTIAL_STORAGE = "Password storage and Windows Credential Manager"
PASSWORD_TOOLS = "Passwords and autofill"
PASSWORD_STATUS = "Built-in password and autofill status"
PASSWORD_OFF = "WebView2 password autosave and general autofill are off for this profile."
EXISTING_PASSWORDS = "WebView2 can still autofill previously saved passwords when password autosave is off."
QUERY = "fixture-query="
FRAGMENT = "#fixture-fragment"
PROBES = {
    "seed": """
        if (names().length || localStorage.length) return signal('unexpected-state');
        for (const name of expected) document.cookie = name + '=fixture; Path=/; SameSite=Strict';
        localStorage.setItem('astra_origin', location.origin);
        return signal(cookiesMatch() && storageMatches() ? 'seeded' : 'unexpected-state');
    """,
    "read": """
        return signal(!cookiesMatch() ? 'unexpected-state' : storageMatches() ? 'stored' :
            localStorage.length === 0 ? 'cleared' : 'unexpected-state');
    """,
    "popup": """
        if (navigator.userActivation.hasBeenActive) return signal('unexpected-state');
        window.open('/origin/target', '_blank', 'noopener');
        await signal('popup-attempted');
        await new Promise(resolve => setTimeout(resolve, 600));
        return signal('popup-settled');
    """,
    "location": """
        const access = await navigator.permissions.query({name: 'geolocation'});
        // Only exercise a request after the browser reports explicit denial.
        if (access.state !== 'denied') return signal('unexpected-state');
        navigator.geolocation.getCurrentPosition(
            () => signal('unexpected-state'),
            error => signal(error.code === 1 ? 'location-denied' : 'unexpected-state'),
            {timeout: 1500}
        );
    """,
}
EVENTS = {
    "seeded", "stored", "cleared", "unexpected-state", "popup-attempted", "popup-settled",
    "location-denied",
}


def fixture_html(probe, cookie_count):
    names = json.dumps([f"astra_cookie_{index}" for index in range(cookie_count)])
    return f"""<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">
<title>{TITLE}</title><h1>Local origin controls</h1>
<script>
const signal = event => fetch('/observed/' + event, {{method: 'POST', credentials: 'omit'}});
const expected = {names};
const names = () => document.cookie.split(';').filter(Boolean).map(row => row.trim().split('=')[0]).sort();
const cookiesMatch = () => names().join(',') === expected.join(',');
const storageMatches = () => localStorage.length === 1 && localStorage.getItem('astra_origin') === location.origin;
(async () => {{ {PROBES[probe]} }})().catch(() => signal('unexpected-state'));
</script>""".encode("utf-8")


class OriginHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get("Host") != self.server.authority:
            return self.send_error(400)
        path, _, query = self.path.partition("?")
        if self.path == "/origin/target":
            self.server.record("popup-target")
            body = b'<!doctype html><link rel="icon" href="data:,"><title>Local popup target</title>'
        elif path.startswith("/origin/") and query.startswith(QUERY) and query.removeprefix(QUERY).isdigit():
            probe = path.removeprefix("/origin/")
            if probe not in PROBES:
                return self.send_error(404)
            body = fixture_html(probe, self.server.cookie_count)
        else:
            return self.send_error(404)
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        event = self.path.removeprefix("/observed/")
        if (self.headers.get("Host") != self.server.authority
                or self.headers.get("Origin") != self.server.origin
                or not self.path.startswith("/observed/") or event not in EVENTS):
            return self.send_error(400)
        self.server.record(event)
        self.send_response(204)
        self.end_headers()

    def log_message(self, _format, *_args):
        pass


class OriginServer(ThreadingHTTPServer):
    def __init__(self, host, cookie_count):
        self.host = host
        self.cookie_count = cookie_count
        self.counts = Counter()
        self.lock = threading.Lock()
        super().__init__(("127.0.0.1", 0), OriginHandler)
        self.authority = f"{host}:{self.server_port}"
        self.origin = f"http://{self.authority}"

    def count(self, event):
        with self.lock:
            return self.counts[event]

    def record(self, event):
        with self.lock:
            self.counts[event] += 1


@contextmanager
def local_origin(host, cookie_count):
    with OriginServer(host, cookie_count) as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class OriginRun(FeatureRun):
    navigation = 0

    def dialog(self, title):
        dialog = super().dialog(title)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                f"{title!r} is not a native modal owned by the fixture window")
        return dialog

    def probe(self, server, probe, expected):
        # A fresh query guarantees a new document even for repeated readbacks.
        self.navigation += 1
        url = f"{server.origin}/origin/{probe}?{QUERY}{self.navigation}{FRAGMENT}"
        before = server.count(expected)
        invalid = server.count("unexpected-state")
        self.browser.navigate(self.frame, url)

        def observed():
            require(server.count("unexpected-state") == invalid,
                    f"The {probe} fixture observed an unexpected browser state")
            return server.count(expected) > before and self.browser.state(self.frame) == (f"{TITLE} — Astra", url)

        self.wait(f"{server.host} to report {expected}", observed)

    def detail(self, dialog):
        edit = self.wait("native dialog text", lambda: self.child(dialog, "Edit"))
        text = ctypes.create_unicode_buffer(4096)
        self.browser.send(edit, WM_GETTEXT, len(text), text)
        return text.value

    def select_row(self, dialog, text):
        control, rows = self.list_rows(dialog)
        matches = [index for index, row in enumerate(rows) if row == text]
        require(len(matches) == 1, f"Expected one row matching {text!r}, got {rows!r}")
        require(self.scalar(control, LB_SETCURSEL, matches[0]) == matches[0],
                f"Could not select {text!r}")
        self.browser.post(dialog, WM_COMMAND, IDOK)

    def open_site_action(self, server, action, section=None):
        with client_for(self, self.frame) as client:
            cue = client.find(client.children(), SITE_INFORMATION, ROLE_PUSH_BUTTON)
            lines = client.string(12, "accDescription", cue).splitlines()
            require(lines == ["HTTP is unencrypted. Avoid entering passwords or payment details.", server.origin], "Incorrect native HTTP origin cue")
            client.invoke(cue)
        panel = site_panel(self)
        if section:
            label, title = section
            panel = open_site_subpanel(self, panel, label, title)
        click_site_action(self, panel, action)

    def open_site_credentials(self, server):
        self.open_site_action(server, "Passwords and credentials", ("More", MORE_SITE_INFORMATION))

    def site_address(self, server):
        self.open_site_action(server, "Site address", ("More", MORE_SITE_INFORMATION))
        dialog = self.dialog("Site address")
        expected = [
            f"Origin · {server.origin}", f"ASCII host · {server.host}", "Scheme · HTTP",
            f"Port · {server.server_port} (non-default)",
        ]
        require(self.detail(dialog).splitlines() == expected,
                "Site address did not show the full origin, host, scheme and port by themselves")
        self.close_dialog(dialog)
        return expected

    def site_storage(self, server):
        self.open_site_action(server, "Site storage", (COOKIES_AND_SITE_DATA, COOKIES_AND_SITE_DATA))
        return self.dialog(f"Site data and storage · {server.origin}")

    def session_cookies(self, server):
        storage = self.site_storage(server)
        _, rows = self.list_rows(storage)
        require(any(row.startswith("Usage details · ") and row.endswith(" quota") for row in rows),
                "Site storage did not report origin usage and quota")
        self.select_row(storage, "Count session cookies for this page · host only")
        dialog = self.dialog("Session cookies")
        noun = "cookie" if server.cookie_count == 1 else "cookies"
        content = self.detail(dialog)
        require(content.splitlines()[0] == server.host
                and f"{server.cookie_count} host-only session {noun} for this page." in content,
                "Native session cookie count did not match the fixture host")
        self.close_dialog(dialog)

    def clear_local_storage(self, server, confirm):
        self.select_row(self.site_storage(server), "Clear Local storage…")
        prompt = self.dialog("Clear site data")
        content = self.detail(prompt)
        require(content.splitlines()[:3] == [
            f"Clear the following first-party storage for {server.origin}?", "", "Local storage",
        ], "Clear prompt did not identify the exact scope")
        require(self.scalar(prompt, DM_GETDEFID) == ((DC_HASDEFID << 16) | IDCANCEL),
                "The clear confirmation does not default to No")
        self.browser.post(prompt, WM_COMMAND, IDOK if confirm else IDCANCEL)
        self.wait("the clear confirmation to close", lambda: prompt not in self.windows())
        if confirm:
            result = self.dialog("Clear site data")
            content = self.detail(result)
            require(content.splitlines()[0] == server.origin
                    and "WebView2 completed the clear request." in content,
                    "WebView2 did not confirm the scoped clear")
            self.close_dialog(result)

    def tab_count(self):
        with client_for(self, self.frame) as client:
            return sum(client.integer(13, "accRole", child) == ROLE_PAGE_TAB for child in client.children())

    def popup(self, server):
        require(self.browser.frames() == [self.frame] and self.tab_count() == 1,
                "Expected one native tab and frame before the popup attempt")
        self.probe(server, "popup", "popup-settled")
        require(server.count("popup-attempted") == 1 and server.count("popup-target") == 0,
                "The unsolicited popup was not attempted exactly once or reached its target")
        require(self.browser.frames() == [self.frame] and self.tab_count() == 1,
                "The unsolicited popup created a frame or tab")

    def permissions(self, server, state):
        self.open_site_action(server, "Site permissions")
        dialog = self.dialog(f"Site permissions · {server.origin}")
        _, rows = self.list_rows(dialog)
        require(f"Location · {state}" in rows, f"Expected Location · {state} for {server.host}")
        return dialog

    def deny_location(self, server):
        self.select_row(self.permissions(server, "Ask"), "Location · Ask")
        self.select_row(self.dialog("Location permission"), f"Block · {server.origin}")
        dialog = self.dialog("Site permissions")
        content = self.detail(dialog)
        require(content.splitlines()[0] == server.origin and "Location · Block" in content
                and "could not confirm" not in content, "The location block could not be confirmed")
        self.close_dialog(dialog)
        self.probe(server, "location", "location-denied")
        self.close_dialog(self.permissions(server, "Block"))

    def open_password_tools(self):
        def menu(exclude=None):
            return next((hwnd for hwnd in self.windows()
                         if hwnd != exclude and self.class_name(hwnd) == "#32768"), None)

        click_main_menu(self.browser, self.frame)
        main = self.wait("Astra's main menu", menu)
        self.browser.post(main, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait("Astra's Tools submenu", lambda: menu(main))
        self.browser.post(tools, WM_CHAR, ord("w"), 1)  # Pass&words and autofill
        return self.dialog(PASSWORD_TOOLS)

    def read_password_tools(self, expected_status):
        before = self.browser.state(self.frame), self.tab_count()
        self.select_row(self.open_password_tools(), "View built-in password and autofill status")
        dialog = self.dialog(PASSWORD_STATUS)
        content = self.detail(dialog)
        require(content.startswith(expected_status)
                and EXISTING_PASSWORDS in content
                and "Select Remove saved WebView2 passwords in Passwords and autofill" in content
                and "no built-in password vault" in content
                and "depending on WebView2 compatibility" in content,
                "Profile password status overstated credential storage or autofill support")
        self.close_dialog(dialog)
        require(self.browser.frames() == [self.frame]
                and (self.browser.state(self.frame), self.tab_count()) == before,
                "Reading the profile password preferences changed the browsing context")

    def decline_credential_manager(self):
        dialog = self.dialog(CREDENTIAL_STORAGE)
        lines = self.detail(dialog).splitlines()
        require(bool(lines) and lines[0] == PASSWORD_OFF,
                "The credential manager handoff did not confirm the WebView2 preferences are off")
        require("Windows account across apps and profiles" in " ".join(lines)
                and EXISTING_PASSWORDS in lines
                and lines[-1] == "Open Windows Credential Manager?",
                "The handoff prompt did not identify the Windows account scope")
        require(self.scalar(dialog, DM_GETDEFID) == ((DC_HASDEFID << 16) | IDCANCEL),
                "The handoff confirmation does not default to No")
        # Exercise only the cancellation path. Never launch or inspect the OS vault.
        self.browser.post(dialog, WM_COMMAND, IDCANCEL)
        self.wait("the password storage confirmation to close", lambda: dialog not in self.windows())

    def cancel_credential_manager(self, server):
        before = self.browser.state(self.frame)
        self.open_site_credentials(server)
        self.decline_credential_manager()
        require(self.browser.frames() == [self.frame] and self.browser.state(self.frame) == before,
                "Canceling the handoff changed the active browsing context")
        return {
            "webview2_password_saving": "off",
            "webview2_general_autofill": "off",
            "windows_credential_manager": "Account-wide handoff defaulted to No and was canceled.",
        }

    def run(self, first, second, checks):
        self.browser = Browser(self.native, self.args.exe, self.profile, self.args.out, restore=False)
        try:
            self.frame = self.wait("Astra main frame", self.first_frame)
            self.wait("native start page", lambda: self.browser.state(self.frame) == ("New tab — Astra", ""))
            self.read_password_tools(PASSWORD_OFF)
            self.select_row(self.open_password_tools(), "Open Extensions to review a password manager…")
            review = self.dialog("Extensions · Off")
            require("Review folder permissions…" in self.list_rows(review)[1],
                    "The profile handoff did not offer existing extension review")
            self.select_row(review, "Extension settings…")
            settings = wait_for_settings_tab(self.browser, self.wait, self.frame)
            self.wait("Extensions page selected",
                      lambda: settings_category_is_current(self.browser, settings, "Extensions"))
            user = ctypes.WinDLL("user32", use_last_error=True)
            extensions = self.wait("the native Extensions checkbox",
                                   lambda: get_settings_control(self.browser, settings, 142))
            keyboard = bind(user, "GetGUIThreadInfo", wintypes.BOOL, wintypes.DWORD, ctypes.POINTER(GuiThreadInfo))
            thread = bind(user, "GetWindowThreadProcessId", wintypes.DWORD, wintypes.HWND, ctypes.c_void_p)
            info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
            self.wait("focus on the extensions checkbox",
                      lambda: keyboard(thread(settings, None), ctypes.byref(info)) and info.focus == extensions)
            require(self.scalar(extensions, 0x00F0) == 0, "Opening extension settings enabled extensions")
            close_settings_tab(self.browser, self.wait, self.frame, settings)
            checks["extension_settings"] = "Focused the unchecked option on the Extensions page, then canceled."
            self.probe(first, "seed", "seeded")
            first_address = self.site_address(first)
            self.probe(second, "seed", "seeded")
            second_address = self.site_address(second)
            checks["ASTRA-0608"] = {"site_addresses": [first_address, second_address]}

            self.popup(second)
            checks["ASTRA-0615"] = "A script with no user activation opened no native tab or window and made no target request."

            self.session_cookies(second)
            self.probe(first, "read", "stored")
            self.session_cookies(first)
            self.clear_local_storage(first, confirm=False)
            self.probe(first, "read", "stored")
            self.clear_local_storage(first, confirm=True)
            self.probe(first, "read", "cleared")
            self.probe(second, "read", "stored")
            checks["ASTRA-0625"] = {
                "host_only_session_cookie_counts": [first.cookie_count, second.cookie_count],
                "usage": "Both native storage lists displayed usage and quota.",
                "clear": "Cancel preserved storage. Confirm cleared local storage for the selected origin and preserved both hosts' cookies and the other origin's local storage.",
            }

            self.probe(first, "read", "cleared")
            self.deny_location(first)
            self.probe(second, "read", "stored")
            self.close_dialog(self.permissions(second, "Ask"))
            checks["ASTRA-0609"] = "Astra saved Block for one origin, its synthetic location request was denied, and the second origin retained Ask. Vendor prompt presentation was not exercised."
            checks["ASTRA-0622"] = self.cancel_credential_manager(second)
            before = self.browser.state(self.frame)
            self.read_password_tools(PASSWORD_OFF)
            self.select_row(self.open_password_tools(), "Open Windows Credential Manager…")
            self.decline_credential_manager()
            self.close_dialog(self.dialog(PASSWORD_TOOLS))
            require(self.browser.frames() == [self.frame] and self.browser.state(self.frame) == before,
                    "The profile password tools changed the browsing context")
            checks["ASTRA-0622"]["profile_password_tools"] = (
                "Native start and a live tab each reported both preferences off without changing tabs. "
                "Extension review opened and the Windows handoff was canceled."
            )
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    check_desktop()
    args.timeout = 4
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {}}
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-origin-live-", ignore_cleanup_errors=True) as root,
            local_origin("127.0.0.1", 1) as first,
            local_origin("localhost", 2) as second,
        ):
            OriginRun(args, first, Path(root)).run(first, second, report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
