"""Verify native Astra address operations on a clipboard-isolated Windows station.

    python tests/isolated_checks.py --exe target/release/astra.exe --out out/search address_ops_live
    python tests/address_ops_live.py --exe target/release/astra.exe --out out/address-ops-live
"""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
from unittest.mock import patch

from features import FeatureRun
from isolated_checks import check_desktop
from performance_settings import CB_ERR, CB_GETCURSEL, CB_GETLBTEXT, CB_SELECTSTRING, SETTINGS_TITLE
from performance_settings import TAB_CONTROL, TCM_GETCURSEL
from smoke import Browser, FixtureHandler, SmokeFailure, VK_CONTROL, VK_SHIFT, WM_SETTEXT
from smoke import bind, loopback_fixture, win_error
from wheel_live import IsolatedWheel
from wizard import BM_CLICK, IDOK, WM_CHAR, WM_CONTEXTMENU, assert_equal


ADDRESS_CONTROL = 100
SEARCH_CONTROL = 122
STARTUP_PANE = 1
TCM_SETCURFOCUS = 0x1330
EM_SETSEL = 0x00B1
WM_CUT = 0x0300
WM_COPY = 0x0301
WM_PASTE = 0x0302
STATION_ENV = "ASTRA_ADDRESS_TEST_STATION"
PROFILE_ENV = "ASTRA_ADDRESS_TEST_PROFILE"


class UserObjectFlags(ctypes.Structure):
    _fields_ = [("inherit", w.BOOL), ("reserved", w.BOOL), ("flags", w.DWORD)]


def current_station(user):
    return bind(user, "GetProcessWindowStation", w.HANDLE)()


@contextmanager
def private_station():
    user = ctypes.WinDLL("user32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create_station = bind(user, "CreateWindowStationW", w.HANDLE, w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID)
    create_desktop = bind(user, "CreateDesktopW", w.HANDLE, w.LPCWSTR, w.LPCWSTR, w.LPVOID, w.DWORD, w.DWORD, w.LPVOID)
    set_station = bind(user, "SetProcessWindowStation", w.BOOL, w.HANDLE)
    set_desktop = bind(user, "SetThreadDesktop", w.BOOL, w.HANDLE)
    thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
    close_station = bind(user, "CloseWindowStation", w.BOOL, w.HANDLE)
    close_desktop = bind(user, "CloseDesktop", w.BOOL, w.HANDLE)
    thread = bind(kernel, "GetCurrentThreadId", w.DWORD)()
    previous_station, previous_desktop = current_station(user), thread_desktop(thread)
    if not previous_station or not previous_desktop:
        raise win_error("GetProcessWindowStation/GetThreadDesktop")

    # Non-administrators cannot choose a window station name. Windows can
    # supply one. CWF_CREATE_ONLY guarantees an existing object is never used.
    desktop_name = "AstraTest" + secrets.token_hex(16)
    station = create_station(None, 1, 0x037F, None)  # WINSTA_ALL_ACCESS
    if not station:
        raise win_error("CreateWindowStationW")
    desktop = None
    try:
        info = bind(user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
                    w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD))
        name = ctypes.create_unicode_buffer(128)
        flags = UserObjectFlags()
        if (not info(station, 2, name, ctypes.sizeof(name), None)
                or not info(station, 1, ctypes.byref(flags), ctypes.sizeof(flags), None)):
            raise win_error("GetUserObjectInformationW(private station)")
        station_name = name.value
        if (flags.flags & 1 or station_name.lower() == "winsta0"
                or not re.fullmatch(r"[a-zA-Z0-9$_.-]{1,127}", station_name)):
            raise SmokeFailure("Expected a newly created noninteractive station")
        if not set_station(station):
            raise win_error("SetProcessWindowStation(private)")
        try:
            desktop = create_desktop(desktop_name, None, None, 0, 0x00FF, None)
            if not desktop:
                raise win_error("CreateDesktopW(private)")
        finally:
            if not set_station(previous_station):
                raise win_error("SetProcessWindowStation(restore)")
            if thread_desktop(thread) != previous_desktop and not set_desktop(previous_desktop):
                raise win_error("SetThreadDesktop(restore)")
        yield station_name, desktop_name
    finally:
        if desktop:
            close_desktop(desktop)
        close_station(station)


def require_private_station(isolated):
    expected = os.environ.get(STATION_ENV, "")
    if expected.lower() == "winsta0" or not re.fullmatch(r"[a-zA-Z0-9$_.-]{1,127}", expected):
        raise SmokeFailure("Launch the worker through the address operations runner")
    isolated.require_desktop(isolated.current_thread())
    station = current_station(isolated.user)
    name = ctypes.create_unicode_buffer(128)
    flags = UserObjectFlags()
    if not station or not isolated.object_info(station, 2, name, ctypes.sizeof(name), None):
        raise win_error("GetUserObjectInformationW(window station name)")
    if not isolated.object_info(station, 1, ctypes.byref(flags), ctypes.sizeof(flags), None):
        raise win_error("GetUserObjectInformationW(window station flags)")
    if name.value != expected or flags.flags & 1:  # WSF_VISIBLE
        raise SmokeFailure("Clipboard operations require the new, noninteractive window station")


class AddressFixture(FixtureHandler):
    def do_CONNECT(self):
        with self.server.lock:
            self.server.connects[self.path] += 1
        self.send_error(403)


class AddressRun(FeatureRun):
    def __init__(self, args, fixture, profile, isolated):
        super().__init__(args, fixture, profile)
        self.isolated = isolated
        self.native = isolated.native()
        self.get_control = bind(isolated.user, "GetDlgItem", w.HWND, w.HWND, ctypes.c_int)
        self.visible = self.native.visible

    def control(self, window, identifier):
        self.browser.require_owned(window)
        child = self.get_control(window, identifier)
        self.browser.require_owned(child)
        return child

    def menu(self, key, submenu=None):
        def popup(exclude=None):
            return next((window for window in self.windows()
                         if window != exclude and self.class_name(window) == "#32768"), None)

        self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, -1)
        main = self.wait("Astra browser menu", popup)
        menu = main
        if submenu:
            self.browser.post(main, WM_CHAR, ord(submenu), 1)
            menu = self.wait("Astra Page submenu", lambda: popup(main))
        self.browser.post(menu, WM_CHAR, ord(key), 1)
        self.wait("Astra menu to close", lambda: not popup())

    def edit_text(self, value):
        if not self.browser.send(self.edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(value)):
            raise SmokeFailure("The native address edit rejected the fixture input")

    def address_text(self):
        state = self.browser.state(self.frame)
        return state[1] if state else None

    def authorize_clipboard(self):
        # Desktop isolation alone would share the interactive station's clipboard.
        require_private_station(self.isolated)
        for hwnd in (self.frame, self.edit):
            self.browser.require_owned(hwnd)
            self.isolated.window_thread(self.browser, hwnd)

    def clipboard_message(self, message):
        self.authorize_clipboard()
        self.scalar(self.edit, message)

    def copy_text(self, text, message=WM_COPY):
        self.edit_text(text)
        self.scalar(self.edit, EM_SETSEL, 0, -1)
        self.clipboard_message(message)

    def check_clipboard(self):
        copied = "Astra clipboard fixture \u03a9 \u6c34 \U0001f680"
        self.copy_text(copied)
        self.edit_text("")
        self.clipboard_message(WM_PASTE)
        assert_equal(self.address_text(), copied, "Native Unicode copy/paste")

        cut = "Astra cut fixture \u00e9 \u2603"
        self.copy_text(cut, WM_CUT)
        assert_equal(self.address_text(), "", "Edit text after native cut")
        self.clipboard_message(WM_PASTE)
        assert_equal(self.address_text(), cut, "Native Unicode cut/paste")
        self.report["L232"] = {"copy_paste": copied, "cut_paste": cut}

    def check_paste_and_clean_copy(self):
        target = self.fixture.url("two")
        dirty = target + "?utm_source=fixture&keep=a%2Fb&fbclid=fixture&keep=2&flag#target"
        clean = target + "?keep=a%2Fb&keep=2&flag#target"
        self.copy_text(dirty)
        self.edit_text(self.fixture.url("one"))
        before = self.fixture.beacons("two")
        self.authorize_clipboard()
        self.press(ord("L"), VK_CONTROL, VK_SHIFT)
        self.wait("Paste and go to render the tracked loopback address", lambda: (
            self.browser.state(self.frame) == ("Astra Fixture Two \u2014 Astra", dirty)
            and self.fixture.beacons("two") > before
        ))
        self.report["L217"] = {"address": dirty, "new_ready_beacons": self.fixture.beacons("two") - before}

        self.authorize_clipboard()
        self.menu("c", submenu="p")  # &Page > Copy &clean link
        assert_equal(self.address_text(), dirty, "Current address after Copy clean link")
        self.edit_text("")
        self.clipboard_message(WM_PASTE)
        assert_equal(self.address_text(), clean, "Native Copy clean link clipboard contents")
        self.report["L218/L587"] = {"current_address": dirty, "clipboard_address": clean}

    def check_provider(self):
        self.menu("s")  # &Settings
        dialog = self.dialog(SETTINGS_TITLE)
        self.isolated.window_thread(self.browser, dialog)
        tabs = self.control(dialog, TAB_CONTROL)
        self.scalar(tabs, TCM_SETCURFOCUS, STARTUP_PANE)
        assert_equal(self.scalar(tabs, TCM_GETCURSEL), STARTUP_PANE, "Startup and search pane")
        choice = self.control(dialog, SEARCH_CONTROL)
        if not self.visible(choice):
            raise SmokeFailure("The native Search engine control was hidden")
        before = self.combo_label(choice)
        assert_equal(before, "Google", "Default search engine")
        provider = ctypes.create_unicode_buffer("Bing")
        if self.browser.send(choice, CB_SELECTSTRING, CB_ERR, provider) == CB_ERR:
            raise SmokeFailure("The native Search engine dropdown did not offer Bing")
        assert_equal(self.combo_label(choice), "Bing", "Selected search engine")
        self.browser.post(self.control(dialog, IDOK), BM_CLICK)
        self.wait("Astra to save Settings", lambda: not self.browser.owns(dialog))

        query = "astra address fixture"
        expected = "https://www.bing.com/search?q=astra+address+fixture"
        self.browser.navigate(self.frame, query)
        self.wait("the native address edit to show the Bing query URL", lambda: self.address_text() == expected)
        self.wait("the rejecting loopback proxy to receive Bing CONNECT", self.bing_connects)
        self.report["L212"] = {"initial_provider": before, "selected_provider": "Bing",
                               "address": expected, "loopback_proxy_connects": self.bing_connects()}

    def combo_label(self, choice):
        index = self.scalar(choice, CB_GETCURSEL)
        label = ctypes.create_unicode_buffer(256)
        if index < 0 or self.browser.send(choice, CB_GETLBTEXT, index, label) == CB_ERR:
            raise SmokeFailure("Could not read the current native Search engine label")
        return label.value

    def bing_connects(self):
        with self.fixture.lock:
            return self.fixture.connects["www.bing.com:443"]

    def run(self):
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking "
            f"--proxy-server=http://127.0.0.1:{self.fixture.server_port}"
        )
        with patch.dict(os.environ, env, clear=True):
            self.browser = Browser(self.native, self.args.exe, self.profile, self.args.out, restore=False)
        try:
            self.frame = self.wait("an owned Astra frame and edit", self.first_frame)
            self.edit = self.control(self.frame, ADDRESS_CONTROL)
            assert_equal(self.class_name(self.edit), "Edit", "Native address control class")
            if not self.args.search_only:
                self.authorize_clipboard()
            self.browser.navigate(self.frame, self.fixture.url("one"))
            self.wait("the initial loopback page", lambda: self.fixture.beacons("one"))
            self.press(ord("L"), VK_CONTROL)
            thread = self.isolated.window_thread(self.browser, self.frame)
            self.wait("address edit focus", lambda: self.isolated.active_edit(thread, self.frame, self.edit))
            if not self.args.search_only:
                self.check_clipboard()
                self.check_paste_and_clean_copy()
            self.check_provider()
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def worker(args, report, search_profile=None):
    check_desktop()
    isolated = IsolatedWheel()
    if args.search_only:
        isolated.require_desktop(isolated.current_thread())
        profile = Path(search_profile).resolve()
    else:
        require_private_station(isolated)
        profile = Path(os.environ[PROFILE_ENV]).resolve()
    if not profile.is_dir() or any(profile.iterdir()):
        raise SmokeFailure("The address operations worker requires an empty disposable profile")
    with loopback_fixture() as fixture:
        fixture.connects = Counter()
        fixture.RequestHandlerClass = AddressFixture
        test = AddressRun(args, fixture, profile, isolated)
        report["checks"] = test.report
        test.run()


def launch(args):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Job, Windows

    with private_station() as (station, desktop), tempfile.TemporaryDirectory(
        prefix="astra-address-ops-", ignore_cleanup_errors=True
    ) as profile:
        command = [sys.executable, "-B", str(Path(__file__).resolve()), "--worker",
                   "--exe", str(args.exe), "--out", str(args.out)]
        env = {**os.environ, STATION_ENV: station, PROFILE_ENV: profile,
               "ASTRA_DIAGNOSTIC_DESKTOP": desktop, "PYTHONUTF8": "1"}
        with Job(Windows(), command, env, desktop=f"{station}\\{desktop}") as job:
            wait = job.api.wait_handle(job.process.process, 35000)
            if wait == 258:
                raise SmokeFailure("The clipboard-isolated address operations worker exceeded 35 seconds")
            if wait != 0:
                raise win_error("WaitForSingleObject(address operations worker)")
            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            exit_code = bind(kernel, "GetExitCodeProcess", w.BOOL, w.HANDLE, ctypes.POINTER(w.DWORD))
            status = w.DWORD()
            if not exit_code(job.process.process, ctypes.byref(status)):
                raise win_error("GetExitCodeProcess(address operations worker)")
            return status.value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--search-only", action="store_true", help="Check search selection on an isolated desktop without clipboard access")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.timeout = 6
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    result_path = args.out / "results.json"
    if not args.worker:
        args.out.mkdir(parents=True, exist_ok=False)
    if not args.worker and not args.search_only:
        try:
            status = launch(args)
            if result_path.is_file():
                print(result_path.read_text(encoding="utf-8"), end="")
                return status
            raise SmokeFailure(f"The worker exited with code {status} without reporting results")
        except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
            print(f"FAIL  {error}", file=sys.stderr)
            return 1

    with args.exe.open("rb") as executable:
        report = {"exe": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    try:
        if args.search_only:
            with tempfile.TemporaryDirectory(prefix="astra-search-", ignore_cleanup_errors=True) as profile:
                worker(args, report, profile)
        else:
            worker(args, report)
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, KeyError) as error:
        report.update(status="failed", failure=str(error))
    result_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
