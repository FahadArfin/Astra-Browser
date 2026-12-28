"""Exercise Astra permission denial and protocol cancellation in a disposable profile.

Run on the isolated desktop:

    python -B tests/isolated_checks.py --exe target/release/astra.exe --out out/permissions-live --seconds 60 permissions_live

On GitHub-hosted Windows, --hosted-foreground tests the notification prompt
with foreground ownership, a disposable profile, and loopback traffic.
"""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import time
from unittest.mock import patch
import winreg

from features import FeatureRun, GW_OWNER, powershell
from isolated_checks import check_desktop
from msaa_live import ROLE_PAGE_TAB, ROLE_PUSH_BUTTON, require
from origin_live import client_for
from smoke import Browser, FixtureHandler, SmokeFailure, WM_GETTEXT, bind, loopback_fixture, win_error
from tabflows import mouse_coordinates
from wheel_live import IsolatedWheel, close
from wizard import TDM_CLICK_BUTTON, disposable_workspace


TITLE = "Astra local permission fixture"
BLOCKED_PROTOCOLS = ("Blocked external app launch", "Blocked unsafe navigation")
NAVIGATION_BANNER = "Astra navigation protection"
NAVIGATION_BANNER_CLASS = "AstraSiteNotification"
BANNER_TITLE_ID = 101
GWL_EXSTYLE = -20
WS_EX_NOACTIVATE = 0x08000000
DENY_BUTTONS = ("Block", "Don't allow", "Deny")
NOTIFICATION_DIALOG = "Notification permission"
NOTIFICATION_BLOCK = 100
EVENTS = {
    "protocol": {"ready", "trusted", "stayed"},
    "sharing": {"ready", "unsupported", "trusted", "denied", "unexpected"},
    "permission": {"ready", "unsupported", "trusted", "denied", "prompt", "unexpected",
                   "focused", "unfocused", "visible", "hidden"},
    "notification": {"ready", "unsupported", "trusted", "denied", "default", "unexpected",
                     "focused", "unfocused", "visible", "hidden"},
}

PAGE = """<!doctype html><meta charset="utf-8">
<title>__TITLE__</title>
<style>#probe { position:fixed; inset:12%; display:grid; place-items:center; }</style>
__CONTROL__
<script>
const mark = name => navigator.sendBeacon(location.pathname + '/' + name);
const test = '__TEST__';
const probe = document.querySelector('#probe');
addEventListener('load', async () => {
    if (!isSecureContext || location.hostname !== '127.0.0.1') return;
    if (test === 'permission') {
        try {
            const decision = await navigator.permissions.query({name:'idle-detection'});
            if (decision.state !== 'prompt' || typeof globalThis.IdleDetector?.requestPermission !== 'function') {
                mark('unsupported');
                return;
            }
        } catch {
            mark('unsupported');
            return;
        }
    }
    if (test === 'sharing' &&
        (typeof navigator.mediaDevices?.getDisplayMedia !== 'function' ||
         !(document.permissionsPolicy ?? document.featurePolicy)?.allowsFeature('display-capture'))) {
        mark('unsupported');
        return;
    }
    if (test === 'notification' &&
        (typeof globalThis.Notification?.requestPermission !== 'function' ||
         Notification.permission !== 'default')) {
        mark('unsupported');
        return;
    }
    mark('ready');
});
probe.addEventListener('click', async event => {
    if (!event.isTrusted || !navigator.userActivation?.isActive) {
        event.preventDefault();
        return;
    }
    mark('trusted');
    if (test === 'protocol') {
        setTimeout(() => mark('stayed'), 450);
        return;
    }
    probe.disabled = true;
    if (test === 'permission' || test === 'notification') {
        mark(document.hasFocus() ? 'focused' : 'unfocused');
        mark(document.hidden ? 'hidden' : 'visible');
    }
    if (test === 'permission') {
        // Only request the permission. Never create or start an IdleDetector.
        try {
            const state = await IdleDetector.requestPermission();
            mark(state === 'denied' || state === 'prompt' ? state : 'unexpected');
        } catch {
            mark('unexpected');
        }
        return;
    }
    if (test === 'notification') {
        // Only request permission. Never create or display a notification.
        try {
            const state = await Notification.requestPermission();
            mark(state === Notification.permission && (state === 'denied' || state === 'default')
                ? state : 'unexpected');
        } catch {
            mark('unexpected');
        }
        return;
    }
    try {
        const stream = await navigator.mediaDevices.getDisplayMedia({video:true, audio:false});
        for (const track of stream.getTracks()) track.stop();
        mark('unexpected');
    } catch (error) {
        mark(error.name === 'NotAllowedError' ? 'denied' : 'unexpected');
    }
});
</script>"""


def absent_protocol():
    """Find a fresh name with no Windows URL protocol association."""
    for _ in range(3):
        scheme = "astra-fixture-" + secrets.token_hex(16)
        paths = (
            (winreg.HKEY_CLASSES_ROOT, scheme),
            (winreg.HKEY_CURRENT_USER, rf"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{scheme}"),
        )

        def registered(path):
            try:
                with winreg.OpenKey(*path):
                    return True
            except FileNotFoundError:
                return False

        if not any(registered(path) for path in paths):
            return scheme
    raise SmokeFailure("Could not verify a fresh unregistered fixture protocol")


class Handler(FixtureHandler):
    def do_GET(self):
        prefix = self.server.prefix + "/"
        case = self.path.removeprefix(prefix)
        if self.path != prefix + case or case not in EVENTS:
            return self.send_error(404)
        protocol = case == "protocol"
        control = (
            f'<a id="probe" href="{self.server.scheme}:fixture">Run fixture</a>'
            if protocol else '<button id="probe">Run fixture</button>'
        )
        body = (PAGE.replace("__TITLE__", TITLE)
                .replace("__CONTROL__", control).replace("__TEST__", case).encode())
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; "
                         "style-src 'unsafe-inline'; connect-src 'self'")
        display = "(self)" if case == "sharing" else "()"
        self.send_header("Permissions-Policy", f"camera=(), microphone=(), geolocation=(), display-capture={display}")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        path, _, event = self.path.rpartition("/")
        prefix = self.server.prefix + "/"
        case = path.removeprefix(prefix)
        if (path != prefix + case or event not in EVENTS.get(case, ())
                or self.headers.get("Origin") != self.server.origin):
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[(case, event)] += 1
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        self.send_error(403)


@contextmanager
def fixture():
    with loopback_fixture() as server:
        server.RequestHandlerClass = Handler
        server.origin = f"http://127.0.0.1:{server.server_port}"
        server.prefix = "/" + secrets.token_hex(16)
        server.scheme = absent_protocol()
        yield server


def deny_idle_detection_prompt(handles, pids, baseline, port):
    hwnds = ",".join(str(hwnd) for hwnd in handles)
    process_ids = ",".join(str(pid) for pid in sorted(pids))
    previous_windows = ",".join(str(hwnd) for hwnd in sorted(baseline))
    # Use the actual native tree and invoke only a visible denial button inside
    # a provider scope that names idle detection and the exact loopback authority.
    script = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$walker = [Windows.Automation.TreeWalker]::ControlViewWalker
$scope = [Windows.Automation.TreeScope]::Descendants
$typeProperty = [Windows.Automation.AutomationElement]::ControlTypeProperty
$button = [Windows.Automation.ControlType]::Button
$buttons = [Windows.Automation.PropertyCondition]::new($typeProperty, $button)
$denyNames = @('Block', "Don't allow", 'Deny')
$origin = '(?<![a-z0-9.-])(?:http://)?127\.0\.0\.1:__PORT__(?![a-z0-9.:-])'
$hostWindows = @(__WINDOWS__)
$knownPids = @(__PIDS__)
$previous = @(__BASELINE__)
$desktop = [Windows.Automation.AutomationElement]::RootElement
$processProperty = [Windows.Automation.AutomationElement]::ProcessIdProperty
$topLevel = [Windows.Automation.TreeScope]::Children
$timer = [Diagnostics.Stopwatch]::StartNew()

do {
    $roots = @()
    foreach ($hwnd in $hostWindows) {
        try {
            $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$hwnd)
            if ($root) { $roots += $root }
        } catch [Windows.Automation.ElementNotAvailableException] {}
    }
    # A WebView2 runtime can put the prompt in a separate HWND after the
    # browser's request callback. Rediscover only fresh windows of known PIDs.
    foreach ($knownPid in $knownPids) {
        $condition = [Windows.Automation.PropertyCondition]::new($processProperty, [int]$knownPid)
        foreach ($popup in $desktop.FindAll($topLevel, $condition)) {
            try {
                $window = $popup.Current
                if ($window.NativeWindowHandle -and -not $window.IsOffscreen -and
                    $hostWindows -notcontains $window.NativeWindowHandle -and
                    $previous -notcontains $window.NativeWindowHandle) {
                    $roots += $popup
                }
            } catch [Windows.Automation.ElementNotAvailableException] {}
        }
    }
    foreach ($root in $roots) {
        try {
            foreach ($element in $root.FindAll($scope, $buttons)) {
                $control = $element.Current
                $name = $control.Name
                if ($control.IsOffscreen -or -not $control.IsEnabled -or
                    $denyNames -notcontains ($name -replace '[’‘]', "'")) { continue }

                $group = $walker.GetParent($element)
                for ($depth = 0; $group -and $depth -lt 5; $depth++) {
                    if ($group.Current.ProcessId -ne $control.ProcessId) { break }
                    $labels = @($group.Current.Name)
                    $child = $walker.GetFirstChild($group)
                    for ($index = 0; $child -and $index -lt 20; $index++) {
                        if (-not $child.Current.IsOffscreen) { $labels += $child.Current.Name }
                        $child = $walker.GetNextSibling($child)
                    }
                    $text = ($labels | Where-Object { $_ } | Select-Object -Unique) -join " "
                    if ($text -match $origin -and $text -match '\b(idle detection|actively using (this|your) device)\b') {
                        $element.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
                        ConvertTo-Json -Compress -InputObject @{ text=$text; button=$name }
                        exit
                    }
                    if ($group.Equals($root)) { break }
                    $group = $walker.GetParent($group)
                }
            }
        } catch [Windows.Automation.ElementNotAvailableException] {}
    }
    Start-Sleep -Milliseconds 90
} while ($timer.ElapsedMilliseconds -lt 2400)
throw 'No visible idle detection prompt exposed the exact loopback authority and a denial control'
"""
    try:
        result = powershell(
            script.replace("__PORT__", str(port)).replace("__WINDOWS__", hwnds)
            .replace("__PIDS__", process_ids).replace("__BASELINE__", previous_windows)
        )
    except subprocess.CalledProcessError as error:
        raise SmokeFailure(error.stderr.strip() or "UI Automation failed to read the idle detection prompt") from error
    evidence = json.loads(result)
    require(evidence["button"].replace("’", "'").replace("‘", "'") in DENY_BUTTONS,
            "UI Automation returned an unrecognized denial control")
    return evidence


class HostedPermissionInput:
    # Use the same owner-scoped renderer hit test and HWND messages as the
    # isolated desktop. The hosted case can also activate its own Astra frame.
    child_at_screen_point = IsolatedWheel.child_at_screen_point
    target = IsolatedWheel.target

    def __init__(self):
        w = wintypes
        self.user = user = ctypes.WinDLL("user32", use_last_error=True)
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.activate = bind(user, "SetForegroundWindow", w.BOOL, w.HWND)
        self.client_rect = bind(user, "GetClientRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT))
        self.to_screen = bind(user, "ClientToScreen", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.to_client = bind(user, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.child_at = bind(user, "ChildWindowFromPointEx", w.HWND, w.HWND, w.POINT, w.UINT)

    def window_thread(self, browser, window):
        thread = browser.native.window_pid(window, None)
        if not thread:
            raise win_error("GetWindowThreadProcessId")
        return thread


class PermissionRun(FeatureRun):
    def __init__(self, args, server, profile):
        super().__init__(args, server, profile)
        self.input = HostedPermissionInput() if args.hosted_foreground else IsolatedWheel()
        if not args.hosted_foreground:
            self.native = self.input.native()
        self.get_item = bind(self.input.user, "GetDlgItem", wintypes.HWND, wintypes.HWND, ctypes.c_int)
        self.url = ""

    def event(self, case, key):
        return self.fixture.beacons((case, key))

    def load(self, case):
        self.url = self.fixture.origin + self.fixture.prefix + "/" + case
        self.browser.navigate(self.frame, self.url)
        self.wait(f"the loopback {case} document", lambda: (
            (self.event(case, "ready") or self.event(case, "unsupported"))
            and self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url)
        ))
        return bool(self.event(case, "ready"))

    def click(self, case):
        target, point = self.wait("owned WebView2 render HWND", lambda: self.input.target(self.browser, self.frame))
        self.input.window_thread(self.browser, target)
        require(self.input.to_client(target, ctypes.byref(point)), "Could not locate the fixture control")
        pids = {self.browser.process.pid, self.native.pid(target)} - {None}
        before = set(self.windows())
        before.update(self.related_windows(pids))
        position = mouse_coordinates((point.x, point.y))
        if self.args.hosted_foreground:
            self.browser.require_owned(self.frame)
            require(self.input.foreground() == self.frame, "The disposable Astra frame lost foreground before activation")
        for message, flags in ((0x0200, 0), (0x0201, 1), (0x0202, 0)):
            if not self.native.post_message(target, message, flags, position):
                raise win_error("PostMessageW(WebView2 fixture click)")
        self.wait(f"a trusted user activation on the {case} fixture", lambda: self.event(case, "trusted") == 1)
        return target, pids, before

    def related_windows(self, pids):
        windows = set()

        @self.native.enumerator
        def visit(hwnd, _):
            if self.native.visible(hwnd) and self.native.pid(hwnd) in pids:
                windows.add(hwnd)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumDesktopWindows")
        return windows

    def tab_count(self):
        with client_for(self, self.frame) as client:
            return sum(client.integer(13, "accRole", item) == ROLE_PAGE_TAB for item in client.children())

    def assert_same_tab(self):
        require(self.browser.frames() == [self.frame] and self.tab_count() == 1
                and self.browser.state(self.frame)[1] == self.url,
                "The originating loopback tab or its address changed")

    def control_text(self, control):
        buffer = ctypes.create_unicode_buffer(1024)
        self.browser.send(control, WM_GETTEXT, len(buffer), buffer)
        return buffer.value

    def protocol(self):
        require(self.load("protocol"), "The protocol page did not load")
        _, pids, before = self.click("protocol")

        banner = self.wait("Astra's native navigation protection banner", lambda: next((
            hwnd for hwnd in self.windows() if hwnd not in before and self.title(hwnd) == NAVIGATION_BANNER
        ), None))
        require(self.class_name(banner) == NAVIGATION_BANNER_CLASS and self.get_window(banner, GW_OWNER) == self.frame,
                "The navigation protection banner did not belong to the disposable Astra frame")
        self.input.window_thread(self.browser, banner)
        try:
            style = bind(self.input.user, "GetWindowLongW", wintypes.LONG, wintypes.HWND, ctypes.c_int)
            require(style(banner, GWL_EXSTYLE) & WS_EX_NOACTIVATE, "The navigation protection banner can activate")
            label = self.get_item(banner, BANNER_TITLE_ID)
            require(label and self.native.visible(label) and self.class_name(label) == "Static",
                    "The navigation protection banner did not expose a visible reason")
            status = self.control_text(label)
            require(status in BLOCKED_PROTOCOLS, f"Unexpected navigation protection reason: {status!r}")
            self.wait("the original protocol document to retain execution",
                      lambda: self.event("protocol", "stayed") == 1)
            self.assert_same_tab()
            require(self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url),
                    "The protocol cancellation changed the original tab title")
            require(self.related_windows(pids) - before == {banner},
                    "The protocol opened another related native window")
        finally:
            if banner in self.windows():
                self.close_dialog(banner)
        return {
            "status": "passed",
            "origin": self.fixture.origin,
            "native_notice": status,
            "native_banner": NAVIGATION_BANNER,
            "nonactivating": True,
            "protocol_was_unregistered": True,
            "original_document_retained": True,
            "external_scheme_hook_observed": status == BLOCKED_PROTOCOLS[0],
        }

    def dialog(self, title):
        dialog = super().dialog(title)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                f"{title!r} did not belong to the isolated Astra frame")
        return dialog

    def site_permissions(self):
        with client_for(self, self.frame) as client:
            cue = client.find(client.children(), "HTTP is unencrypted.", ROLE_PUSH_BUTTON, prefix=True)
            require(client.name(cue).splitlines()[1:] == [self.fixture.origin], "Wrong site permissions origin")
            client.invoke(cue)
        self.select_row(self.dialog("Site information"), "Site permissions")
        return self.dialog(f"Site permissions · {self.fixture.origin}")

    def sharing(self):
        if not self.load("sharing"):
            return {"status": "skipped", "reason": "Page could not establish display-capture API and policy support"}
        preferences = self.site_permissions()
        _, rows = self.list_rows(preferences)
        if "Screen sharing · Unavailable" in rows:
            self.close_dialog(preferences)
            return {"status": "skipped", "reason": "The native runtime exposed no screen sharing control"}
        require("Screen sharing · Ask" in rows, "The disposable profile did not start at Ask")
        self.select_row(preferences, "Screen sharing · Ask")
        change = self.dialog("Screen sharing permission")
        self.select_row(change, f"Block · {self.fixture.origin}")
        self.wait("screen sharing picker to close", lambda: change not in self.windows())
        preferences = self.site_permissions()
        require("Screen sharing · Block" in self.list_rows(preferences)[1],
                "The native site preferences did not confirm Block")
        self.close_dialog(preferences)

        _, pids, before = self.click("sharing")

        def rejected():
            require(not self.event("sharing", "unexpected"), "Display capture did not reject with NotAllowedError")
            require(not (self.related_windows(pids) - before), "A native window appeared after the blocked request")
            return self.event("sharing", "denied") == 1

        self.wait("the blocked getDisplayMedia rejection", rejected)
        self.assert_same_tab()
        return {"status": "passed", "origin": self.fixture.origin,
                "native_setting": "Block", "web_outcome": "NotAllowedError"}

    def idle_detection(self):
        require(self.load("permission"), "Idle detection did not start in its default permission state")
        target, pids, before = self.click("permission")
        deadline = time.monotonic() + 0.45
        popups = set()
        while not popups and time.monotonic() < deadline:
            popups = self.related_windows(pids) - before
            if not popups:
                time.sleep(0.045)
        early = [state for state in ("prompt", "denied", "unexpected") if self.event("permission", state)]
        context = [flag for flag in ("focused", "unfocused", "visible", "hidden") if self.event("permission", flag)]
        require(not early, f"The idle detection request settled before the native decision: {early}; page {context}")
        windows = [*sorted(popups), target, self.frame]
        for hwnd in windows:
            self.input.window_thread(self.browser, hwnd)
        prompt = deny_idle_detection_prompt(windows, pids, before, self.fixture.server_port)

        def decision():
            require(not self.event("permission", "unexpected"), "Idle detection permission unexpectedly became granted")
            return next((state for state in ("denied", "prompt") if self.event("permission", state) == 1), None)

        state = self.wait("the idle detection permission decision from the loopback page", decision)
        require(state == "denied", f"Blocking idle detection returned {state!r}")
        self.assert_same_tab()
        return {"status": "passed", "origin": self.fixture.origin, "native_prompt": prompt,
                "permission": "idle-detection", "web_outcome": state}

    def notification_permission(self, evidence):
        case = "notification"
        require(self.load(case), "Notifications did not start in their default permission state")
        evidence["initial_web_permission"] = "default"
        foreground = bind(self.input.user, "GetForegroundWindow", wintypes.HWND)
        if self.args.hosted_foreground:
            self.browser.require_owned(self.frame)
            if foreground() != self.frame:
                self.input.activate(self.frame)
            self.wait("the disposable Astra frame to become foreground", lambda: foreground() == self.frame)
        before_foreground = foreground() == self.frame
        if not self.args.hosted_foreground:
            require(not before_foreground, "The isolated Astra frame unexpectedly held foreground ownership")
        evidence["owner_foreground_before_activation"] = before_foreground
        _, pids, before = self.click(case)
        evidence["trusted_activation"] = True
        evidence["page_context"] = [
            flag for flag in ("focused", "unfocused", "visible", "hidden") if self.event(case, flag)
        ]

        if not self.args.hosted_foreground:
            def background_decision():
                require(foreground() != self.frame, "The isolated Astra frame gained foreground ownership")
                require(not (self.related_windows(pids) - before),
                        "A native window appeared for the background notification request")
                require(not self.event(case, "unexpected"), "The background request returned an unexpected decision")
                return next((state for state in ("default", "denied") if self.event(case, state) == 1), None)

            evidence["web_outcome"] = self.wait("the safe background notification decision", background_decision)
            self.assert_same_tab()
            background_decision()
            evidence["native_prompt_observed"] = False
            return

        def find_prompt():
            early = [state for state in ("default", "denied", "unexpected") if self.event(case, state)]
            if early:
                evidence["web_outcome_before_prompt"] = early
                raise SmokeFailure("The notification request settled before an Astra decision")
            return next((hwnd for hwnd in self.windows()
                         if hwnd not in before and self.title(hwnd) == NOTIFICATION_DIALOG), None)

        dialog = self.wait("Astra's notification permission prompt", find_prompt)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                "The notification prompt did not belong to the isolated Astra frame")
        self.input.window_thread(self.browser, dialog)

        controls = []

        @self.native.enumerator
        def visit(control, _):
            if self.browser.owns(control) and self.native.visible(control):
                controls.append(control)
            return True

        enum_children = bind(self.input.user, "EnumChildWindows", wintypes.BOOL, wintypes.HWND,
                             self.native.enumerator, wintypes.LPARAM)
        enum_children(dialog, visit, 0)
        labels = [self.control_text(control) for control in controls if self.class_name(control) == "Static"]
        block = self.get_item(dialog, NOTIFICATION_BLOCK)
        native_block = block and self.native.visible(block) and self.control_text(block) == "Block"
        if self.fixture.origin not in labels or not native_block:
            # The themed TaskDialog can use DirectUI children with zero Win32
            # IDs. Inspect only the verified process and exact native dialog.
            self.browser.require_owned(dialog)
            script = """
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__DIALOG__)
if ($root.Current.ProcessId -ne __OWNER__ -or $root.Current.Name -ne "Notification permission") {
    throw "The notification owner or title changed."
}
$all = $root.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
$result = @(foreach ($item in $all) {
    $node = $item.Current
    if ($node.ProcessId -eq __OWNER__ -and !$node.IsOffscreen -and $node.Name) {
        @{id=$node.AutomationId; text=$node.Name; enabled=$node.IsEnabled; role=$node.ControlType.ProgrammaticName}
    }
})
ConvertTo-Json -InputObject $result -Compress
"""
            entries = json.loads(powershell(script.replace("__DIALOG__", str(dialog))
                                             .replace("__OWNER__", str(self.browser.process.pid))))
            self.browser.require_owned(dialog)
            labels.extend(item["text"] for item in entries)
            matches = [item for item in entries if item["role"] == "ControlType.Button"
                       and item["enabled"] and item["text"].replace("&", "") == "Block"
                       and item["id"] in ("100", "Button_100", "CommandLink_100")]
            native_block = native_block or len(matches) == 1
        require(self.fixture.origin in labels, "The native notification prompt did not name the exact loopback origin")
        require(native_block, "The notification prompt did not expose its Block button")
        require(find_prompt() == dialog, "The notification prompt changed before the Block decision")
        self.browser.post(dialog, TDM_CLICK_BUTTON, NOTIFICATION_BLOCK)
        evidence["native_prompt"] = {"title": NOTIFICATION_DIALOG, "origin": self.fixture.origin, "button": "Block"}

        def decision():
            require(not (self.event(case, "default") or self.event(case, "unexpected")),
                    "Blocking notifications did not return a matching denied permission state")
            return self.event(case, "denied") == 1

        self.wait("the denied notification permission from the loopback page", decision)
        evidence["web_outcome"] = "denied"
        self.assert_same_tab()
        permissions = self.site_permissions()
        require("Notifications · Block" in self.list_rows(permissions)[1],
                "Site permissions did not confirm the saved notification Block")
        self.close_dialog(permissions)
        evidence["saved_site_permission"] = "Block"

    def notification_check(self):
        notification = {"origin": self.fixture.origin, "mode": (
            "hosted-foreground" if self.args.hosted_foreground else "background_guard"
        )}
        try:
            self.notification_permission(notification)
        except (OSError, SmokeFailure, subprocess.SubprocessError, ValueError) as error:
            notification.update(status="failed", reason=str(error))
            self.dismiss_dialogs()
        else:
            notification["status"] = "passed"
        return notification

    def permission(self):
        idle = self.idle_detection()
        guard = self.notification_check()
        return {"status": guard["status"], "idle_detection": idle, "background_guard": guard}

    def run(self, checks):
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server=http://127.0.0.1:{self.fixture.server_port}"
        )
        with patch.dict(os.environ, env, clear=True):
            self.browser = Browser(self.native, self.args.exe, self.profile, self.args.out, restore=False)
        try:
            self.frame = self.wait("disposable Astra frame", self.first_frame)
            self.input.window_thread(self.browser, self.frame)
            if self.args.hosted_foreground:
                notification = self.notification_check()
                checks["ASTRA-0609"] = {"status": notification["status"], "notification": notification}
                return
            for requirement, exercise in (
                ("ASTRA-0618", self.protocol), ("ASTRA-0612", self.sharing), ("ASTRA-0609", self.permission),
            ):
                try:
                    checks[requirement] = exercise()
                except (OSError, SmokeFailure, subprocess.SubprocessError, ValueError) as error:
                    checks[requirement] = {"status": "failed", "reason": str(error)}
                    self.dismiss_dialogs()
                if requirement == "ASTRA-0612" and checks[requirement]["status"] == "failed":
                    # A picker regression must never receive further input.
                    checks["ASTRA-0609"] = {"status": "skipped", "reason": "Sharing probe failed safely"}
                    break
        finally:
            if self.args.hosted_foreground:
                self.browser.cleanup()
            else:
                close(self.browser)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--hosted-foreground", action="store_true",
                        help="Test notifications on a dedicated GitHub-hosted Windows runner")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    if args.hosted_foreground:
        expected = {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted", "RUNNER_OS": "Windows"}
        if any(os.environ.get(key) != value for key, value in expected.items()):
            parser.error("--hosted-foreground requires a GitHub-hosted Windows runner")
    else:
        check_desktop()
    args.timeout = 8 if args.hosted_foreground else 4
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {}}

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with disposable_workspace() as root, fixture() as server:
            PermissionRun(args, server, root / "profile").run(report["checks"])
        report["status"] = ("failed" if any(row["status"] == "failed" for row in report["checks"].values())
                            else "passed")
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported, ValueError) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
