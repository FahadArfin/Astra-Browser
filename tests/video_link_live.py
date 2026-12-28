"""Check Astra's native WebView2 link commands on an isolated desktop."""

import argparse
import ctypes
from ctypes import wintypes as w
from html import escape
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

from features import GW_OWNER, powershell
from hosted_clipboard import HOSTED_CLIPBOARD, require_hosted_candidate
from isolated_checks import check_desktop
from isolated_desktop import run_on_desktop
from msaa_live import ROLE_PAGE_TAB, client_for
from smoke import (
    Browser, FixtureHandler, SmokeFailure, VK_CONTROL, VK_SHIFT, WM_GETTEXT, WM_KEYDOWN, WM_SETTEXT,
    bind, loopback_fixture, win_error,
)
from tabflows import VK_ESCAPE, WM_MOUSEMOVE, mouse_coordinates
from wheel_live import IsolatedWheel, close, wait
from wizard import BM_CLICK


MENU_ITEM = "Open video in WebRust2…"
REDDIT_MENU = "Open link in Old Reddit"
DISLIKES_MENU = "Estimated YouTube dislikes…"
CLEAN_COPY = "Copy clean link"
STANDARD_COPY = {"Copy link", "Copy link address"}
PROMPT = "WebRust2 · Servo MSE"
SHARED = "https://www.youtube.com/watch?v=8aGhZQkoFbQ&si=fixture"
CLEAN = "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
ORDINARY_CLEAN = "/unvisited?q=%2F%20&flag&q=a+b&si=record-value#part"
REDDIT_LINK = "https://www.reddit.com/r/rust/comments/ab12/fixture/?sort=new&utm_source=fixture#cd34"
OLD_REDDIT = "https://old.reddit.com/r/rust/comments/ab12/fixture/?sort=new#cd34"
REDDIT_PROFILE_LINK = (
    "https://www.reddit.com/u/Astra-Fixture/comments/ab12/caf%C3%A9/cd34/"
    "?sort=top&context=4&depth=2&utm_source=fixture#ef56"
)
OLD_REDDIT_PROFILE = (
    "https://old.reddit.com/user/Astra-Fixture/comments/ab12/caf%C3%A9/cd34/?sort=top&context=4&depth=2#ef56"
)
REDDIT_DESTINATIONS = {"/reddit": OLD_REDDIT, "/reddit-profile": OLD_REDDIT_PROFILE}
REDDIT_AUTHORITY = "www.reddit.com:443"
OLD_REDDIT_AUTHORITY = "old.reddit.com:443"
REDDIT_LOOKALIKE = "www.reddit.com.invalid:443"
REDDIT_AUTHORITIES = (REDDIT_AUTHORITY, OLD_REDDIT_AUTHORITY, REDDIT_LOOKALIKE)
WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON = 0x0204, 0x0205, 0x0002
EDIT_ID, IDCANCEL = 100, 2
VK_F9 = 0x78
WM_PASTE = 0x0302
CF_UNICODETEXT = 13
HOSTED_LINK_PATH = "/clipboard-links"
HOSTED_LINK_TITLE = "Astra link clipboard fixture"
HOSTED_LINK_CASES = ("/video", "/signed", "/ordinary", "/sensitive")

PAGES = {
    "/video": ("Astra fixture public video", SHARED),
    "/ordinary": (
        "Astra fixture tracked link",
        "/unvisited?q=%2F%20&utm_source=fixture&flag&q=a+b&si=record-value#part",
    ),
    "/signed": ("Astra fixture signed link", "/unvisited?signature=fixture&utm_source=fixture"),
    "/sensitive": ("Astra fixture sensitive link", "/unvisited?access_token=fixture&utm_source=fixture"),
    "/reddit": ("Astra fixture Reddit link", REDDIT_LINK),
    "/reddit-classic": ("Astra fixture Old Reddit link", OLD_REDDIT),
    "/reddit-signed": ("Astra fixture signed Reddit link", REDDIT_LINK.replace("?sort", "?signature=fixture&sort")),
    "/reddit-lookalike": ("Astra fixture Reddit lookalike", "https://www.reddit.com.invalid/r/rust/"),
    "/reddit-login": ("Astra fixture Reddit sign-in link", "https://www.reddit.com/account/login/"),
    "/reddit-profile": ("Astra fixture profile comment permalink", REDDIT_PROFILE_LINK),
    "/reddit-profile-signed": (
        "Astra fixture signed profile comment permalink",
        REDDIT_PROFILE_LINK.replace("?sort", "?signature=fixture&sort"),
    ),
    "/reddit-profile-unsupported": (
        "Astra fixture profile API URL",
        REDDIT_PROFILE_LINK.replace("caf%C3%A9/cd34/", "fixture.json/"),
    ),
}


class VideoFixture(FixtureHandler):
    def do_GET(self):
        path = self.path
        if path == HOSTED_LINK_PATH:
            return self.send_document(path, hosted_link_document())
        if path not in PAGES:
            if path.partition("?")[0] == "/unvisited":
                with self.server.lock:
                    self.server.ready["/unvisited"] += 1
            return self.send_error(404)
        title, href = PAGES[path]
        page = f"""<!doctype html><meta charset="utf-8"><title>{title}</title>
<style>a {{ position: fixed; inset: 12%; display: grid; place-items: center; }}</style>
<link rel="icon" href="data:,">
<a id="fixture" href="{escape(href, quote=True)}">Fixture link</a>
<script>
const link = document.querySelector('#fixture');
const mark = (event) => navigator.sendBeacon(location.pathname + '/' + event);
link.addEventListener('click', (e) => e.preventDefault());
link.addEventListener('contextmenu', (e) => {{
    if (e.isTrusted && e.button === 2) mark('context');
}});
addEventListener('load', () => mark('ready'));
</script>""".encode("utf-8")
        self.send_document(path, page)

    def send_document(self, path, page):
        with self.server.lock:
            self.server.ready[path + "/document"] += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(page)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; "
                         "style-src 'unsafe-inline'; img-src data:; connect-src 'self'")
        self.end_headers()
        self.wfile.write(page)

    def do_POST(self):
        path, _, event = self.path.rpartition("/")
        origin = f"http://127.0.0.1:{self.server.server_port}"
        hosted_case = path.removeprefix(HOSTED_LINK_PATH)
        allowed = ((path in PAGES and event in ("ready", "context"))
                   or (path == HOSTED_LINK_PATH and event == "ready")
                   or (path != hosted_case and hosted_case in HOSTED_LINK_CASES and event == "context"))
        if not allowed or self.headers.get("Origin") != origin:
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[self.path] += 1
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        authority = self.path.casefold()
        with self.server.lock:
            self.server.ready["blocked_connects"] += 1
            if authority == "www.youtube.com:443":
                self.server.ready["video_connects"] += 1
            if authority in REDDIT_AUTHORITIES:
                self.server.ready[authority] += 1
        self.send_error(403)


def hosted_link_document():
    links = []
    for path in HOSTED_LINK_CASES:
        title, href = PAGES[path]
        links.append(f'<a data-case="{path}" href="{escape(href, quote=True)}">{title}</a>')
    return f"""<!doctype html><meta charset="utf-8"><title>{HOSTED_LINK_TITLE}</title>
<link rel="icon" href="data:,">
<style>
main {{ position: fixed; inset: 0; display: grid; grid-template: repeat(2, 1fr) / repeat(2, 1fr); }}
a {{ display: grid; place-items: center; }}
</style>
<main>{''.join(links)}</main>
<script>
for (const link of document.links) {{
    link.addEventListener('contextmenu', (event) => {{
        if (event.isTrusted && event.button === 2) {{
            navigator.sendBeacon(location.pathname + link.dataset.case + '/context');
        }}
    }});
}}
addEventListener('load', () => navigator.sendBeacon(location.pathname + '/ready'), {{once: true}});
</script>""".encode("utf-8")


def inspect_link_menu(windows, invoke, require_clipboard_access):
    handles = ",".join(str(hwnd) for hwnd in windows)
    if invoke not in (None, MENU_ITEM, CLEAN_COPY, REDDIT_MENU, DISLIKES_MENU):
        raise ValueError("Only Astra fixture commands may be invoked")
    if invoke == CLEAN_COPY:
        require_clipboard_access()
    command = invoke or ""
    try:
        return json.loads(powershell(rf"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$scope = [Windows.Automation.TreeScope]::Subtree
$kind = [Windows.Automation.AutomationElement]::ControlTypeProperty
$itemType = [Windows.Automation.ControlType]::MenuItem
$condition = [Windows.Automation.PropertyCondition]::new($kind, $itemType)
$linkCommands = 'Open link in new tab', 'Open link in new window', 'Copy link', 'Copy link address'
$deadline = [Diagnostics.Stopwatch]::StartNew()
do {{
    foreach ($hwnd in @({handles})) {{
        try {{
            $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$hwnd)
            $items = @($root.FindAll($scope, $condition))
            $names = @($items | ForEach-Object {{ $_.Current.Name }})
            if (-not ($names | Where-Object {{ $linkCommands -contains $_ }})) {{ continue }}
            $invokePattern = [Windows.Automation.InvokePattern]::Pattern
            $actionable = @($items | Where-Object {{
                $pattern = $null
                $_.Current.IsEnabled -and $_.TryGetCurrentPattern($invokePattern, [ref]$pattern)
            }} | ForEach-Object {{ $_.Current.Name }})
            $matches = @($items | Where-Object {{ $_.Current.Name -ceq '{command}' }})
            $invoked = $false
            if ('{command}' -and $matches.Count -eq 1) {{
                $matches[0].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
                $invoked = $true
            }}
            ConvertTo-Json -Compress -InputObject @{{
                hwnd=$hwnd; names=$names; actionable=$actionable; invoked=$invoked
            }}
            exit
        }} catch [Windows.Automation.ElementNotAvailableException] {{}}
    }}
    Start-Sleep -Milliseconds 60
}} while ($deadline.ElapsedMilliseconds -lt 1800)
throw 'No WebView2 link context menu was exposed through Windows UI Automation'
"""))
    except subprocess.CalledProcessError as error:
        raise SmokeFailure(error.stderr.strip() or "Windows UI Automation could not read the link menu") from error


class LinkCheck:
    def __init__(self, browser, isolated, fixture):
        self.browser = browser
        self.isolated = isolated
        self.native = browser.native
        self.fixture = fixture
        self.deadline = time.monotonic() + 22
        self.owner = bind(isolated.user, "GetWindow", w.HWND, w.HWND, w.UINT)
        self.control = bind(isolated.user, "GetDlgItem", w.HWND, w.HWND, ctypes.c_int)

    def wait(self, description, condition):
        return wait(self.browser, self.deadline, description, condition)

    def windows(self, pids):
        windows = {}

        @self.native.enumerator
        def visit(hwnd, _):
            if self.native.pid(hwnd) in pids and self.native.visible(hwnd):
                name = ctypes.create_unicode_buffer(256)
                if self.native.class_name(hwnd, name, len(name)):
                    windows[hwnd] = name.value
            return True

        self.native.enum_windows(visit, 0)
        return windows

    def caption(self, window):
        text = ctypes.create_unicode_buffer(256)
        self.native.window_title(window, text, len(text))
        return text.value

    def right_click(self, target, point):
        self.isolated.window_thread(self.browser, target)
        if not self.isolated.to_client(target, ctypes.byref(point)):
            raise win_error("ScreenToClient(WebView2 render widget)")
        position = mouse_coordinates((point.x, point.y))
        for message, flags in ((WM_MOUSEMOVE, 0), (WM_RBUTTONDOWN, MK_RBUTTON), (WM_RBUTTONUP, 0)):
            if not self.native.post_message(target, message, flags, position):
                raise win_error("PostMessageW(WebView2 right-click)")

    def load(self, frame, path):
        title, _ = PAGES[path]
        state = (f"{title} — Astra", f"http://127.0.0.1:{self.fixture.server_port}{path}")
        self.browser.navigate(frame, state[1])
        self.wait("the loopback link page", lambda: (
            self.fixture.beacons(path + "/ready") and self.browser.state(frame) == state
        ))
        return state

    def link_target(self, frame, _path):
        return self.isolated.target(self.browser, frame)

    def context_count(self, path):
        return self.fixture.beacons(path + "/context")

    def choose(self, frame, path, *, invoke=None):
        if invoke == CLEAN_COPY:
            self.require_clipboard_station(frame)
            sequence = bind(self.isolated.user, "GetClipboardSequenceNumber", w.DWORD)
            clipboard_before = sequence()
        target, point = self.wait("the owned WebView2 render widget", lambda: self.link_target(frame, path))
        pids = {self.browser.process.pid, self.native.pid(target)} - {None}
        existing = self.windows(pids)
        before = self.context_count(path)
        self.right_click(target, point)
        self.wait("trusted right-click on the fixture link", lambda: self.context_count(path) > before)

        def menu_windows():
            return [hwnd for hwnd, name in self.windows(pids).items()
                    if hwnd not in existing and (name == "#32768" or name.startswith("Chrome_WidgetWin_"))]

        # Chromium can expose the popup from a new top-level HWND or under the WebView's UIA tree.
        popup_deadline = min(self.deadline, time.monotonic() + 0.5)
        popups = menu_windows()
        while not popups and time.monotonic() < popup_deadline:
            time.sleep(0.025)
            popups = menu_windows()
        windows = [*popups, target, frame]
        for window in windows:
            self.isolated.window_thread(self.browser, window)
        if invoke == CLEAN_COPY:
            self.require_clipboard_station(frame)
            if sequence() != clipboard_before:
                raise SmokeFailure("The link context menu changed the private clipboard before invocation")
        menu = inspect_link_menu(windows, invoke, lambda: self.require_clipboard_station(frame))
        names = menu["names"]
        sensitive = {"/signed", "/reddit-signed", "/reddit-profile-signed", "/sensitive"}
        if (names.count(MENU_ITEM) != int(path == "/video") or menu["invoked"] != bool(invoke)
                or names.count(CLEAN_COPY) != int(path not in sensitive)
                or names.count(REDDIT_MENU) != int(path in REDDIT_DESTINATIONS) or STANDARD_COPY.isdisjoint(names)):
            raise SmokeFailure(f"Unexpected link menu items for {path}: {names!r}")
        custom = [name for name in (CLEAN_COPY, MENU_ITEM, REDDIT_MENU) if name in names]
        if custom:
            after_copy = next(index + 1 for index, name in enumerate(names) if name in STANDARD_COPY)
            if names[after_copy:after_copy + len(custom)] != custom:
                raise SmokeFailure(f"Link actions did not follow the standard copy command: {names!r}")
            if any(name not in menu["actionable"] for name in custom):
                raise SmokeFailure(f"Custom link action was disabled or missing Invoke: {menu!r}")
        menu_window = menu.pop("hwnd")
        if not invoke:
            self.isolated.window_thread(self.browser, menu_window)
            if self.native.pid(menu_window) not in pids:
                raise SmokeFailure("The right-click menu window changed before dismissal")
            if not self.native.post_message(menu_window, WM_KEYDOWN, VK_ESCAPE, 1):
                raise win_error("PostMessageW(Escape to link menu)")
        return menu

    def tab_count(self, frame):
        with client_for(self, frame) as client:
            return sum(client.integer(13, "accRole", child) == ROLE_PAGE_TAB for child in client.children())

    def run_reddit(self, report):
        frame = self.wait("the isolated Astra frame", lambda: next(iter(self.browser.frames()), None))
        self.isolated.window_thread(self.browser, frame)
        self.wait("one native tab in the isolated frame", lambda: self.tab_count(frame) == 1)

        menus = {}
        for path in ("/reddit-classic", "/reddit-signed", "/reddit-lookalike", "/reddit-login",
                     "/reddit-profile-signed", "/reddit-profile-unsupported"):
            source = self.load(frame, path)
            menus[path] = self.choose(frame, path)
            if self.browser.frames() != [frame] or self.tab_count(frame) != 1 or self.browser.state(frame) != source:
                raise SmokeFailure(f"Dismissing the menu changed the source tab at {path}")
        if any(self.fixture.beacons(host) for host in REDDIT_AUTHORITIES):
            raise SmokeFailure("Opening the link menu attempted a Reddit connection")

        report["reddit_menus"] = menus
        report["invoked_menu"], report["old_reddit_destination"] = self.open_reddit_link(
            frame, "/reddit", REDDIT_DESTINATIONS["/reddit"],
        )
        report["profile_invoked_menu"], report["old_reddit_profile_destination"] = self.open_reddit_link(
            frame, "/reddit-profile", REDDIT_DESTINATIONS["/reddit-profile"],
        )
        report["blocked_old_reddit_connects"] = self.fixture.beacons(OLD_REDDIT_AUTHORITY)
        report["source_tab_preserved"] = True

    def open_reddit_link(self, frame, path, expected):
        source = self.load(frame, path)
        before = self.fixture.beacons(OLD_REDDIT_AUTHORITY)
        menu = self.choose(frame, path, invoke=REDDIT_MENU)

        def new_tab_destination():
            if self.browser.frames() != [frame] or self.tab_count(frame) != 2:
                return None
            state = self.browser.state(frame)
            if state and state[1] == expected and self.fixture.beacons(OLD_REDDIT_AUTHORITY) > before:
                return state[1]
            return None

        destination = self.wait(
            f"one new tab with the exact Old Reddit destination for {path}", new_tab_destination,
        )
        if any(self.fixture.beacons(host) for host in (REDDIT_AUTHORITY, REDDIT_LOOKALIKE)):
            raise SmokeFailure("The action attempted to connect to an alternate Reddit hostname")

        # Close the new tab and observe the surviving source in the same frame.
        self.browser.key(frame, ord("W"), VK_CONTROL)
        self.wait("the original source remains after closing Old Reddit", lambda: (
            self.browser.frames() == [frame] and self.tab_count(frame) == 1 and self.browser.state(frame) == source
        ))
        return menu, destination

    def require_clipboard_station(self, *windows):
        self.browser.require_clipboard_station()
        for hwnd in windows:
            self.browser.require_owned(hwnd)
            self.isolated.window_thread(self.browser, hwnd)

    def require_exact_clipboard(self, frame, expected, path):
        user = self.isolated.user
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        open_clipboard = bind(user, "OpenClipboard", w.BOOL, w.HWND)
        close_clipboard = bind(user, "CloseClipboard", w.BOOL)
        owner = bind(user, "GetClipboardOwner", w.HWND)
        get_data = bind(user, "GetClipboardData", w.HANDLE, w.UINT)
        size = bind(kernel, "GlobalSize", ctypes.c_size_t, w.HANDLE)
        lock = bind(kernel, "GlobalLock", ctypes.c_void_p, w.HANDLE)
        unlock = bind(kernel, "GlobalUnlock", w.BOOL, w.HANDLE)
        expected_bytes = (expected + "\0").encode("utf-16-le")

        def try_open():
            self.require_clipboard_station(frame)
            return open_clipboard(None)

        self.wait("the isolated clipboard to be released after copy", try_open)
        try:
            if owner() != frame:
                raise SmokeFailure(f"Astra did not own the isolated clipboard after copying {path}")
            memory = get_data(CF_UNICODETEXT)
            if not memory or size(memory) < len(expected_bytes):
                raise SmokeFailure(f"The isolated clipboard lacks the expected Unicode text for {path}")
            pointer = lock(memory)
            if not pointer:
                raise win_error("GlobalLock(isolated clipboard text)")
            try:
                actual = ctypes.string_at(pointer, len(expected_bytes))
                if actual != expected_bytes:
                    raise SmokeFailure(f"The isolated clipboard contains unexpected Unicode text for {path}")
                return actual[:-2].decode("utf-16-le")
            finally:
                unlock(memory)
        finally:
            if not close_clipboard():
                raise win_error("CloseClipboard(isolated readback)")

    def copy_link_exact(self, frame, source, path, expected):
        self.require_clipboard_station(frame)
        sequence = bind(self.isolated.user, "GetClipboardSequenceNumber", w.DWORD)
        before = sequence()
        menu = self.choose(frame, path, invoke=CLEAN_COPY)
        self.wait("new clipboard contents on the fixture station", lambda: sequence() not in (0, before))
        copied = self.require_exact_clipboard(frame, expected, path)
        if self.browser.frames() != [frame] or self.browser.state(frame) != source:
            raise SmokeFailure(f"Copying the link from {path} changed the source view")
        return menu, copied

    def check_copied_link(self, frame, source, path, expected):
        menu, copied = self.copy_link_exact(frame, source, path, expected)
        edit = self.browser.address(frame)
        self.require_clipboard_station(frame, edit)
        if not self.browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer("")):
            raise SmokeFailure("Could not prepare the address field for the clipboard readback")
        self.browser.require_clipboard_owner()
        self.browser.post(edit, WM_PASTE)
        observed = self.wait("the clean link in the native address field", lambda: (
            state[1] if (state := self.browser.state(frame)) and state[1] else None
        ))
        if observed != copied:
            raise SmokeFailure(f"Copy clean link returned the wrong fixture URL for {path}")
        if not self.browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(source[1])):
            raise SmokeFailure("Could not restore the loopback address text")
        return menu, observed

    def check_suppressed_link(self, frame, report, path, clipboard):
        source = self.load(frame, path)
        key = path.removeprefix("/")
        if clipboard:
            self.require_clipboard_station(frame)
            sequence = bind(self.isolated.user, "GetClipboardSequenceNumber", w.DWORD)
            before = sequence()
        report[f"{key}_menu"] = self.choose(frame, path)
        if clipboard:
            self.require_clipboard_station(frame)
            if sequence() != before:
                raise SmokeFailure(f"Opening the {key} link menu changed the private clipboard")
            report[f"{key}_clipboard_unchanged"] = True
        if self.browser.frames() != [frame] or self.browser.state(frame) != source:
            raise SmokeFailure(f"Opening the {key} link menu changed the source page")

    def cancel_prompt(self, frame):
        def prompt():
            return next((hwnd for hwnd, name in self.windows({self.browser.process.pid}).items()
                         if name == "#32770" and self.owner(hwnd, GW_OWNER) == frame
                         and self.caption(hwnd) == PROMPT), None)

        dialog = self.wait(f"the separate owner-modal {PROMPT} prompt", prompt)
        self.isolated.window_thread(self.browser, dialog)
        cancel = self.control(dialog, IDCANCEL)
        self.browser.require_owned(cancel)
        if self.caption(cancel) != "Cancel":
            raise SmokeFailure("The WebRust2 prompt did not expose the Cancel button")
        address = ctypes.create_unicode_buffer(1024)
        try:
            edit = self.control(dialog, EDIT_ID)
            if not edit or not self.native.visible(edit):
                raise SmokeFailure("The WebRust2 prompt did not expose its native address edit")
            self.browser.send(edit, WM_GETTEXT, len(address), address)
            if address.value != CLEAN:
                raise SmokeFailure(f"Unexpected WebRust2 prompt address {address.value!r}")
        finally:
            self.browser.post(cancel, BM_CLICK)
            self.wait("the cancelled WebRust2 prompt to close", lambda: not self.browser.owns(dialog))
        return {"title": PROMPT, "prefilled_address": address.value, "cancelled": True}

    def check_shortcut(self, frame, source):
        edit = self.browser.address(frame)
        thread = self.isolated.window_thread(self.browser, frame)
        self.browser.key(frame, ord("L"), VK_CONTROL)
        self.wait("focus on the native address bar", lambda: self.isolated.active_edit(thread, frame, edit))
        loads = self.fixture.beacons("/video/ready")
        if not self.browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(SHARED)):
            raise SmokeFailure("The native address edit rejected the share URL")
        if self.browser.state(frame) != (source[0], SHARED):
            raise SmokeFailure("The share URL was not entered on the original page")
        self.browser.key(frame, VK_F9, VK_CONTROL, VK_SHIFT)
        prompt = self.cancel_prompt(frame)
        if (self.browser.frames() != [frame] or self.caption(frame) != source[0]
                or self.fixture.beacons("/video/ready") != loads or self.fixture.beacons("video_connects")):
            raise SmokeFailure("The focused address shortcut navigated the browser")
        # Restore the displayed test address without submitting the address field.
        if not self.browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(source[1])):
            raise SmokeFailure("Could not restore the loopback address text")
        return prompt

    def run(self, report, clipboard):
        frame = self.wait("the isolated Astra frame", lambda: next(iter(self.browser.frames()), None))
        self.isolated.window_thread(self.browser, frame)
        source = self.load(frame, "/video")
        if clipboard:
            report["video_copy_menu"], report["copied_video_url"] = self.check_copied_link(
                frame, source, "/video", CLEAN,
            )
        else:
            report["address_shortcut"] = self.check_shortcut(frame, source)
            report["video_menu"] = self.choose(frame, "/video", invoke=MENU_ITEM)
            report["prompt"] = self.cancel_prompt(frame)
            if self.browser.frames() != [frame] or self.browser.state(frame) != source:
                raise SmokeFailure("Cancelling WebRust2 changed the original browser view")
        ordinary = self.load(frame, "/ordinary")
        if clipboard:
            expected = f"http://127.0.0.1:{self.fixture.server_port}{ORDINARY_CLEAN}"
            report["ordinary_menu"], report["copied_url"] = self.check_copied_link(
                frame, ordinary, "/ordinary", expected,
            )
        else:
            report["ordinary_menu"] = self.choose(frame, "/ordinary")
            if self.browser.state(frame) != ordinary:
                raise SmokeFailure("Opening the tracked link menu changed the source page")
        for path in ("/signed", "/sensitive"):
            self.check_suppressed_link(frame, report, path, clipboard)
        if clipboard:
            report["exact_clipboard"] = True
            report["isolated_exact_clipboard"] = not self.browser.hosted_clipboard
            report["clipboard_scope"] = HOSTED_CLIPBOARD if self.browser.hosted_clipboard else "private-station"
            report["fixture_port"] = self.fixture.server_port
        if self.fixture.beacons("/unvisited"):
            raise SmokeFailure("The unrelated link was unexpectedly followed")
        if self.fixture.beacons("video_connects"):
            raise SmokeFailure("The WebView2 test attempted to connect to the video site")


class HostedLinkCheck(LinkCheck):
    def __init__(self, browser, isolated, fixture):
        super().__init__(browser, isolated, fixture)
        self.origin = f"http://127.0.0.1:{fixture.server_port}"
        self.source = (f"{HOSTED_LINK_TITLE} — Astra", self.origin + HOSTED_LINK_PATH)

    def load(self, frame, _path):
        self.wait("the startup link fixture document", lambda: (
            self.fixture.beacons(HOSTED_LINK_PATH + "/ready") and self.browser.state(frame) == self.source
        ))
        return self.source

    def context_count(self, path):
        return super().context_count(HOSTED_LINK_PATH + path)

    def link_target(self, frame, path):
        current = super().link_target(frame, path)
        if not current:
            return None
        target, _ = current
        bounds = w.RECT()
        if not self.isolated.client_rect(target, ctypes.byref(bounds)):
            raise win_error("GetClientRect(WebView2 render widget)")
        row, column = divmod(HOSTED_LINK_CASES.index(path), 2)
        width, height = bounds.right - bounds.left, bounds.bottom - bounds.top
        if width < 4 or height < 4:
            return None
        point = w.POINT(bounds.left + width * (2 * column + 1) // 4, bounds.top + height * (2 * row + 1) // 4)
        if not self.isolated.to_screen(target, ctypes.byref(point)):
            raise win_error("ClientToScreen(WebView2 link fixture)")
        return target, point

    def run(self, report, clipboard):
        if not clipboard or not self.browser.hosted_clipboard:
            raise SmokeFailure("The startup link fixture requires the admitted hosted clipboard worker")
        frame = self.wait("the isolated Astra frame", lambda: next(iter(self.browser.frames()), None))
        self.isolated.window_thread(self.browser, frame)
        try:
            source = self.load(frame, HOSTED_LINK_PATH)
            report["video_copy_menu"], report["copied_video_url"] = self.copy_link_exact(frame, source, "/video", CLEAN)
            self.check_suppressed_link(frame, report, "/signed", clipboard)
            self.require_exact_clipboard(frame, CLEAN, "/signed")
            ordinary = self.origin + ORDINARY_CLEAN
            report["ordinary_menu"], report["copied_url"] = self.copy_link_exact(
                frame, source, "/ordinary", ordinary,
            )
            self.check_suppressed_link(frame, report, "/sensitive", clipboard)
            self.require_exact_clipboard(frame, ordinary, "/sensitive")
        finally:
            report["fixture_document"] = {
                "get": self.fixture.beacons(HOSTED_LINK_PATH + "/document"),
                "ready": self.fixture.beacons(HOSTED_LINK_PATH + "/ready"),
                "trusted_contexts": {path[1:]: self.context_count(path) for path in HOSTED_LINK_CASES},
            }
            report["destination_requests"] = {
                "loopback": self.fixture.beacons("/unvisited"), "youtube": self.fixture.beacons("video_connects"),
            }
        document = report["fixture_document"]
        if (document["get"] != 1 or document["ready"] != 1
                or any(count != 1 for count in document["trusted_contexts"].values())):
            raise SmokeFailure("The hosted fixture did not retain one document and one trusted click per link")
        if any(report["destination_requests"].values()):
            raise SmokeFailure("The hosted copy check attempted to follow a fixture link")
        if self.tab_count(frame) != 1 or self.browser.state(frame) != source:
            raise SmokeFailure("The hosted link commands changed the fixture tab")
        report.update(
            exact_clipboard=True, isolated_exact_clipboard=False, clipboard_scope=HOSTED_CLIPBOARD,
            fixture_port=self.fixture.server_port, source_tab_preserved=True,
        )


def launch_clipboard_worker(args):
    from address_ops_live import STATION_ENV, job_exit_code, launch_desktop_job, private_station

    def launch(station, desktop):
        command = [sys.executable, "-B", str(Path(__file__).resolve()), "--clipboard-worker",
                   "--exe", str(args.exe), "--out", str(args.out)]
        env = {**os.environ, "ASTRA_DIAGNOSTIC_DESKTOP": desktop, "PYTHONUTF8": "1"}
        if args.hosted_clipboard:
            command.append("--hosted-clipboard")
        else:
            env[STATION_ENV] = station
        with launch_desktop_job(command, env, f"{station}\\{desktop}") as job:
            status = job_exit_code(job, 35000)
            if status is None:
                raise SmokeFailure("The isolated clipboard worker exceeded 35 seconds")
            if not (args.out / "results.json").is_file():
                raise SmokeFailure(f"The isolated clipboard worker exited without results ({status})")
            return status

    if args.hosted_clipboard:
        require_hosted_candidate(args.exe)
        return run_on_desktop(lambda desktop: launch("WinSta0", desktop))
    with private_station() as (station, desktop):
        return launch(station, desktop)


def main(check_class=LinkCheck):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--reddit", action="store_true", help="Check the Old Reddit menu using the deny proxy")
    mode.add_argument("--clipboard", action="store_true", help="Check exact copy on a new private Windows station")
    mode.add_argument("--clipboard-worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--hosted-clipboard", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.hosted_clipboard and not (args.clipboard or args.clipboard_worker):
        parser.error("Hosted clipboard requires an explicit clipboard fixture")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if args.clipboard:
        try:
            args.out.mkdir(parents=True)
            return launch_clipboard_worker(args)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            print(f"FAIL  {error}", file=sys.stderr)
            return 1
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "status": "failed"}
    try:
        check_desktop()
        isolated = IsolatedWheel()
        if args.hosted_clipboard:
            require_hosted_candidate(args.exe)
        with (tempfile.TemporaryDirectory(prefix="astra-video-link-", ignore_cleanup_errors=True) as temp,
              loopback_fixture() as fixture):
            # An unexpected launch cannot find a WebRust2 bundle beside this exact executable copy.
            root = Path(temp)
            executable = root / "astra.exe"
            shutil.copyfile(args.exe, executable)
            with executable.open("rb") as staged:
                if hashlib.file_digest(staged, "sha256").hexdigest() != report["sha256"]:
                    raise SmokeFailure("The staged candidate differs from the supplied executable")
            fixture.RequestHandlerClass = VideoFixture
            env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                "--disable-background-networking "
                f"--proxy-server=http://127.0.0.1:{fixture.server_port} --proxy-bypass-list=127.0.0.1"
            )
            if args.clipboard_worker:
                from address_ops_live import StationBrowser

                launch_args = ()
                if args.hosted_clipboard:
                    # Let Astra initialize WebView2 with a pending document on the non-input desktop.
                    launch_args = (f"http://127.0.0.1:{fixture.server_port}{HOSTED_LINK_PATH}",)
                browser = StationBrowser(
                    isolated.native(), executable, root / "profile", env, isolated,
                    hosted=args.hosted_clipboard, launch_args=launch_args,
                )
            else:
                with patch.dict(os.environ, env, clear=True):
                    browser = Browser(isolated.native(), executable, root / "profile", args.out, restore=False)
            try:
                selected_check = HostedLinkCheck if args.hosted_clipboard else check_class
                check = selected_check(browser, isolated, fixture)
                if args.reddit:
                    check.run_reddit(report)
                else:
                    check.run(report, args.clipboard_worker)
            finally:
                if args.clipboard_worker:
                    browser.cleanup()
                else:
                    close(browser)
                report["blocked_external_connects"] = fixture.beacons("blocked_connects")
        report["status"] = "passed"
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
