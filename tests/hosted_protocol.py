"""Verify WebView2's external application veto on the opt-in Windows desktop VM."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import winreg

from features import GW_OWNER
from hosted_screen_reader import Keyboard
from keyboard_nav import VK_F6, VK_TAB
from msaa_live import require
from permissions_live import (
    BANNER_TITLE_ID,
    GWL_EXSTYLE,
    NAVIGATION_BANNER,
    NAVIGATION_BANNER_CLASS,
    TITLE,
    WS_EX_NOACTIVATE,
    Handler,
    PermissionRun,
    fixture,
    protocol_unregistered,
)
from smoke import VK_CONTROL, VK_RETURN, VK_SHIFT, SmokeFailure, bind
from wizard import disposable_workspace


REPOSITORY = "FahadArfin/Astra-Browser"
WORKFLOW = f"{REPOSITORY}/.github/workflows/windows-desktop.yml@refs/heads/main"
EXTERNAL_NOTICE = "Blocked external app launch"
OBSERVATION_SECONDS = 2
BASELINE_STABLE_SECONDS = 0.45
REGISTRY_VIEWS = (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY)
INPUT_BEACONS = ("control-focus", "control-key", "control-trusted", "link-focus",
                 "link-key", "click-inactive", "click-untrusted", "trusted")
PROTOCOL_BEACONS = {"loaded", "ready", "stayed", *INPUT_BEACONS}
PROTOCOL_CHILD = """<!doctype html><meta charset="utf-8"><title>External protocol fixture</title>
<button id="control" type="button">Check keyboard input</button>
<a id="probe" href="__SCHEME__:fixture">Check inert protocol</a>
<script>
const mark = name => fetch(location.pathname + '/' + name, {
  method:'POST', mode:'same-origin', credentials:'omit', cache:'no-store', keepalive:true,
}).catch(() => {});
const control = document.querySelector('#control');
const probe = document.querySelector('#probe');
addEventListener('load', () => {
  if (!isSecureContext || parent === window || parent.location.origin !== location.origin) return;
  mark('loaded');
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (control.getBoundingClientRect().width && probe.getBoundingClientRect().width)
      mark('ready');
  }));
});

let controlActivated = false;
let linkActivated = false;
function trackEnter(element, name, activate) {
  let pressed = false;
  element.addEventListener('focus', () => mark(name + '-focus'));
  element.addEventListener('blur', () => { pressed = false; });
  element.addEventListener('keydown', event => {
    pressed = event.isTrusted && event.key === 'Enter' && !event.repeat
      && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
    if (pressed) mark(name + '-key');
  });
  element.addEventListener('auxclick', event => event.preventDefault());
  element.addEventListener('click', event => {
    const keyboardClick = pressed && event.detail === 0;
    pressed = false;
    if (!event.isTrusted || !keyboardClick || !navigator.userActivation?.isActive || !activate()) {
      event.preventDefault();
      mark(event.isTrusted ? 'click-inactive' : 'click-untrusted');
    }
  });
}
trackEnter(control, 'control', () => {
  if (controlActivated) return false;
  controlActivated = true;
  mark('control-trusted');
  probe.focus();
  return true;
});
trackEnter(probe, 'link', () => {
  if (!controlActivated || linkActivated) return false;
  linkActivated = true;
  mark('trusted');
  setTimeout(() => mark('stayed'), 450);
  return true;
});
</script>"""


def hosted(environment):
    expected = {
        "ASTRA_DESKTOP_SCOPE": "protocol",
        "GITHUB_ACTIONS": "true",
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": REPOSITORY,
        "GITHUB_WORKFLOW_REF": WORKFLOW,
        "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "Windows",
        "RUNNER_ARCH": "X64",
        "ImageOS": "win22",
    }
    return (
        sys.platform == "win32" and ctypes.sizeof(ctypes.c_void_p) == 8
        and all(environment.get(key) == value for key, value in expected.items())
        and re.fullmatch(r"[1-9][0-9]{0,17}", environment.get("GITHUB_RUN_ID", "")) is not None
        and re.fullmatch(r"[0-9a-f]{40}", environment.get("GITHUB_SHA", "")) is not None
        and environment.get("GITHUB_WORKFLOW_SHA") == environment.get("GITHUB_SHA")
        and re.fullmatch(r"[0-9a-f]{64}", environment.get("ASTRA_BUILD_SHA256", "")) is not None
        and bool(environment.get("GITHUB_WORKSPACE"))
        and not any(key in environment for key in (
            "ASTRA_DIAGNOSTIC_DESKTOP", "ASTRA_ADDRESS_TEST_STATION", "ASTRA_ADDRESS_TEST_PROFILE",
        ))
    )


class RegisteredProtocolHandler(Handler):
    def do_GET(self):
        path = self.fixture_path()
        child = self.server.prefix + "/protocol"
        if path == child:
            case = "protocol"
            body = PROTOCOL_CHILD.replace("__SCHEME__", self.server.scheme).encode()
            policy = "default-src 'none'; script-src 'unsafe-inline'; connect-src 'self'"
        elif path == self.server.prefix + "/protocol-parent":
            case = "protocol-parent"
            # The child navigates its own frame. Permit only its loopback
            # document and the dedicated inert scheme in the fixture CSP.
            body = f"""<!doctype html><meta charset="utf-8"><title>{TITLE}</title>
<style>iframe {{ position:fixed; inset:0; width:100%; height:100%; border:0; }}</style>
<iframe src="{child}" title="External protocol fixture"></iframe>""".encode()
            policy = f"default-src 'none'; style-src 'unsafe-inline'; frame-src 'self' {self.server.scheme}:"
        else:
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[(case, "document_get")] += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Security-Policy", policy)
        self.send_header("Permissions-Policy", "camera=(), microphone=(), geolocation=(), display-capture=()")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        path, _, event = self.fixture_path().rpartition("/")
        if (path != self.server.prefix + "/protocol" or event not in PROTOCOL_BEACONS
                or self.headers.get("Origin") != self.server.origin):
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[("protocol", event)] += 1
        self.send_response(204)
        self.end_headers()


@contextmanager
def registered_marker(root, scheme):
    require(re.fullmatch(r"astra-fixture-[0-9a-f]{32}", scheme) and protocol_unregistered(scheme),
            "The unique marker protocol already has an association")
    pythonw = Path(sys.executable).resolve(strict=True).with_name("pythonw.exe").resolve(strict=True)
    script = root / "protocol-marker.pyw"
    marker = root / "external-launch.txt"
    # The registry command only starts this file with a fixed output path. It
    # never interpolates, parses, or acts on the URI passed by Windows.
    script.write_text(f"from pathlib import Path\nPath({str(marker)!r}).write_text({scheme!r}, encoding='ascii')\n",
                      encoding="utf-8")
    command = subprocess.list2cmdline([str(pythonw), "-I", "-B", str(script)])
    association = rf"Software\Classes\{scheme}"
    entries = (
        (association, (("", "URL:Astra owned protocol fixture"), ("URL Protocol", ""))),
        (association + r"\shell", (("", "open"),)),
        (association + r"\shell\open", ()),
        (association + r"\shell\open\command", (("", command),)),
    )
    created = []
    try:
        for path, values in entries:
            with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, path, 0,
                                    winreg.KEY_WRITE | winreg.KEY_WOW64_64KEY) as key:
                created.append(path)
                for name, value in values:
                    winreg.SetValueEx(key, name, 0, winreg.REG_SZ, value)
        verify_marker_association(scheme, command)
        yield marker, command
    finally:
        for path in reversed(created):
            winreg.DeleteKeyEx(winreg.HKEY_CURRENT_USER, path, winreg.KEY_WOW64_64KEY, 0)


def verify_marker_association(scheme, command):
    user_choice = rf"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{scheme}"
    for view in REGISTRY_VIEWS:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, user_choice, 0, winreg.KEY_READ | view):
                raise SmokeFailure("The marker fixture acquired a separate user association")
        except FileNotFoundError:
            pass
        with winreg.OpenKey(winreg.HKEY_CLASSES_ROOT, scheme, 0, winreg.KEY_READ | view) as key:
            require(winreg.QueryValueEx(key, "URL Protocol") == ("", winreg.REG_SZ),
                    "Windows did not expose the fixture as a URL protocol")
        with winreg.OpenKey(winreg.HKEY_CLASSES_ROOT, scheme + r"\shell\open\command", 0,
                            winreg.KEY_READ | view) as key:
            require(winreg.QueryValueEx(key, "") == (command, winreg.REG_SZ),
                    "Windows did not resolve the fixture to the owned marker command")


def verify_marker_control(scheme, marker):
    require(not marker.exists(), "The marker was present before the shell control")
    shell = ctypes.WinDLL("shell32", use_last_error=True)
    execute = bind(shell, "ShellExecuteW", ctypes.c_ssize_t, wintypes.HWND, wintypes.LPCWSTR,
                   wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.LPCWSTR, ctypes.c_int)
    require(execute(None, "open", scheme + ":fixture", None, None, 0) > 32,
            "Windows did not accept the owned fixture protocol")
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        try:
            value = marker.read_text(encoding="ascii")
        except (FileNotFoundError, PermissionError):
            time.sleep(0.1)
            continue
        if value == scheme:
            try:
                marker.unlink()
            except PermissionError:
                pass  # The marker application may still be closing the file.
            else:
                return
        time.sleep(0.1)
    raise SmokeFailure("The registered marker handler did not write its expected marker")


class RegisteredProtocolRun(PermissionRun):
    def __init__(self, args, server, profile, marker, command, evidence):
        super().__init__(args, server, profile)
        self.marker = marker
        self.command = command
        self.evidence = evidence

    def activate_link(self, case):
        target, _ = self.wait("owned WebView2 render HWND", lambda: self.input.target(self.browser, self.frame))
        pids = {self.browser.process.pid, self.native.pid(target)} - {None}
        keyboard = Keyboard(self, self.frame, self.input.user)
        address = self.browser.address(self.frame)
        require(address, "The disposable Astra frame has no native address edit")

        def browser_focus():
            focused = keyboard.focus()
            return focused and focused not in (self.frame, address) and keyboard.is_child(self.frame, focused)

        def check_input():
            require(not self.marker.exists(), "Astra allowed the external marker application to start")
            require(keyboard.foreground() == self.frame, "The disposable Astra frame lost foreground")
            require(not any(self.event(case, beacon) for beacon in ("click-inactive", "click-untrusted")),
                    "The protocol fixture rejected the attempted keyboard activation")

        def control_focus():
            check_input()
            return browser_focus() and self.event(case, "control-focus") > 0

        def control_activated():
            check_input()
            return (browser_focus() and self.event(case, "control-key") == self.event(case, "control-trusted") == 1
                    and self.event(case, "link-focus") > 0)

        def link_activated():
            check_input()
            return self.event(case, "link-key") == self.event(case, "trusted") == 1

        try:
            self.evidence["input_method"] = "Win32 SendInput keyboard"
            keyboard.key(ord("L"), VK_CONTROL)
            self.wait("keyboard focus in the native address edit", lambda: keyboard.focus() == address)
            keyboard.key(VK_F6, VK_SHIFT)
            self.wait("keyboard focus inside the owned WebView", browser_focus)
            # WebView versions differ in whether entering the document focuses
            # its first control. Tab only if native entry did not focus it.
            deadline = time.monotonic() + 0.75
            while time.monotonic() < deadline and not control_focus():
                time.sleep(0.05)
            if not control_focus():
                keyboard.key(VK_TAB)
            self.wait("keyboard focus on the subframe control", control_focus)
            require(not any(self.event(case, beacon) for beacon in
                            ("control-key", "control-trusted", "link-key", "trusted", "stayed")),
                    "The subframe reported activation before the keyboard control was used")
            keyboard.key(VK_RETURN)
            self.wait("trusted keyboard activation of the inert subframe control", control_activated)
            self.evidence["subframe_keyboard_control_passed"] = True

            verify_marker_association(self.fixture.scheme, self.command)
            # Focus transfer and the inert control can create native WebView
            # windows. Observe a stable baseline with the probe already focused.
            previous = None
            stable_since = time.monotonic()

            def baseline():
                nonlocal previous, stable_since
                check_input()
                require(browser_focus() and not any(self.event(case, beacon) for beacon in ("link-key", "trusted", "stayed")),
                        "The protocol link activated early or its WebView lost focus")
                require(not any(self.title(hwnd) == NAVIGATION_BANNER for hwnd in self.windows()),
                        "A navigation protection banner appeared before the protocol activation")
                windows = self.related_windows(pids)
                if windows != previous:
                    previous, stable_since = windows, time.monotonic()
                if time.monotonic() - stable_since >= BASELINE_STABLE_SECONDS:
                    return windows
                return None

            before = self.wait("stable native windows with the protocol link focused", baseline)
            self.evidence["pre_activation_related_windows"] = len(before)
            keyboard.key(VK_RETURN)
            self.wait("trusted keyboard activation of the protocol link", link_activated)
        finally:
            self.evidence["fixture_input"] = {beacon: self.event(case, beacon) for beacon in INPUT_BEACONS}
        return target, pids, before

    def assert_no_extra_windows(self, pids, before, phase):
        extra = self.related_windows(pids) - before
        self.evidence["extra_related_windows"] = len(extra)
        if extra:
            details = []
            for hwnd in sorted(extra):
                class_name = ctypes.create_unicode_buffer(256)
                self.native.class_name(hwnd, class_name, len(class_name))
                rect = wintypes.RECT()
                size = None
                if self.native.window_rect(hwnd, ctypes.byref(rect)):
                    size = [rect.right - rect.left, rect.bottom - rect.top]
                details.append({
                    "class": class_name.value,
                    "process": "Astra" if self.browser.owns(hwnd) else "WebView2",
                    "owned_by_source": self.get_window(hwnd, GW_OWNER) == self.frame,
                    "size": size,
                })
            self.evidence["extra_related_window_details"] = details
            raise SmokeFailure(f"The protocol attempt exposed an additional related window {phase}")

    def run(self, checks):
        # Open the owned fixture through Astra's startup arguments. Address
        # input on the first visible frame can race WebView2 initialization.
        self.launch_browser(case="protocol-parent")
        try:
            self.frame = self.wait("disposable Astra frame", self.first_frame)
            self.input.window_thread(self.browser, self.frame)

            def foreground():
                self.browser.require_owned(self.frame)
                if self.input.foreground() != self.frame:
                    self.input.activate(self.frame)
                return self.input.foreground() == self.frame

            # The iframe's ready beacon waits for rendered animation frames.
            self.wait("the disposable Astra frame to become foreground", foreground)
            checks["ASTRA-0618"] = self.protocol()
        finally:
            self.browser.cleanup()

    def protocol(self):
        case = "protocol"

        def fixture_ready():
            document = {
                "parent_get": self.event("protocol-parent", "document_get"),
                "child_get": self.event(case, "document_get"),
                "child_loaded": self.event(case, "loaded"),
                "child_ready": self.event(case, "ready"),
            }
            self.evidence["fixture_document"] = document
            if not all(value == 1 for value in document.values()):
                return False
            title, address = self.browser.state(self.frame) or ("", "")
            document["native_title_matches"] = title == f"{TITLE} — Astra"
            document["native_address_matches"] = address == self.url
            return all(value == 1 for value in document.values())

        # A fresh Windows guest initializes its first WebView before requesting
        # either document. Keep the tighter deadline for every subsequent step.
        self.wait("the same-origin protocol child and its parent tab", fixture_ready, timeout=22)
        self.assert_same_tab()
        target, pids, before = self.activate_link(case)
        self.evidence["trusted_activation"] = True

        def owned_banner():
            require(not self.marker.exists(), "Astra allowed the external marker application to start")
            require(self.input.foreground() == self.frame, "The protocol attempt took focus from Astra")
            for hwnd in self.windows():
                if hwnd in before or self.title(hwnd) != NAVIGATION_BANNER:
                    continue
                require(self.class_name(hwnd) == NAVIGATION_BANNER_CLASS and self.get_window(hwnd, GW_OWNER) == self.frame,
                        "The navigation banner did not belong to the disposable Astra frame")
                self.input.window_thread(self.browser, hwnd)
                label = self.get_item(hwnd, BANNER_TITLE_ID)
                if not (label and self.native.visible(label) and self.class_name(label) == "Static"):
                    continue
                notice = self.control_text(label)
                self.evidence["native_notice"] = notice
                if notice == EXTERNAL_NOTICE:
                    return hwnd
            return None

        banner = self.wait("Astra's native external application veto", owned_banner)
        style = bind(self.input.user, "GetWindowLongW", wintypes.LONG, wintypes.HWND, ctypes.c_int)
        require(style(banner, GWL_EXSTYLE) & WS_EX_NOACTIVATE, "The navigation protection banner can activate")

        deadline = time.monotonic() + OBSERVATION_SECONDS

        def settled():
            require(not self.marker.exists(), "Astra allowed the external marker application to start")
            require(self.input.foreground() == self.frame, "The protocol warning took focus from Astra")
            self.assert_no_extra_windows(pids, before | {banner}, "while the veto banner was open")
            return time.monotonic() >= deadline and self.event(case, "stayed") == 1

        self.wait("the original child document to continue without launching its handler", settled)
        if self.browser.owns(banner) and self.native.visible(banner):
            require(owned_banner() == banner, "The veto banner was replaced")
            self.close_dialog(banner)
        self.assert_same_tab()
        require(self.browser.state(self.frame) == (f"{TITLE} — Astra", self.url), "The parent document changed")
        current = self.input.target(self.browser, self.frame)
        require(current and current[0] == target, "The original WebView renderer changed after cancellation")
        require(self.input.foreground() == self.frame, "The source lost focus after cancellation")
        self.assert_no_extra_windows(pids, before, "after the veto banner closed")
        require(self.event("protocol-parent", "document_get") == self.event(case, "document_get") == 1
                and self.event(case, "ready") == self.event(case, "trusted") == self.event(case, "stayed") == 1,
                "The original parent or child document reloaded")
        self.evidence.update(
            native_banner=NAVIGATION_BANNER, native_banner_owned=True, nonactivating=True,
            external_scheme_hook_observed=True, original_document_retained=True,
            original_renderer_retained=True, source_kept_foreground=True, extra_related_windows=0,
            marker_observation_seconds=OBSERVATION_SECONDS,
        )
        return self.evidence


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not hosted(os.environ):
        parser.error("The protocol probe requires the opt-in, disposable GitHub-hosted Windows desktop job")
    args.exe = args.exe.resolve(strict=True)
    candidate = Path(os.environ["GITHUB_WORKSPACE"]).resolve(strict=True) / "candidate" / "astra.exe"
    if args.exe != candidate:
        parser.error("The protocol probe requires the workflow's verified Astra candidate")
    with args.exe.open("rb") as executable:
        digest = hashlib.file_digest(executable, "sha256").hexdigest()
    if digest != os.environ["ASTRA_BUILD_SHA256"]:
        parser.error("The selected binary changed after download")
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=False)
    args.timeout = 8
    args.hosted_foreground = True

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    check = {"status": "failed", "mode": "hosted-registered-protocol-subframe"}
    checks = {"ASTRA-0618": check}
    report = {"sha256": digest, "checks": checks, "status": "failed"}
    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with disposable_workspace() as root, fixture() as server:
            server.RequestHandlerClass = RegisteredProtocolHandler
            check["origin"] = server.origin
            try:
                with registered_marker(root, server.scheme) as (marker, command):
                    check["protocol_was_registered"] = True
                    verify_marker_control(server.scheme, marker)
                    check["marker_control_passed"] = True
                    try:
                        RegisteredProtocolRun(args, server, root / "profile", marker, command, check).run(checks)
                    finally:
                        check["external_handler_launched"] = marker.exists()
                    require(not check["external_handler_launched"], "The browser attempt created the launch marker")
                    verify_marker_association(server.scheme, command)
                    check["marker_association_retained"] = True
                    require(check.get("external_scheme_hook_observed") is True,
                            "The dedicated WebView2 external application veto was not observed")
            finally:
                check["protocol_restored_unregistered"] = protocol_unregistered(server.scheme)
            require(check["protocol_restored_unregistered"], "The fixture protocol registration was not removed")
        check["status"] = report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported, ValueError) as error:
        check["reason"] = str(error)
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
