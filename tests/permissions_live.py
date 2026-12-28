"""Exercise Astra permission denial and protocol cancellation in a disposable profile.

Run on the isolated desktop:

    python -B tests/isolated_checks.py --exe target/release/astra.exe --out out/permissions-live --seconds 60 permissions_live

The permissions_origin_live case checks two same-host loopback origins in
one disposable profile, including a read-only query after the first Block.

On GitHub-hosted Windows, --hosted-foreground verifies native Block and Allow
choices at separate loopback origins, then reads them back after an Astra
restart in the same disposable profile.
The --hosted-protocol case checks unregistered protocol cancellation.
"""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time
from unittest.mock import patch
from urllib.parse import urlsplit
import winreg

from features import FeatureRun, GW_OWNER, powershell
from isolated_checks import check_desktop
from msaa_live import ROLE_PAGE_TAB, ROLE_PUSH_BUTTON, require
from origin_live import client_for
from smoke import Browser, FixtureHandler, SmokeFailure, WM_CLOSE, WM_GETTEXT, bind, loopback_fixture, win_error
from tabflows import mouse_coordinates
from wheel_live import IsolatedWheel, close
from wizard import BM_CLICK, TDM_CLICK_BUTTON, disposable_workspace


TITLE = "Astra local permission fixture"
BLOCKED_PROTOCOLS = ("Blocked external app launch", "Blocked unsafe navigation")
NAVIGATION_BANNER = "Astra navigation protection"
NAVIGATION_BANNER_CLASS = "AstraSiteNotification"
BANNER_TITLE_ID = 101
GWL_EXSTYLE = -20
WS_EX_NOACTIVATE = 0x08000000
DENY_BUTTONS = ("Block", "Don't allow", "Deny")
NOTIFICATION_DIALOG = "Notification permission"
NOTIFICATION_CHOICES = {"Block": (100, "denied"), "Allow": (101, "granted")}
NOTIFICATION_STATES = ("default", "denied", "granted")
EVENTS = {
    "protocol": {"ready", "trusted", "stayed"},
    "sharing": {"ready", "unsupported", "trusted", "denied", "unexpected"},
    "permission": {"ready", "unsupported", "trusted", "denied", "prompt", "unexpected",
                   "focused", "unfocused", "visible", "hidden"},
    "notification": {"ready", "unsupported", "insecure", "trusted", "unexpected",
                     "focused", "unfocused", "visible", "hidden", *NOTIFICATION_STATES},
    "notification-readback": {"unexpected", *NOTIFICATION_STATES},
    "notification-restarted": {"unexpected", *NOTIFICATION_STATES},
    "permission-readback": {"denied", "prompt", "unexpected"},
}

PAGE = """<!doctype html><meta charset="utf-8">
<title>__TITLE__</title>
<style>#probe { position:fixed; inset:12%; display:grid; place-items:center; }</style>
__CONTROL__
<script>
const mark = name => fetch(location.pathname + '/' + name, {
    method: 'POST', mode: 'same-origin', credentials: 'omit', cache: 'no-store', keepalive: true,
}).catch(() => {});
const test = '__TEST__';
const notificationStates = ['default', 'denied', 'granted'];
const probe = document.querySelector('#probe');
addEventListener('load', async () => {
    if (location.hostname !== '127.0.0.1') return;
    if (!isSecureContext) {
        if (test === 'notification') mark('insecure');
        return;
    }
    if (test === 'notification-readback' || test === 'notification-restarted') {
        const state = globalThis.Notification?.permission;
        mark(notificationStates.includes(state) ? state : 'unexpected');
        return;
    }
    if (test === 'permission' || test === 'permission-readback') {
        try {
            const decision = await navigator.permissions.query({name:'idle-detection'});
            if (test === 'permission-readback') {
                mark(['denied', 'prompt'].includes(decision.state) ? decision.state : 'unexpected');
                return;
            }
            if (decision.state !== 'prompt' || typeof globalThis.IdleDetector?.requestPermission !== 'function') {
                mark('unsupported');
                return;
            }
        } catch {
            mark(test === 'permission-readback' ? 'unexpected' : 'unsupported');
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
    // A load event can precede the first painted, clickable frame on a cold
    // desktop. Keep the user-activation assertion and wait for actual layout.
    if (probe) {
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        const box = probe.getBoundingClientRect();
        if (!box.width || !box.height) return;
    }
    mark('ready');
});
probe?.addEventListener('click', async event => {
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
            mark(state === Notification.permission && notificationStates.includes(state)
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


def protocol_unregistered(scheme):
    paths = (
        (winreg.HKEY_CLASSES_ROOT, scheme),
        (winreg.HKEY_CURRENT_USER, rf"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{scheme}"),
    )
    for root, path in paths:
        for view in (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY):
            try:
                with winreg.OpenKey(root, path, 0, winreg.KEY_READ | view):
                    return False
            except FileNotFoundError:
                continue
    return True


def absent_protocol():
    """Find a fresh name with no Windows URL protocol association."""
    for _ in range(3):
        scheme = "astra-fixture-" + secrets.token_hex(16)
        if protocol_unregistered(scheme):
            return scheme
    raise SmokeFailure("Could not verify a fresh unregistered fixture protocol")


class Handler(FixtureHandler):
    def fixture_path(self):
        # Accept origin-form requests or exact loopback absolute-form proxy
        # requests. Never forward or serve an unrelated host or arbitrary path.
        try:
            target = urlsplit(self.path)
        except ValueError:
            return ""
        if (self.headers.get("Host") != self.server.authority or target.query or target.fragment
                or ((target.scheme or target.netloc)
                    and (target.scheme, target.netloc) != ("http", self.server.authority))):
            return ""
        return target.path

    def do_GET(self):
        prefix = self.server.prefix + "/"
        path = self.fixture_path()
        case = path.removeprefix(prefix)
        if path != prefix + case or case not in EVENTS:
            return self.send_error(404)
        if case == "protocol":
            control = f'<a id="probe" href="{self.server.scheme}:fixture">Run fixture</a>'
        elif case in ("notification-readback", "notification-restarted", "permission-readback"):
            control = ""
        else:
            control = '<button id="probe">Run fixture</button>'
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
        with self.server.lock:
            self.server.ready[(case, "document_get")] += 1

    def do_POST(self):
        path, _, event = self.fixture_path().rpartition("/")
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
        server.authority = f"127.0.0.1:{server.server_port}"
        server.origin = f"http://{server.authority}"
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

    def case_url(self, case):
        return f"{self.fixture.origin}{self.fixture.prefix}/{case}"

    def load(self, case):
        self.url = self.case_url(case)
        self.browser.navigate(self.frame, self.url)
        return self.wait_for_fixture(case)

    def wait_for_fixture(self, case):
        def fixture_loaded():
            require(not self.event(case, "insecure"), "The loopback page did not have a secure context")
            return (self.event(case, "document_get")
                    and (self.event(case, "ready") or self.event(case, "unsupported"))
                    and self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url))

        try:
            self.wait(f"the loopback {case} document", fixture_loaded)
        except SmokeFailure:
            if self.args.hosted_foreground:
                title, url = self.browser.state(self.frame)
                print(f"Owned {case} fixture GET={self.event(case, 'document_get')} "
                      f"ready={self.event(case, 'ready')} title={title == TITLE + ' — Astra'} "
                      f"address={url == self.url}", flush=True)
            raise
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
        case = "protocol"
        require(self.load(case), "The protocol page did not load")
        require(protocol_unregistered(self.fixture.scheme), "The fixture protocol acquired an association")
        require(self.event(case, "ready") == 1 and not self.event(case, "trusted") and not self.event(case, "stayed"),
                "The fixture reported an unexpected document or activation before the click")
        self.assert_same_tab()
        if self.args.hosted_foreground:
            self.browser.require_owned(self.frame)
            if self.input.foreground() != self.frame:
                self.input.activate(self.frame)
            self.wait("the disposable Astra frame to become foreground", lambda: self.input.foreground() == self.frame)
        target, pids, before = self.click(case)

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
                      lambda: self.event(case, "stayed") == 1)
            self.assert_same_tab()
            require(self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url),
                    "The protocol cancellation changed the original tab title")
            require(self.related_windows(pids) - before == {banner},
                    "The protocol opened another related native window")
            if self.args.hosted_foreground:
                require(self.input.foreground() == self.frame, "The protocol warning took focus from Astra")
        finally:
            if banner in self.windows():
                self.close_dialog(banner)
        evidence = {
            "status": "passed",
            "origin": self.fixture.origin,
            "native_notice": status,
            "native_banner": NAVIGATION_BANNER,
            "nonactivating": True,
            "protocol_was_unregistered": True,
            "original_document_retained": True,
            "external_scheme_hook_observed": status == BLOCKED_PROTOCOLS[0],
        }
        if self.args.hosted_foreground:
            self.assert_same_tab()
            current = self.input.target(self.browser, self.frame)
            require(current and current[0] == target, "The original WebView renderer changed after cancellation")
            require(self.input.foreground() == self.frame, "The source frame lost focus after the warning closed")
            require(not (self.related_windows(pids) - before), "A related native window remained after cancellation")
            require(self.event(case, "ready") == self.event(case, "trusted") == self.event(case, "stayed") == 1,
                    "The fixture reloaded or did not retain its original trusted click")
            require(protocol_unregistered(self.fixture.scheme), "The fixture protocol acquired an association")
            evidence.update(mode="hosted-unregistered-protocol", native_banner_owned=True,
                            source_kept_foreground=True, original_renderer_retained=True,
                            trusted_activation=True, extra_related_windows=0)
        return evidence

    def dialog(self, title):
        dialog = super().dialog(title)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                f"{title!r} did not belong to the isolated Astra frame")
        return dialog

    def site_permissions(self):
        with client_for(self, self.frame) as client:
            cue = client.find(client.children(), "Site information", ROLE_PUSH_BUTTON)
            require(client.string(12, "accDescription", cue).splitlines() == [
                "HTTP is unencrypted. Avoid entering passwords or payment details.", self.fixture.origin
            ], "Wrong site permissions origin")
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
                "permission": "idle-detection", "initial_web_permission": "prompt",
                "trusted_activation": True, "web_outcome": state}

    def foreground_notification_frame(self):
        def is_foreground():
            self.browser.require_owned(self.frame)
            if self.input.foreground() != self.frame:
                self.input.activate(self.frame)
            return self.input.foreground() == self.frame

        self.wait("the disposable Astra frame to become foreground", is_foreground)

    def notification_navigation_complete(self):
        with client_for(self, self.frame) as client:
            return any(client.integer(13, "accRole", control) == ROLE_PUSH_BUTTON
                       and client.name(control) == "Reload"
                       for control in client.children())

    def notification_permission(self, evidence, *, choice, launch_document):
        case = "notification"
        if launch_document:
            ready = self.wait_for_fixture(case)
        else:
            ready = self.load(case)
        require(ready, "Notifications did not start in their default permission state")
        evidence["initial_web_permission"] = "default"
        foreground = bind(self.input.user, "GetForegroundWindow", wintypes.HWND)
        if self.args.hosted_foreground:
            # NotificationPermission requires a committed document. The page's
            # load beacon can precede the host's NavigationCompleted event.
            self.wait("the notification fixture navigation to complete", self.notification_navigation_complete)
            self.foreground_notification_frame()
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
                require(not (self.event(case, "granted") or self.event(case, "unexpected")),
                        "The background notification request returned an unexpected decision")
                return next((state for state in ("default", "denied") if self.event(case, state) == 1), None)

            evidence["web_outcome"] = self.wait("the safe background notification decision", background_decision)
            self.assert_same_tab()
            background_decision()
            evidence["native_prompt_observed"] = False
            return

        button_id, expected = NOTIFICATION_CHOICES[choice]

        def find_prompt():
            early = [state for state in (*NOTIFICATION_STATES, "unexpected") if self.event(case, state)]
            if early:
                evidence["web_outcome_before_prompt"] = early
                raise SmokeFailure("The notification request settled before an Astra decision")
            return next((hwnd for hwnd in self.windows()
                         if hwnd not in before and self.title(hwnd) == NOTIFICATION_DIALOG), None)

        dialog = self.wait("Astra's notification permission prompt", find_prompt)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                "The notification prompt did not belong to the disposable Astra frame")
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
        labels = []
        native_buttons = []
        matching_buttons = []
        enabled = bind(self.input.user, "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)
        for control in controls:
            name = self.class_name(control)
            if name == "Static":
                labels.append(self.control_text(control))
            elif name == "Button":
                caption = self.control_text(control).replace("&", "")
                is_enabled = bool(enabled(control))
                native_buttons.append({"text": caption, "enabled": is_enabled})
                if is_enabled and caption == choice:
                    matching_buttons.append(control)
        require(len(matching_buttons) <= 1, f"The notification prompt exposed duplicate {choice} buttons")
        origin_seen = self.fixture.origin in labels
        button = matching_buttons[0] if matching_buttons else None
        button_seen = button is not None
        action = "native-button-caption"
        evidence["notification_prompt_controls"] = {
            "origin_seen": origin_seen, "native_buttons": native_buttons, "uia_buttons": [],
        }
        if not origin_seen or not button_seen:
            # The themed TaskDialog can present controls without stable HWNDs
            # or automation IDs. Use UIA only to observe the visible dialog.
            script = """
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__DIALOG__)
if ($root.Current.ProcessId -ne __OWNER__) {
    throw "The notification dialog's owning process changed."
}
# Read the owned dialog in one UIA request. Fetching each property over
# a separate process boundary can outlast the Windows runner deadline.
$cache = [Windows.Automation.CacheRequest]::new()
foreach ($property in @(
    [Windows.Automation.AutomationElement]::ProcessIdProperty,
    [Windows.Automation.AutomationElement]::AutomationIdProperty,
    [Windows.Automation.AutomationElement]::NameProperty,
    [Windows.Automation.AutomationElement]::IsEnabledProperty,
    [Windows.Automation.AutomationElement]::IsOffscreenProperty,
    [Windows.Automation.AutomationElement]::ControlTypeProperty
)) { $cache.Add($property) }
$active = $cache.Activate()
try {
    $all = $root.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
} finally {
    $active.Dispose()
}
$result = @(foreach ($item in $all) {
    $node = $item.Cached
    if ($node.ProcessId -eq __OWNER__ -and $node.Name) {
        @{id=$node.AutomationId; text=$node.Name; enabled=$node.IsEnabled;
          offscreen=$node.IsOffscreen; role=$node.ControlType.ProgrammaticName}
    }
})
ConvertTo-Json -InputObject $result -Compress
"""
            try:
                entries = json.loads(powershell(script.replace("__DIALOG__", str(dialog))
                                                 .replace("__OWNER__", str(self.browser.process.pid))))
            except subprocess.TimeoutExpired as error:
                raise SmokeFailure("UI Automation timed out reading the owned notification dialog") from error
            except subprocess.CalledProcessError as error:
                raise SmokeFailure(error.stderr.strip() or "Could not inspect the owned notification dialog") from error
            origin_seen = origin_seen or any(item["text"] == self.fixture.origin and not item["offscreen"]
                                             for item in entries)
            buttons = [item for item in entries if item["role"] == "ControlType.Button"]
            matches = [item for item in buttons if item["enabled"] and not item["offscreen"]
                       and item["text"].replace("&", "") == choice]
            evidence["notification_prompt_controls"].update(origin_seen=origin_seen, uia_buttons=buttons)
            button_seen = button_seen or len(matches) == 1

        require(origin_seen, "The native notification prompt did not name the exact loopback origin")
        require(button_seen,
                f"The notification prompt did not expose one visible, enabled {choice} button")
        require(find_prompt() == dialog and self.class_name(dialog) == "#32770"
                and self.get_window(dialog, GW_OWNER) == self.frame,
                f"The notification prompt changed before the {choice} decision")
        if button is not None:
            is_child = bind(self.input.user, "IsChild", wintypes.BOOL, wintypes.HWND, wintypes.HWND)
            require(self.browser.owns(button) and is_child(dialog, button) and self.native.visible(button)
                    and enabled(button) and self.control_text(button).replace("&", "") == choice,
                    f"The observed {choice} button changed before activation")
            self.browser.post(button, BM_CLICK)
        else:
            # TaskDialog's command IDs are independent of its child HWNDs.
            # A matching visible UIA button is required before using the command ID.
            self.browser.post(dialog, TDM_CLICK_BUTTON, button_id)
            action = "ui-automation-assisted-button-id"
        evidence["native_prompt_action"] = action
        evidence["native_prompt"] = {"title": NOTIFICATION_DIALOG, "origin": self.fixture.origin, "button": choice}

        self.wait(f"the {expected} notification outcome from the loopback page",
                  lambda: self.notification_state(case, expected))
        evidence["web_outcome"] = expected
        self.assert_same_tab()
        permissions = self.site_permissions()
        require(f"Notifications · {choice}" in self.list_rows(permissions)[1],
                f"Site permissions did not confirm the saved notification {choice}")
        self.close_dialog(permissions)
        evidence["saved_site_permission"] = choice
        evidence["fresh_document_permission"] = self.notification_readback("notification-readback", expected)

    def notification_state(self, case, expected):
        outcomes = [state for state in (*NOTIFICATION_STATES, "unexpected") if self.event(case, state)]
        require(not outcomes or outcomes == [expected],
                f"The {case} document returned {outcomes!r}, expected {expected!r}")
        return self.event(case, expected) == 1

    def notification_readback(self, case, expected, *, launch_document=False):
        # These pages only read Notification.permission through a new document.
        if not launch_document:
            self.url = self.case_url(case)
            self.browser.navigate(self.frame, self.url)
        self.wait(f"the saved {expected} notification permission in {case}",
                  lambda: (self.event(case, "document_get") and self.notification_state(case, expected)
                           and self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url)))
        self.assert_same_tab()
        return expected

    def notification_check(self, *, choice=None, launch_document=False):
        notification = {"origin": self.fixture.origin, "mode": (
            "hosted-foreground" if self.args.hosted_foreground else "background_guard"
        )}
        try:
            self.notification_permission(notification, choice=choice, launch_document=launch_document)
        except (OSError, SmokeFailure, subprocess.SubprocessError, ValueError) as error:
            notification.update(status="failed", reason=str(error))
            self.dismiss_dialogs()
        else:
            notification["status"] = "passed"
        finally:
            notification["fixture_document"] = {
                key: self.event("notification", key)
                for key in ("document_get", "ready", "unsupported", "insecure")
            }
        return notification

    def permission(self):
        idle = self.idle_detection()
        guard = self.notification_check()
        return {"status": guard["status"], "idle_detection": idle, "background_guard": guard}

    def idle_detection_origin_scope(self, evidence):
        first = self.fixture
        with fixture() as other:
            require(first.origin != other.origin, "Expected distinct loopback origins")
            evidence["first_prompt"] = self.idle_detection()

            case = "permission-readback"
            self.url = f"{first.origin}{first.prefix}/{case}"
            self.browser.navigate(self.frame, self.url)

            def first_origin_blocked():
                require(not (self.event(case, "prompt") or self.event(case, "unexpected")),
                        "A fresh first-origin document did not retain the idle detection Block")
                return (self.event(case, "denied") == 1
                        and self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url))

            self.wait("denied idle detection in a fresh first-origin document", first_origin_blocked)
            self.assert_same_tab()
            evidence["first_origin_fresh_document"] = "denied"

            self.fixture = other
            try:
                # idle_detection() establishes that the new origin starts at Ask,
                # and then requires its own native prompt and explicit Block.
                evidence["second_prompt"] = self.idle_detection()
            finally:
                self.fixture = first

    def launch_browser(self, *, case=None, output=None):
        # Supplying the owned startup URL avoids sending address input while
        # the native frame and its first WebView2 controller are still starting.
        launch_args = ()
        if case is not None:
            self.url = self.case_url(case)
            launch_args = (self.url,)
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server=http://127.0.0.1:{self.fixture.server_port}"
            " --proxy-bypass-list=127.0.0.1"
        )
        with patch.dict(os.environ, env, clear=True):
            self.browser = Browser(self.native, self.args.exe, self.profile, output or self.args.out,
                                   restore=False, launch_args=launch_args)

    @contextmanager
    def hosted_notification_session(self, case, *, output=None):
        self.launch_browser(case=case, output=output)
        try:
            self.frame = self.wait("disposable Astra frame", self.first_frame)
            self.input.window_thread(self.browser, self.frame)
            self.foreground_notification_frame()
            yield
        finally:
            self.browser.cleanup()

    def hosted_notifications(self, checks):
        decisions = {}
        notification = {"status": "failed", "mode": "hosted-foreground", "decisions": decisions}
        check = {"status": "failed", "notification": notification}
        checks["ASTRA-0609"] = check
        blocked = self.fixture
        with fixture() as allowed:
            require(blocked.origin != allowed.origin, "Expected distinct notification origins")
            origins = (("Block", blocked), ("Allow", allowed))
            try:
                with self.hosted_notification_session("notification"):
                    for choice, server in origins:
                        self.fixture = server
                        decision = self.notification_check(choice=choice, launch_document=server is blocked)
                        decisions[choice] = decision
                        if decision["status"] != "passed":
                            return
                    # Require a normal exit so the disposable profile has an
                    # opportunity to flush its decisions before Astra restarts.
                    self.browser.post(self.frame, WM_CLOSE)
                    require(self.browser.process.wait(timeout=8) == 0,
                            "Astra did not shut down normally after saving its notification decisions")

                self.fixture = blocked
                output = self.args.out / "restart"
                output.mkdir()
                with self.hosted_notification_session("notification-restarted", output=output):
                    for choice, server in origins:
                        self.fixture = server
                        _, expected = NOTIFICATION_CHOICES[choice]
                        decisions[choice]["restarted_document_permission"] = self.notification_readback(
                            "notification-restarted", expected, launch_document=server is blocked,
                        )
            finally:
                self.fixture = blocked
        notification["status"] = check["status"] = "passed"

    def run(self, checks):
        if self.args.hosted_foreground and not self.args.hosted_protocol:
            self.hosted_notifications(checks)
            return
        self.launch_browser()
        try:
            self.frame = self.wait("disposable Astra frame", self.first_frame)
            self.input.window_thread(self.browser, self.frame)
            if self.args.isolated_origin_scope:
                evidence = {}
                check = {"status": "failed", "idle_detection_origin_scope": evidence}
                checks["ASTRA-0609"] = check
                self.idle_detection_origin_scope(evidence)
                check["status"] = "passed"
                return
            if self.args.hosted_protocol:
                checks["ASTRA-0618"] = self.protocol()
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
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--hosted-foreground", action="store_true",
                       help="Test notifications on a dedicated GitHub-hosted Windows runner")
    modes.add_argument("--hosted-protocol", action="store_true",
                       help="Test an unregistered scheme on a dedicated GitHub-hosted Windows runner")
    modes.add_argument("--isolated-origin-scope", action="store_true",
                       help="Check idle detection Block across two origins on the isolated desktop")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    if args.hosted_protocol or args.hosted_foreground:
        expected = {
            "GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_REF": "refs/heads/main", "RUNNER_ENVIRONMENT": "github-hosted",
            "RUNNER_OS": "Windows", "RUNNER_ARCH": "X64", "ASTRA_DESKTOP_SCOPE": "foreground",
        }
        repository = os.environ.get("GITHUB_REPOSITORY", "")
        workspace = os.environ.get("GITHUB_WORKSPACE", "")
        workflow = f"{repository}/.github/workflows/windows-desktop.yml@refs/heads/main"
        if (any(os.environ.get(k) != v for k, v in expected.items()) or not repository or not workspace
                or os.environ.get("GITHUB_WORKFLOW_REF") != workflow
                or not re.fullmatch(r"[0-9]+", os.environ.get("GITHUB_RUN_ID", ""))
                or "ASTRA_DIAGNOSTIC_DESKTOP" in os.environ
                or args.exe != Path(workspace).resolve() / "candidate" / "astra.exe"):
            parser.error("Hosted permission checks require the verified candidate on a GitHub-hosted Windows runner")
        args.hosted_foreground = True
    else:
        check_desktop()
    args.timeout = 4
    if args.hosted_foreground:
        args.timeout = 8 if args.hosted_protocol else 15
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {}}
    if args.hosted_foreground and report["sha256"] != os.environ.get("ASTRA_BUILD_SHA256"):
        parser.error("The selected binary changed after download")
    args.out.mkdir(parents=True, exist_ok=not args.hosted_foreground)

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
