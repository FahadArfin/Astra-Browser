"""Verify native Astra address operations on an isolated Windows desktop.

    python tests/isolated_checks.py --exe target/release/astra.exe --out out/search address_ops_live
    python tests/address_ops_live.py --exe target/release/astra.exe --out out/address-ops-live
    python tests/address_ops_live.py --exe target/release/astra.exe --out out/paste-go --paste-go-only
    python tests/address_ops_live.py --exe target/release/astra.exe --out out/copy-clean --copy-clean-only
    python tests/address_ops_live.py --exe target/release/astra.exe --out out/spellcheck --spellcheck-only
    python tests/isolated_checks.py --exe target/release/astra.exe --out out/spellcheck spellcheck_live

On the admitted disposable Windows workflow, use --copy-clean-only with
--hosted-clipboard to verify both native copy commands independently.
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
from urllib.parse import urlsplit

from features import FeatureRun, VK_ESCAPE
from hosted_clipboard import HOSTED_CLIPBOARD, require_hosted_candidate
from isolated_checks import check_desktop
from isolated_desktop import run_on_desktop
from keyboard_nav import GuiThreadInfo
from performance_settings import CB_ERR, CB_GETCURSEL, CB_GETLBTEXT, CB_SELECTSTRING, SETTINGS_TITLE
from performance_settings import TAB_CONTROL, TCM_GETCURSEL
from smoke import Browser, FixtureHandler, SmokeFailure, VK_CONTROL, VK_RETURN, VK_SHIFT, WM_GETTEXT, WM_SETTEXT
from smoke import Native, bind, loopback_fixture, win_error
from wheel_live import IsolatedWheel, UOI_IO
from wizard import BM_CLICK, IDOK, WM_CHAR, WM_CONTEXTMENU, assert_equal, disposable_workspace


ADDRESS_CONTROL = 100
INFO_TEXT_CONTROL = 100
SEARCH_CONTROL = 122
STARTUP_PANE = 1
TCM_SETCURFOCUS = 0x1330
EM_GETSEL = 0x00B0
EM_SETSEL = 0x00B1
EM_CANUNDO = 0x00C6
EM_UNDO = 0x00C7
VK_DOWN = 0x28
OBJID_CLIENT = -4
MF_BYPOSITION = 0x0400
MF_HILITE = 0x0080
MF_UNAVAILABLE = 0x0003  # MF_DISABLED | MF_GRAYED
WM_CUT = 0x0300
WM_COPY = 0x0301
WM_PASTE = 0x0302
CWF_CREATE_ONLY = 1
WINSTA_ALL_ACCESS = 0x037F
WSF_VISIBLE = 1
WAIT_TIMEOUT = 258
STATION_ENV = "ASTRA_ADDRESS_TEST_STATION"
PROFILE_ENV = "ASTRA_ADDRESS_TEST_PROFILE"


class UserObjectFlags(ctypes.Structure):
    _fields_ = [("inherit", w.BOOL), ("reserved", w.BOOL), ("flags", w.DWORD)]


class MenuBarInfo(ctypes.Structure):
    _fields_ = [("size", w.DWORD), ("rect", w.RECT), ("menu", w.HMENU),
                ("submenu_window", w.HWND), ("focus_flags", w.DWORD)]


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

    # Prefer the logon-derived name. Either attempt must create a fresh station;
    # Windows only permits a unique named fallback to accounts already authorized.
    desktop_name = "AstraTest" + secrets.token_hex(16)
    station = create_station(None, CWF_CREATE_ONLY, WINSTA_ALL_ACCESS, None)
    if not station:
        default_code = ctypes.get_last_error()
        default_error = win_error("CreateWindowStationW(logon-derived name)")
        if default_code not in (5, 183):
            raise default_error
        station = create_station("AstraClipboard" + secrets.token_hex(16),
                                 CWF_CREATE_ONLY, WINSTA_ALL_ACCESS, None)
        if not station:
            named_error = win_error("CreateWindowStationW(unique name)")
            raise SmokeFailure(f"{default_error} {named_error}")
    desktop = None
    try:
        try:
            info = bind(user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
                        w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD))
            station_name = noninteractive_station_name(info, station)
            if not set_station(station):
                raise win_error("SetProcessWindowStation(private)")
            desktop = create_desktop(desktop_name, None, None, 0, 0x00FF, None)
            if not desktop:
                raise win_error("CreateDesktopW(private)")
        finally:
            if current_station(user) != previous_station and not set_station(previous_station):
                raise win_error("SetProcessWindowStation(restore)")
            if thread_desktop(thread) != previous_desktop and not set_desktop(previous_desktop):
                raise win_error("SetThreadDesktop(restore)")
        yield station_name, desktop_name
    finally:
        if desktop:
            close_desktop(desktop)
        close_station(station)


def station_details(info, station):
    name = ctypes.create_unicode_buffer(128)
    flags = UserObjectFlags()
    if not station or not info(station, 2, name, ctypes.sizeof(name), None):
        raise win_error("GetUserObjectInformationW(window station name)")
    if not info(station, 1, ctypes.byref(flags), ctypes.sizeof(flags), None):
        raise win_error("GetUserObjectInformationW(window station flags)")
    return name.value, bool(flags.flags & WSF_VISIBLE)


class HostedInput:
    active_edit = IsolatedWheel.active_edit

    def __init__(self):
        self.user = user = ctypes.WinDLL("user32", use_last_error=True)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        current_thread = bind(kernel, "GetCurrentThreadId", w.DWORD)
        self.desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
        self.info = bind(user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
                         w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD))
        self.gui = bind(user, "GetGUIThreadInfo", w.BOOL, w.DWORD, ctypes.POINTER(GuiThreadInfo))
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.activate = bind(user, "SetForegroundWindow", w.BOOL, w.HWND)
        self.clipboard_owner = bind(user, "GetClipboardOwner", w.HWND)
        station, visible = station_details(self.info, current_station(user))
        if station.casefold() != "winsta0" or not visible:
            raise SmokeFailure("Expected the disposable hosted VM's input window station")
        self.require_input_desktop(current_thread())

    def native(self):
        return Native()

    def require_input_desktop(self, thread):
        desktop = self.desktop(thread)
        receiving_input = w.BOOL()
        if not desktop or not self.info(desktop, UOI_IO, ctypes.byref(receiving_input),
                                        ctypes.sizeof(receiving_input), None):
            raise win_error("GetUserObjectInformationW(UOI_IO)")
        if not receiving_input.value:
            raise SmokeFailure("The fixture or Astra window is outside the hosted input desktop")

    def window_thread(self, browser, window):
        browser.require_owned(window)
        thread = browser.native.window_pid(window, None)
        if not thread:
            raise win_error("GetWindowThreadProcessId")
        self.require_input_desktop(thread)
        return thread


def noninteractive_station_name(info, station):
    name, visible = station_details(info, station)
    if visible or name.lower() == "winsta0" or not re.fullmatch(r"[a-zA-Z0-9$_.-]{1,127}", name):
        raise SmokeFailure("Expected a newly created noninteractive station")
    return name


def require_private_station(isolated):
    isolated.require_desktop(isolated.current_thread())
    actual = noninteractive_station_name(isolated.object_info, current_station(isolated.user))
    if actual != os.environ.get(STATION_ENV):
        raise SmokeFailure("Clipboard operations require the new, noninteractive window station")
    return actual


def require_clipboard_station(isolated, hosted):
    if not hosted:
        return require_private_station(isolated)
    isolated.require_desktop(isolated.current_thread())
    name, visible = station_details(isolated.object_info, current_station(isolated.user))
    if name.casefold() != "winsta0" or not visible or STATION_ENV in os.environ:
        raise SmokeFailure("The hosted clipboard worker is outside its dedicated VM station")
    return name


def launch_desktop_job(command, env, desktop):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Job, Windows

    return Job(Windows(), command, env, desktop=desktop)


def job_exit_code(job, milliseconds):
    handle = job.process.process
    result = job.api.wait_handle(handle, milliseconds)
    if result == WAIT_TIMEOUT:
        return None
    if result != 0:
        raise win_error("WaitForSingleObject")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    exit_code = bind(kernel, "GetExitCodeProcess", w.BOOL, w.HANDLE, ctypes.POINTER(w.DWORD))
    status = w.DWORD()
    if not exit_code(handle, ctypes.byref(status)):
        raise win_error("GetExitCodeProcess")
    return status.value


class StationProcess:
    """Expose the process operations Browser uses for its owned-window checks."""

    def __init__(self, command, env, desktop):
        self.command = command
        self.job = launch_desktop_job(command, env, desktop)
        self.pid = self.job.process.pid

    def poll(self):
        return job_exit_code(self.job, 0)

    def wait(self, timeout):
        status = job_exit_code(self.job, int(timeout * 1000))
        if status is None:
            raise subprocess.TimeoutExpired(self.command, timeout)
        return status

    def kill(self):
        if not self.job.api.terminate_process(self.job.process.process, 1) and self.poll() is None:
            raise win_error("TerminateProcess(Astra fixture)")


class StationBrowser(Browser):
    def __init__(self, native, exe, profile, env, isolated, *, hosted=False, launch_args=()):
        self.native = native
        self.isolated = isolated
        self.hosted_clipboard = hosted
        station = self.require_clipboard_station()
        command = [str(exe), "--data-dir", str(profile), "--no-first-run",
                   "--size", "1280x800", "--no-restore", *launch_args]
        # Set STARTUPINFO.lpDesktop explicitly for Astra too. This avoids
        # relying on inherited desktop handles when a station is named.
        self.process = StationProcess(command, env, f"{station}\\{isolated.desktop}")

    def require_clipboard_station(self):
        return require_clipboard_station(self.isolated, self.hosted_clipboard)

    def require_clipboard_owner(self):
        if not self.hosted_clipboard:
            return
        self.require_clipboard_station()
        owner = bind(self.isolated.user, "GetClipboardOwner", w.HWND)()
        if not owner:
            raise SmokeFailure("The hosted clipboard has no fixture owner")
        self.require_owned(owner)
        self.isolated.window_thread(self, owner)

    def cleanup(self):
        try:
            super().cleanup()
        finally:
            self.process.job.close()


class AddressFixture(FixtureHandler):
    def do_GET(self):
        with self.server.lock:
            self.server.gets[self.path] += 1
        super().do_GET()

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

    def menu(self, key, submenu=None, *, owner=None, item=None):
        owner = self.frame if owner is None else owner
        self.browser.post(owner, WM_CONTEXTMENU, owner, -1)
        main = self.wait("owned Astra context menu", self.popup_window)
        menu = main
        if submenu:
            self.isolated.window_thread(self.browser, main)
            root, labels = self.address_menu_items(main, max_items=64)
            assert_equal(labels.count(submenu), 1, f"Native submenu occurrences of {submenu!r}")
            get_submenu = bind(self.isolated.user, "GetSubMenu", w.HMENU, w.HMENU, ctypes.c_int)
            expected_submenu = get_submenu(root, labels.index(submenu))
            if not expected_submenu:
                raise SmokeFailure(f"The native {submenu!r} submenu was unavailable")
            mnemonic = submenu[submenu.index("&") + 1].lower()
            self.browser.post(main, WM_CHAR, ord(mnemonic), 1)
            menu = self.wait(f"Astra {submenu!r} submenu", lambda: self.popup_window(exclude=main))
        if item is not None:
            self.isolated.window_thread(self.browser, menu)
            # A frame submenu may include navigation, shortcuts and site actions.
            # Keep the smaller bound for the native text edit context menu.
            handle, labels = self.address_menu_items(menu, max_items=64)
            if submenu:
                assert_equal(handle, expected_submenu, f"Native popup handle for {submenu!r}")
            # The frame menu appends the configured shortcut after a tab.
            captions = [label.partition("\t")[0] for label in labels]
            if submenu == "&Page":
                for action in ("Go bac&k", "Go for&ward", "&Home"):
                    assert_equal(captions.count(action), 1, f"Native navigation command {action!r}")
            assert_equal(captions.count(item), 1, f"Native menu occurrences of {item!r} in {labels!r}")
            item_state = bind(self.isolated.user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)
            state = item_state(handle, captions.index(item), MF_BYPOSITION)
            if state == 0xFFFFFFFF or state & MF_UNAVAILABLE:
                raise SmokeFailure(f"The native {item!r} command was unavailable")
        self.browser.post(menu, WM_CHAR, ord(key), 1)
        self.wait("Astra menu to close", lambda: not self.popup_window())

    def edit_text(self, value):
        if not self.browser.send(self.edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(value)):
            raise SmokeFailure("The native address edit rejected the fixture input")

    def select_address(self, start, stop):
        # Focusing the address edit queues a select-all. Post the fixture's
        # selection on the same queue so a synchronous send cannot overtake it.
        self.browser.post(self.edit, EM_SETSEL, start, stop)
        selection = (stop << 16) | start
        self.wait("the fixture address selection in UTF-16 units",
                  lambda: self.scalar(self.edit, EM_GETSEL) == selection)
        return selection

    def address_text(self):
        state = self.browser.state(self.frame)
        return state[1] if state else None

    def popup_window(self, *, exclude=None):
        popup = None
        name = ctypes.create_unicode_buffer(64)

        @self.native.enumerator
        def visit(hwnd, _):
            nonlocal popup
            # A popup can close while windows are being enumerated. Read its
            # class here and treat a vanished window as no longer visible.
            if popup is None and hwnd != exclude and self.browser.owns(hwnd):
                if (self.native.class_name(hwnd, name, len(name)) and name.value == "#32768"
                        and self.native.visible(hwnd)):
                    popup = hwnd
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return popup

    @contextmanager
    def address_popup(self, text, token):
        assert_equal(self.popup_window(), None, "Popup before opening address context menu")
        thread = self.isolated.window_thread(self.browser, self.frame)
        self.wait("native address edit focus", lambda: self.isolated.active_edit(thread, self.frame, self.edit))
        self.edit_text(text)
        offset = text.index(token)
        start = len(text[:offset].encode("utf-16-le")) // 2
        stop = len(text[:offset + len(token)].encode("utf-16-le")) // 2
        self.select_address(start, stop)
        self.browser.post(self.edit, WM_CONTEXTMENU, self.edit, -1)
        popup = self.wait("owned native address context menu", self.popup_window)
        self.isolated.window_thread(self.browser, popup)
        try:
            yield popup
        finally:
            if self.popup_window() == popup:
                self.browser.stroke(popup, VK_ESCAPE, True)
                self.wait("address context menu dismissal", lambda: not self.popup_window())

    def address_menu_items(self, popup, *, max_items=20):
        user = self.isolated.user
        bar_info = bind(user, "GetMenuBarInfo", w.BOOL, w.HWND, w.LONG, w.LONG, ctypes.POINTER(MenuBarInfo))
        item_count = bind(user, "GetMenuItemCount", ctypes.c_int, w.HMENU)
        item_text = bind(user, "GetMenuStringW", ctypes.c_int, w.HMENU, w.UINT, w.LPWSTR, ctypes.c_int, w.UINT)
        self.browser.require_owned(popup)
        info = MenuBarInfo(size=ctypes.sizeof(MenuBarInfo))
        if not bar_info(popup, OBJID_CLIENT, 0, ctypes.byref(info)) or not info.menu:
            raise win_error("GetMenuBarInfo for the owned popup")
        count = item_count(info.menu)
        if not 1 <= count <= max_items:
            raise SmokeFailure(f"Unexpected native menu item count {count}")
        labels = []
        for index in range(count):
            label = ctypes.create_unicode_buffer(300)
            item_text(info.menu, index, label, len(label), MF_BYPOSITION)
            labels.append(label.value)
        if not any(labels):
            raise SmokeFailure("Could not read the native address menu labels")
        return info.menu, labels

    def check_spellcheck(self):
        item_state = bind(self.isolated.user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)

        def assert_clipboard_commands_unavailable(menu, labels):
            for label in ("Cu&t", "&Copy", "Copy clean &link", "&Paste", "Paste and &go"):
                if label not in labels:
                    raise SmokeFailure(f"Expected the native {label!r} command")
                state = item_state(menu, labels.index(label), MF_BYPOSITION)
                if state == 0xFFFFFFFF or not state & MF_UNAVAILABLE:
                    raise SmokeFailure(f"The native {label!r} command was available")

        original = "\U0001f9ea check speling now"
        corrected = "\U0001f9ea check spelling now"
        url = "https://speling.invalid/"
        evidence = self.report["L235"] = {"fixture": original, "expected_correction": corrected}
        with self.address_popup(url, "speling") as popup:
            menu, url_items = self.address_menu_items(popup)
            assert_equal(
                url_items,
                ["&Undo", "Cu&t", "&Copy", "Copy clean &link", "&Paste",
                 "Paste and &go", "&Delete", "Select &all"],
                "Native address commands without spelling suggestions for a URL",
            )
            assert_clipboard_commands_unavailable(menu, url_items)
        assert_equal(self.address_text(), url, "Untouched URL after context menu dismissal")
        evidence["url_edit_commands"] = url_items

        with self.address_popup(original, "speling") as popup:
            menu, labels = self.address_menu_items(popup)
            assert_clipboard_commands_unavailable(menu, labels)
            evidence["suggestion_menu"] = labels
            suggestions = labels[:labels.index("")] if "" in labels else labels
            if "spelling" not in suggestions:
                raise SmokeFailure(
                    "Expected an English Windows dictionary suggestion for 'speling'. "
                    f"Check the keyboard language and installed dictionary. Menu labels: {labels!r}"
                )
            index = suggestions.index("spelling")
            # TrackPopupMenu opens without highlighting an item. Down selects
            # the first suggestion and then moves through the other suggestions.
            for _ in range(index + 1):
                self.browser.stroke(popup, VK_DOWN, True)

            def correction_focused():
                self.browser.require_owned(popup)
                state = item_state(menu, index, MF_BYPOSITION)
                return state != 0xFFFFFFFF and state & MF_HILITE

            self.wait("the spelling suggestion to be highlighted", correction_focused)
            self.browser.stroke(popup, VK_RETURN, True)
            self.wait("spelling suggestion menu to close", lambda: not self.popup_window())
        self.wait("only the misspelled address word to change", lambda: self.address_text() == corrected)
        caret = len(corrected[:corrected.index("spelling") + len("spelling")].encode("utf-16-le")) // 2
        assert_equal(self.scalar(self.edit, EM_GETSEL), (caret << 16) | caret,
                     "Native caret after the corrected word in UTF-16 units")
        evidence["activated_suggestion"] = suggestions[index]
        evidence["corrected_text"] = self.address_text()
        evidence["corrected_caret_utf16"] = caret
        assert_equal(bool(self.scalar(self.edit, EM_CANUNDO)), True, "Native edit can undo the correction")
        if not self.scalar(self.edit, EM_UNDO):
            raise SmokeFailure("Native edit could not undo the correction")
        assert_equal(self.address_text(), original, "Original search text after native undo")
        evidence["restored_text"] = self.address_text()
        evidence["clipboard_commands_disabled"] = True

    def authorize_clipboard(self, *, reading=False):
        if not self.args.clipboard_ops:
            raise SmokeFailure("Clipboard operations are disabled for this fixture")
        self.browser.require_clipboard_station()
        for hwnd in (self.frame, self.edit):
            self.browser.require_owned(hwnd)
            self.isolated.window_thread(self.browser, hwnd)
        if reading:
            self.browser.require_clipboard_owner()

    def clipboard_message(self, message):
        self.authorize_clipboard(reading=message == WM_PASTE)
        self.scalar(self.edit, message)

    def copy_text(self, text, message=WM_COPY):
        # Navigation moves focus into WebView2. Set a focused draft so the
        # previous page's asynchronous updates cannot replace the fixture text.
        self.focus_edit()
        before = self.clipboard_sequence()
        self.edit_text(text)
        self.select_address(0, len(text.encode("utf-16-le")) // 2)
        assert_equal(self.address_text(), text, "Fixture text selected for clipboard copy")
        self.clipboard_message(message)
        self.wait("a new value on the private clipboard",
                  lambda: self.clipboard_sequence() not in (0, before))

    def clipboard_sequence(self):
        self.authorize_clipboard()
        return bind(self.isolated.user, "GetClipboardSequenceNumber", w.DWORD)()

    def check_clipboard(self):
        prefix, suffix = "[start]", "[end]"
        start = len(prefix)
        checks = {}
        for message, name, text in (
            (WM_COPY, "copy_paste", "\u03a9 \u6c34 \U0001f680"),
            (WM_CUT, "cut_paste", "\u00e9 \u2603 \U0001f642"),
        ):
            before = self.clipboard_sequence()
            original = prefix + text + suffix
            self.edit_text(original)
            end = start + len(text.encode("utf-16-le")) // 2
            self.select_address(start, end)
            self.clipboard_message(message)
            self.wait(f"a new fixture clipboard value after {name}",
                      lambda: self.clipboard_sequence() not in (0, before))
            copied_sequence = self.clipboard_sequence()
            after_edit = original if message == WM_COPY else prefix + suffix
            after_stop = end if message == WM_COPY else start
            assert_equal(self.address_text(), after_edit, f"Native address text after {name}")
            assert_equal(self.scalar(self.edit, EM_GETSEL), (after_stop << 16) | start,
                         f"Native address selection after {name}")

            self.edit_text(prefix + suffix)
            self.select_address(start, start)
            self.clipboard_message(WM_PASTE)
            assert_equal(self.address_text(), original, f"Native Unicode {name} at the caret")
            assert_equal(self.scalar(self.edit, EM_GETSEL), (end << 16) | end,
                         f"Native address caret after {name} and paste")
            assert_equal(self.clipboard_sequence(), copied_sequence, f"Clipboard after {name} and paste")
            checks[name] = {"selection": text, "station_clipboard_changed": True}
        self.report["L232"] = checks
        checks["native_address_menu"] = self.check_clipboard_menu()

    def address_clipboard_menu_command(self, text, selection, label):
        self.authorize_clipboard(reading=label == "&Paste")
        with self.address_popup(text, selection) as popup:
            menu, labels = self.address_menu_items(popup)
            if "Copy clean &link" not in labels or label not in labels:
                raise SmokeFailure(f"Astra's native address menu did not contain {label!r}")
            item_state = bind(self.isolated.user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)
            state = item_state(menu, labels.index(label), MF_BYPOSITION)
            if state == 0xFFFFFFFF or state & MF_UNAVAILABLE:
                raise SmokeFailure(f"The native address menu command {label!r} was unavailable")
            accelerator = label[label.index("&") + 1].lower()
            if label == "&Paste":
                self.authorize_clipboard(reading=True)
            self.browser.post(popup, WM_CHAR, ord(accelerator), 1)
            self.wait("native address clipboard menu to close", lambda: not self.popup_window())

    def check_clipboard_menu(self):
        prefix, suffix = "\U0001f642 [start]", "[end]"
        placeholder = "[replace]"
        start = len(prefix.encode("utf-16-le")) // 2
        checks = {}
        for command, name, text in (
            ("&Copy", "copy_paste", "\u00df \U0001f9ea"),
            ("Cu&t", "cut_paste", "\u03bb \U0001f4a7"),
        ):
            before = self.clipboard_sequence()
            original = prefix + text + suffix
            end = start + len(text.encode("utf-16-le")) // 2
            self.address_clipboard_menu_command(original, text, command)
            copied = command == "&Copy"
            after_edit = original if copied else prefix + suffix
            selection = ((end if copied else start) << 16) | start
            self.wait(f"address after native menu {command!r}", lambda: self.address_text() == after_edit)
            assert_equal(self.scalar(self.edit, EM_GETSEL), selection, "Address selection after menu command")
            self.address_clipboard_menu_command(prefix + placeholder + suffix, placeholder, "&Paste")
            self.wait("native menu Paste to replace only the selected text", lambda: self.address_text() == original)
            assert_equal(self.scalar(self.edit, EM_GETSEL), (end << 16) | end,
                         "Native menu Paste leaves the caret after the Unicode text")
            after = self.clipboard_sequence()
            if not after or after == before:
                raise SmokeFailure(f"The private clipboard did not change after native menu {command!r}")
            checks[name] = {"selected_text": text, "paste_readback": self.address_text(),
                            "caret_utf16": end, "station_clipboard_changed": True}
        return checks

    def check_paste_and_search(self, query, expected, authority, activate):
        self.copy_text(query)
        self.edit_text(self.fixture.url("one"))
        self.press(ord("L"), VK_CONTROL)
        thread = self.isolated.window_thread(self.browser, self.frame)
        self.wait(
            "address edit focus for Paste and go",
            lambda: self.isolated.active_edit(thread, self.frame, self.edit),
        )
        before = self.proxy_connects(authority)
        self.authorize_clipboard(reading=True)
        activate()
        self.wait(
            "Paste and go to search for the clipboard text",
            lambda: self.address_text() == expected and self.proxy_connects(authority) > before,
        )
        return {
            "address": expected,
            "new_loopback_proxy_connects": self.proxy_connects(authority) - before,
        }

    def tracked_addresses(self):
        target = self.fixture.url("two")
        dirty = target + "?utm_source=fixture&keep=a%2Fb&fbclid=fixture&keep=2&flag#target"
        clean = target + "?keep=a%2Fb&keep=2&flag#target"
        return dirty, clean

    def tracked_page_ready(self, dirty, before):
        return (self.browser.state(self.frame) == ("Astra Fixture Two \u2014 Astra", dirty)
                and self.fixture.beacons("two") > before)

    def check_paste_and_go(self):
        search = self.check_paste_and_search(
            "astra caf\u00e9 & tea",
            "https://www.google.com/search?q=astra+caf%C3%A9+%26+tea",
            "www.google.com:443",
            lambda: self.menu("g", owner=self.edit),  # Paste and &go in the native address edit
        )
        self.report["L217"] = {"address_menu_search": search}
        dirty, clean = self.tracked_addresses()
        self.copy_text(dirty)
        self.edit_text(self.fixture.url("one"))
        before = self.fixture.beacons("two")
        self.authorize_clipboard(reading=True)
        self.press(ord("L"), VK_CONTROL, VK_SHIFT)
        self.wait("Paste and go to render the tracked loopback address",
                  lambda: self.tracked_page_ready(dirty, before))
        self.report["L217"].update({
            "address": dirty,
            "new_ready_beacons": self.fixture.beacons("two") - before,
        })
        return dirty, clean

    def check_paste_and_clean_copy(self):
        dirty, clean = self.check_paste_and_go()
        self.check_clean_copy(dirty, clean)

    def check_page_paste_and_go(self):
        initial = self.fixture.url("one")
        before = self.fixture.beacons("one")
        self.browser.navigate(self.frame, initial)
        title = "Astra Fixture One \u2014 Astra"
        self.wait("a fresh initial page for the Page menu", lambda: (
            self.browser.state(self.frame) == (title, initial) and self.fixture.beacons("one") > before
        ))
        draft_path = "/smoke/one?unsubmitted=paste-go"
        draft = initial + "?unsubmitted=paste-go"
        path = "/smoke/two?paste_go=page"
        target = self.fixture.url("two") + "?paste_go=page"
        search_authorities = ("www.google.com:443", "www.bing.com:443")

        def stage_and_activate(text):
            self.copy_text(text)
            assert_equal(self.address_text(), text, "Fixture text copied from the owned edit")
            self.edit_text(draft)
            assert_equal(self.address_text(), draft, "Unsubmitted draft before Paste and go")
            clipboard = self.clipboard_sequence()
            self.authorize_clipboard(reading=True)
            self.menu("g", submenu="&Page", item="Paste and &go")
            return clipboard

        with self.fixture.lock:
            initial_gets = self.fixture.gets[path]
        initial_connects = tuple(map(self.proxy_connects, search_authorities))
        assert_equal(initial_gets, 0, "Page menu target requests before activation")
        clipboard = stage_and_activate(target.replace("://", ":///", 1))
        notice = self.dialog("Astra")
        self.isolated.window_thread(self.browser, notice)
        message = ctypes.create_unicode_buffer(256)
        self.browser.send(self.control(notice, INFO_TEXT_CONTROL), WM_GETTEXT, len(message), message)
        expected = "Enter a valid HTTP or HTTPS address without credentials."
        assert_equal(message.value, expected, "Message rejecting an invalid pasted web address")
        self.close_dialog(notice)
        thread = self.isolated.window_thread(self.browser, self.frame)
        self.wait("address edit focus after rejected Paste and go",
                  lambda: self.isolated.active_edit(thread, self.frame, self.edit))
        assert_equal(self.browser.state(self.frame), (title, draft), "Page and draft after rejected Paste and go")
        assert_equal(self.clipboard_sequence(), clipboard, "Clipboard after rejected Paste and go")
        with self.fixture.lock:
            rejected_gets = self.fixture.gets[path] - initial_gets
        assert_equal(rejected_gets, 0, "Loopback target requests after rejected Paste and go")
        connects = tuple(map(self.proxy_connects, search_authorities))
        assert_equal(connects, initial_connects, "Search proxy requests after rejected Paste and go")

        before = self.fixture.beacons("two")
        clipboard = stage_and_activate(f"  {target}  ")
        self.wait("Page menu to load the trimmed clipboard URL", lambda: self.tracked_page_ready(target, before))
        assert_equal(self.clipboard_sequence(), clipboard, "Clipboard after successful Paste and go")
        with self.fixture.lock:
            destination_gets = self.fixture.gets[path] - initial_gets
            draft_gets = self.fixture.gets[draft_path]
        assert_equal(draft_gets, 0, "Requests for the unsubmitted draft after using the Page menu")
        if destination_gets < 1:
            raise SmokeFailure("Page menu loaded a document without requesting the exact clipboard route")
        return {
            "rejected_notice": message.value,
            "rejected_target_requests": rejected_gets,
            "rejected_search_connects": sum(connects) - sum(initial_connects),
            "retained_draft": draft,
            "draft_requests": draft_gets,
            "destination": target,
            "destination_requests": destination_gets,
            "new_ready_beacons": self.fixture.beacons("two") - before,
            "clipboard_unchanged": True,
        }

    def check_clean_copy_only(self):
        dirty, clean = self.tracked_addresses()
        # The launch address belongs to the active tab before WebView2 is ready.
        # The native copy commands only use that tab's URL and the address edit.
        try:
            self.wait("the startup tab's tracked loopback URL", lambda: self.address_text() == dirty)
            self.check_clean_copy(dirty, clean)
        finally:
            with self.fixture.lock:
                self.report.setdefault("L218", {})["startup_fixture"] = {
                    "document_requests": self.fixture.documents["two"],
                    "ready_beacons": self.fixture.ready["two"],
                }

    def check_clean_copy(self, dirty, clean):
        assert_equal(self.address_text(), dirty, "Tracked URL in the current tab")
        draft = self.fixture.url("one") + "?utm_medium=fixture&keep=x%2Fy#draft"
        self.press(ord("L"), VK_CONTROL)
        thread = self.isolated.window_thread(self.browser, self.frame)
        self.wait("address edit focus for the unsubmitted draft",
                  lambda: self.isolated.active_edit(thread, self.frame, self.edit))
        self.edit_text(draft)
        assert_equal(self.address_text(), draft, "Address draft before Page menu copy")
        previous_clipboard = self.clipboard_sequence()
        self.menu("c", submenu="&Page", item="Copy &clean link")
        self.wait(
            "the Page menu to copy a clean link",
            lambda: self.clipboard_sequence() not in (0, previous_clipboard),
        )
        self.edit_text("")
        self.clipboard_message(WM_PASTE)
        copied = self.address_text()
        assert_equal(copied, clean, "Native Copy clean link clipboard contents")
        evidence = self.report["L218"] = {
            "page_menu": {"current_address": dirty, "unsubmitted_draft": draft, "clipboard_address": copied},
        }
        self.check_copy_clean_draft(draft)

        # Escape restores the actual active-tab URL from the browser model.
        # This also catches a copy command that replaces the tab's URL with the draft or cleaned URL.
        self.press(ord("L"), VK_CONTROL)
        self.wait("address edit focus before restoring the tab URL",
                  lambda: self.isolated.active_edit(thread, self.frame, self.edit))
        self.browser.key(self.edit, VK_ESCAPE)
        self.wait("the unchanged active-tab URL after both copies", lambda: self.address_text() == dirty)

        def request_target(url):
            parsed = urlsplit(url)
            return parsed.path, parsed.query

        unexpected_targets = {request_target(url) for url in (
            draft, clean, evidence["draft_address_menu"]["clipboard_address"],
        )}
        with self.fixture.lock:
            unexpected_requests = sum(
                count for path, count in self.fixture.gets.items() if request_target(path) in unexpected_targets
            )
        assert_equal(unexpected_requests, 0, "Requests for the draft or cleaned destination")
        evidence["restored_tab_address"] = self.address_text()
        evidence["unexpected_destination_requests"] = unexpected_requests

    def check_copy_clean_draft(self, draft):
        clean = self.fixture.url("one") + "?keep=x%2Fy#draft"
        thread = self.isolated.window_thread(self.browser, self.frame)

        def edit_focused():
            return self.isolated.active_edit(thread, self.frame, self.edit)

        if not edit_focused():
            self.press(ord("L"), VK_CONTROL)
            self.wait("address edit focus for Copy clean link", edit_focused)
        self.edit_text(draft)
        selection = self.select_address(1, 5)
        previous_clipboard = self.clipboard_sequence()
        self.menu("l", owner=self.edit, item="Copy clean &link")
        self.wait(
            "the address menu to copy a clean draft",
            lambda: self.clipboard_sequence() not in (0, previous_clipboard),
        )
        draft_after_copy = self.address_text()
        assert_equal(draft_after_copy, draft, "Address draft after Copy clean link")
        assert_equal(self.scalar(self.edit, EM_GETSEL), selection, "Address selection after Copy clean link")
        self.edit_text("")
        self.clipboard_message(WM_PASTE)
        copied = self.address_text()
        assert_equal(copied, clean, "Native Copy clean link clipboard contents for the draft")
        self.report["L218"]["draft_address_menu"] = {
            "draft": draft_after_copy, "clipboard_address": copied, "selection_preserved": True,
        }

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
        authority = "www.bing.com:443"
        self.wait(
            "the rejecting loopback proxy to receive Bing CONNECT",
            lambda: self.proxy_connects(authority),
        )
        self.report["L212"] = {
            "initial_provider": before,
            "selected_provider": "Bing",
            "address": expected,
            "loopback_proxy_connects": self.proxy_connects(authority),
        }

    def combo_label(self, choice):
        index = self.scalar(choice, CB_GETCURSEL)
        label = ctypes.create_unicode_buffer(256)
        if index < 0 or self.browser.send(choice, CB_GETLBTEXT, index, label) == CB_ERR:
            raise SmokeFailure("Could not read the current native Search engine label")
        return label.value

    def proxy_connects(self, authority):
        with self.fixture.lock:
            return self.fixture.connects[authority]

    def browser_environment(self):
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking "
            f"--proxy-server=http://127.0.0.1:{self.fixture.server_port} --proxy-bypass-list=127.0.0.1"
        )
        return env

    def start_browser(self):
        env = self.browser_environment()
        if self.args.clipboard_ops:
            launch_args = ()
            if self.args.copy_clean_only:
                launch_args = (self.tracked_addresses()[0],)
            elif self.args.hosted_clipboard:
                launch_args = (self.fixture.url("one"),)
            return StationBrowser(
                self.native, self.args.exe, self.profile, env, self.isolated, hosted=self.args.hosted_clipboard,
                launch_args=launch_args,
            )
        else:
            launch_args = ("--no-address-menu-clipboard",) if self.args.spellcheck_only else ()
            with patch.dict(os.environ, env, clear=True):
                return Browser(
                    self.native, self.args.exe, self.profile, self.args.out,
                    restore=False, launch_args=launch_args,
                )

    def open_address(self):
        self.frame = self.wait("an owned Astra frame and edit", self.first_frame)
        self.edit = self.control(self.frame, ADDRESS_CONTROL)
        assert_equal(self.class_name(self.edit), "Edit", "Native address control class")

    def wait_for_initial_page(self):
        initial = self.fixture.url("one")
        if not self.args.hosted_clipboard:
            self.browser.navigate(self.frame, initial)
        try:
            self.wait("the initial loopback page", lambda: self.fixture.beacons("one"))
        except SmokeFailure:
            if self.args.hosted_clipboard:
                with self.fixture.lock:
                    gets = self.fixture.documents["one"]
                print(f"Address start GET={gets} address={self.address_text() == initial}", flush=True)
            raise

    def focus_edit(self):
        self.press(ord("L"), VK_CONTROL)
        thread = self.isolated.window_thread(self.browser, self.frame)
        self.wait("address edit focus", lambda: self.isolated.active_edit(thread, self.frame, self.edit))

    def run(self):
        self.browser = self.start_browser()
        try:
            self.open_address()
            if self.args.clipboard_ops:
                self.authorize_clipboard()
            if self.args.copy_clean_only:
                self.check_clean_copy_only()
                return
            self.wait_for_initial_page()
            self.focus_edit()
            if self.args.web_clipboard_only:
                from web_clipboard_live import check_web_clipboard

                self.report["L232"] = {"native_to_web_editable": check_web_clipboard(self)}
                return
            if self.args.spellcheck_only:
                self.check_spellcheck()
                return
            if self.args.paste_go_only:
                self.check_paste_and_go()
                self.report["L217"]["page_menu"] = self.check_page_paste_and_go()
                return
            if self.args.clipboard_ops:
                self.check_clipboard()
                self.check_paste_and_clean_copy()
                self.report["L217"]["page_menu"] = self.check_page_paste_and_go()
            self.check_provider()
            if self.args.clipboard_ops:
                self.report["L217"]["shortcut_selected_provider_search"] = self.check_paste_and_search(
                    "astra caf\u00e9 & \U0001f680",
                    "https://www.bing.com/search?q=astra+caf%C3%A9+%26+%F0%9F%9A%80",
                    "www.bing.com:443",
                    lambda: self.press(ord("L"), VK_CONTROL, VK_SHIFT),
                )
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


class HostedAddressRun(AddressRun):
    def start_hosted_browser(self, start):
        with patch.dict(os.environ, self.browser_environment(), clear=True):
            return Browser(self.native, self.args.exe, self.profile, self.args.out,
                           restore=False, launch_args=(start,))

    def start_browser(self):
        return self.start_hosted_browser(self.fixture.url("one"))

    def open_address(self):
        super().open_address()
        self.activate_frame()

    def activate_frame(self):
        self.isolated.window_thread(self.browser, self.frame)
        if self.isolated.foreground() != self.frame:
            self.isolated.activate(self.frame)
        self.wait("the disposable Astra frame to become foreground", lambda: self.isolated.foreground() == self.frame)

    def wait_for_initial_page(self):
        initial = self.fixture.url("one")
        title = "Astra Fixture One \u2014 Astra"
        startup = self.report["startup_fixture"] = {}

        def document_ready():
            with self.fixture.lock:
                startup["document_requests"] = self.fixture.gets[urlsplit(initial).path]
                startup["ready_beacons"] = self.fixture.ready["one"]
            startup["address"] = initial
            startup["frame_matches"] = self.browser.state(self.frame) == (title, initial)
            return startup["document_requests"] > 0 and startup["ready_beacons"] > 0 and startup["frame_matches"]

        self.wait("the hosted startup loopback document", document_ready)

    def authorize_clipboard(self, *, reading=False):
        for window in (self.frame, self.edit):
            self.isolated.window_thread(self.browser, window)
        foreground = self.isolated.foreground()
        if foreground != self.frame and (not foreground or foreground != self.popup_window()):
            raise SmokeFailure("The disposable Astra frame lost the foreground")
        if reading:
            owner = self.isolated.clipboard_owner()
            self.isolated.window_thread(self.browser, owner)

    def focus_edit(self):
        self.activate_frame()
        thread = self.isolated.window_thread(self.browser, self.frame)

        def edit_focused():
            return self.isolated.active_edit(thread, self.frame, self.edit)

        if not edit_focused():
            self.press(ord("L"), VK_CONTROL)
            self.wait("the Astra address edit to receive focus", edit_focused)


def worker(args, report, disposable_profile=None):
    check_desktop()
    isolated = IsolatedWheel()
    if args.clipboard_ops:
        if args.hosted_clipboard:
            require_hosted_candidate(args.exe)
        require_clipboard_station(isolated, args.hosted_clipboard)
        report["isolated_clipboard"] = not args.hosted_clipboard
        report["clipboard_scope"] = HOSTED_CLIPBOARD if args.hosted_clipboard else "private-station"
        profile = Path(os.environ[PROFILE_ENV]).resolve()
    else:
        isolated.require_desktop(isolated.current_thread())
        profile = Path(disposable_profile).resolve()
    run_fixture(args, report, profile, isolated)


def run_fixture(args, report, profile, isolated, run_type=AddressRun):
    if not profile.is_dir() or any(profile.iterdir()):
        raise SmokeFailure("The address operations worker requires an empty disposable profile")
    with loopback_fixture() as fixture:
        fixture.gets = Counter()
        fixture.connects = Counter()
        fixture.RequestHandlerClass = AddressFixture
        if args.web_clipboard_only:
            from web_clipboard_live import web_clipboard_handler

            fixture.RequestHandlerClass = web_clipboard_handler(AddressFixture)
        test = run_type(args, fixture, profile, isolated)
        report["checks"] = test.report
        test.run()


def hosted_address_worker(args, report):
    if any(key in os.environ for key in ("ASTRA_DIAGNOSTIC_DESKTOP", STATION_ENV, PROFILE_ENV)):
        raise SmokeFailure("The foreground address probe requires a fresh hosted worker")
    require_hosted_candidate(args.exe)
    isolated = HostedInput()
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
    except Unsupported as error:
        raise SmokeFailure(str(error)) from error
    report.update(isolated_clipboard=False, clipboard_scope=HOSTED_CLIPBOARD, desktop="hosted-input")
    with disposable_workspace() as root:
        profile = root / "profile"
        profile.mkdir()
        run_fixture(args, report, profile, isolated, HostedAddressRun)


def launch_worker(args, startup_desktop, desktop, **extra_env):
    command = [sys.executable, "-B", str(Path(__file__).resolve()), "--worker",
               "--exe", str(args.exe), "--out", str(args.out)]
    if args.spellcheck_only:
        command.append("--spellcheck-only")
    if args.paste_go_only:
        command.append("--paste-go-only")
    if args.copy_clean_only:
        command.append("--copy-clean-only")
    if args.web_clipboard_only:
        command.append("--web-clipboard-only")
    if args.hosted_clipboard:
        command.append("--hosted-clipboard")
    env = {**os.environ, **extra_env, "ASTRA_DIAGNOSTIC_DESKTOP": desktop, "PYTHONUTF8": "1"}
    with launch_desktop_job(command, env, startup_desktop) as job:
        status = job_exit_code(job, 35000)
        if status is None:
            raise SmokeFailure("The isolated address operations worker exceeded 35 seconds")
        return status


def launch(args):
    if args.spellcheck_only:
        return run_on_desktop(lambda desktop: launch_worker(args, desktop, desktop))
    if args.hosted_clipboard:
        require_hosted_candidate(args.exe)
        with tempfile.TemporaryDirectory(prefix="astra-address-ops-", ignore_cleanup_errors=True) as profile:
            return run_on_desktop(lambda desktop: launch_worker(
                args, f"WinSta0\\{desktop}", desktop, **{PROFILE_ENV: profile},
            ))
    with private_station() as (station, desktop), tempfile.TemporaryDirectory(
        prefix="astra-address-ops-", ignore_cleanup_errors=True
    ) as profile:
        return launch_worker(args, f"{station}\\{desktop}", desktop,
                             **{STATION_ENV: station, PROFILE_ENV: profile})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--search-only", action="store_true", help="Check search selection on an isolated desktop without clipboard access")
    modes.add_argument("--paste-go-only", action="store_true",
                       help="Check the native Paste and go menu and shortcut on a private clipboard station")
    modes.add_argument("--copy-clean-only", action="store_true",
                       help="Check Page and address draft copy commands on a private clipboard station")
    modes.add_argument("--web-clipboard-only", action="store_true",
                       help="Check that WebView2 pastes an exact fixture value copied from the native address bar")
    modes.add_argument("--spellcheck-only", action="store_true",
                       help="Check native suggestions on a non-input desktop with an English Windows dictionary")
    parser.add_argument("--hosted-clipboard", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.clipboard_ops = not (args.search_only or args.spellcheck_only)
    if args.hosted_clipboard and (not args.clipboard_ops or args.paste_go_only):
        parser.error("Hosted clipboard requires the full address, clean copy, or web clipboard fixture")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    hosted_input = args.hosted_clipboard and not (args.copy_clean_only or args.web_clipboard_only)
    if hosted_input and args.worker:
        parser.error("The foreground address probe cannot run inside an isolated worker")
    args.timeout = 8 if hosted_input else 6
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    result_path = args.out / "results.json"
    if not args.worker:
        args.out.mkdir(parents=True, exist_ok=False)
    needs_desktop = args.spellcheck_only and not os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP")
    if not args.worker and not hosted_input and (args.clipboard_ops or needs_desktop):
        try:
            status = launch(args)
            if result_path.is_file():
                print(result_path.read_text(encoding="utf-8"), end="")
                return status
            raise SmokeFailure(f"The worker exited with code {status} without reporting results")
        except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
            with args.exe.open("rb") as executable:
                sha256 = hashlib.file_digest(executable, "sha256").hexdigest()
            report = {"exe": str(args.exe), "sha256": sha256, "status": "failed",
                      "phase": "worker setup", "failure": str(error)}
            result_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            print(f"FAIL  {error}", file=sys.stderr)
            return 1

    with args.exe.open("rb") as executable:
        report = {"exe": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    if args.spellcheck_only:
        report["scope"] = "Windows dictionary and native address menu correction/undo on a non-input desktop"
    try:
        if hosted_input:
            hosted_address_worker(args, report)
        elif args.clipboard_ops:
            worker(args, report)
        else:
            with tempfile.TemporaryDirectory(prefix="astra-address-proof-", ignore_cleanup_errors=True) as profile:
                worker(args, report, profile)
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, KeyError) as error:
        report.update(status="failed", failure=str(error))
    result_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
