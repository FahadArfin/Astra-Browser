"""Verify disposable WebView2 password saving and Astra removal on the hosted Windows VM."""

from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
from types import SimpleNamespace
import time
from urllib.parse import urlencode

from credential_storage_live import CredentialRun
from features import powershell
from hosted_display import Preferences, hosted
from msaa_live import require
from origin_live import PASSWORD_OFF
from smoke import Native, SmokeFailure, WM_CLOSE, bind
from wheel_live import MouseInput
from wizard import disposable_workspace


USERNAME = "astra-fixture@example.invalid"
PASSWORD = "Astra-Public-Test-Only-42"
TITLE = "Astra synthetic credential form"
SEED_WINDOW = "Astra credential seed fixture"
EVENTS = {"ready", "trusted-submit", "untrusted", "insecure", "matched", "empty", "unexpected"}
PAGE = f"""<!doctype html><meta charset="utf-8"><title>{TITLE}</title>
<h1>Synthetic sign-in fixture</h1>
<form action="/complete" method="post" autocomplete="on">
  <label for="username">Fixture username</label>
  <input id="username" name="username" autocomplete="username" required>
  <label for="password">Fixture password</label>
  <input id="password" name="password" type="password" autocomplete="current-password" required>
  <button type="submit">Sign in to fixture</button>
</form>
<button type="button" id="probe">Check fixture autofill</button>
<script>
const form = document.querySelector('form');
const user = document.querySelector('#username');
const pass = document.querySelector('#password');
const signal = value => navigator.sendBeacon('/events/' + value);
signal(isSecureContext ? 'ready' : 'insecure');
form.addEventListener('submit', event => {{
  if (event.isTrusted && navigator.userActivation.isActive) signal('trusted-submit');
  else {{ event.preventDefault(); signal('untrusted'); }}
}});
document.querySelector('#probe').addEventListener('click', async event => {{
  if (!event.isTrusted || !navigator.userActivation.isActive) return signal('untrusted');
  // Existing autofill can be withheld from scripts until a real user gesture.
  // Report only an outcome. Never send the form values from these probe pages.
  let changed = false;
  for (let attempt = 0; attempt < 30; ++attempt) {{
    if (user.value === {json.dumps(USERNAME)} && pass.value === {json.dumps(PASSWORD)}) {{
      return signal('matched');
    }}
    changed ||= Boolean(user.value || pass.value);
    await new Promise(resolve => setTimeout(resolve, 100));
  }}
  signal(changed ? 'unexpected' : 'empty');
}}, {{once: true}});
</script>""".encode("utf-8")
SUBMISSION = urlencode({"username": USERNAME, "password": PASSWORD}).encode("ascii")
COMPLETE = b"<!doctype html><meta charset=utf-8><title>Synthetic sign-in complete</title><p>Fixture accepted.</p>"


class Fixture(ThreadingHTTPServer):
    def __init__(self):
        self.events = Counter()
        self.lock = threading.Lock()
        super().__init__(("127.0.0.1", 0), Request)
        self.authority = f"127.0.0.1:{self.server_port}"
        self.login = f"http://{self.authority}/login"

    def record(self, event):
        with self.lock:
            self.events[event] += 1

    def snapshot(self):
        with self.lock:
            return self.events.copy()


class Request(BaseHTTPRequestHandler):
    timeout = 3

    def log_message(self, *args):
        pass

    def reply(self, status, body=b"", *, location=None):
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; "
                         "connect-src 'self'; form-action 'self'; frame-ancestors 'none'")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        if location:
            self.send_header("Location", location)
        self.end_headers()
        if body:
            self.wfile.write(body)

    def do_CONNECT(self):
        # The same server is the browser's deny proxy. It never connects onward.
        self.reply(403)

    def do_GET(self):
        if self.headers.get("Host") != self.server.authority:
            return self.reply(403)
        if self.path == "/login":
            self.reply(200, PAGE)
        elif self.path == "/complete":
            self.reply(200, COMPLETE)
        else:
            self.reply(404)

    def do_POST(self):
        if self.headers.get("Host") != self.server.authority:
            return self.reply(403)
        if self.path == "/complete":
            if (self.headers.get("Content-Length") != str(len(SUBMISSION))
                    or self.headers.get("Content-Type") != "application/x-www-form-urlencoded"
                    or self.rfile.read(len(SUBMISSION)) != SUBMISSION):
                self.server.record("rejected")
                return self.reply(400)
            self.server.record("submitted")
            return self.reply(303, location="/complete")
        if self.path.startswith("/events/"):
            event = self.path.removeprefix("/events/")
            if event in EVENTS and self.headers.get("Content-Length") in (None, "0"):
                self.server.record(event)
                return self.reply(204)
        self.reply(404)


@contextmanager
def loopback():
    with Fixture() as fixture:
        worker = threading.Thread(target=fixture.serve_forever, daemon=True)
        worker.start()
        os.environ["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server=http://{fixture.authority} "
            "--proxy-bypass-list=127.0.0.1"
        )
        try:
            yield fixture
        finally:
            os.environ.pop("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS")
            fixture.shutdown()
            worker.join()


class KeyboardInput(ctypes.Structure):
    _fields_ = [("key", w.WORD), ("scan", w.WORD), ("flags", w.DWORD),
                ("time", w.DWORD), ("extra", ctypes.c_size_t)]


class InputPayload(ctypes.Union):
    _fields_ = [("keyboard", KeyboardInput), ("mouse", MouseInput)]


class Input(ctypes.Structure):
    _fields_ = [("kind", w.DWORD), ("payload", InputPayload)]


class DesktopInput:
    def __init__(self):
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.activate = bind(user, "SetForegroundWindow", w.BOOL, w.HWND)
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.send = bind(user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(Input), ctypes.c_int)

    def control(self, hwnd, name, kind):
        if self.foreground() != hwnd:
            self.activate(hwnd)
        require(self.foreground() == hwnd, "The credential fixture does not own foreground input")
        require(focus_control(hwnd, name, kind) == "focused", f"Could not focus {name}")

    def keys(self, hwnd, *, text=None, key=0):
        require(self.foreground() == hwnd, "The credential fixture lost foreground before input")
        strokes = [(0, ord(character), 4) for character in text] if text else [(key, 0, 0)]
        events = (Input * (len(strokes) * 2))()
        for index, (virtual, scan, unicode_flag) in enumerate(strokes):
            for offset, flag in enumerate((unicode_flag, unicode_flag | 2)):
                events[2 * index + offset] = Input(1, InputPayload(keyboard=KeyboardInput(virtual, scan, flag)))
        require(self.send(len(events), events, ctypes.sizeof(Input)) == len(events),
                "Windows did not deliver the credential fixture input")


def focus_control(hwnd, name, kind):
    script = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$named = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, '__NAME__')
$category = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::__KIND__)
$condition = [Windows.Automation.AndCondition]::new($named, $category)
$timer = [Diagnostics.Stopwatch]::StartNew()
do {
    try {
        $matches = @($root.FindAll([Windows.Automation.TreeScope]::Descendants, $condition) |
            Where-Object { $_.Current.IsEnabled -and -not $_.Current.IsOffscreen })
        if ($matches.Count -eq 1) {
            $matches[0].SetFocus()
            Write-Output 'focused'
            exit
        }
    } catch [Windows.Automation.ElementNotAvailableException] {}
    Start-Sleep -Milliseconds 100
} while ($timer.ElapsedMilliseconds -lt 4000)
throw 'The fixture control was unavailable or ambiguous'
"""
    return powershell(script.replace("__HWND__", str(hwnd)).replace("__NAME__", name)
                      .replace("__KIND__", kind)).strip()


def save_prompt(hwnd, browser_pid):
    # Check only the seed host and fresh, visible windows from its verified WebView2 broker.
    script = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$hostWindow = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$desktop = [Windows.Automation.AutomationElement]::RootElement
$process = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ProcessIdProperty, [int]__PID__)
$button = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::Button)
$descendants = [Windows.Automation.TreeScope]::Descendants
$walker = [Windows.Automation.TreeWalker]::ControlViewWalker
$timer = [Diagnostics.Stopwatch]::StartNew()
do {
    $roots = @($hostWindow)
    foreach ($popup in $desktop.FindAll([Windows.Automation.TreeScope]::Children, $process)) {
        try {
            if ($popup.Current.NativeWindowHandle -and -not $popup.Current.IsOffscreen) { $roots += $popup }
        } catch [Windows.Automation.ElementNotAvailableException] {}
    }
    foreach ($root in $roots) {
        try {
            foreach ($action in $root.FindAll($descendants, $button)) {
                $control = $action.Current
                if ($control.IsOffscreen -or -not $control.IsEnabled -or $control.Name -ne 'Save') { continue }
                $group = $walker.GetParent($action)
                for ($depth = 0; $group -and $depth -lt 6; $depth++) {
                    $labels = @($group.Current.Name)
                    $child = $walker.GetFirstChild($group)
                    for ($index = 0; $child -and $index -lt 24; $index++) {
                        if (-not $child.Current.IsOffscreen) { $labels += $child.Current.Name }
                        $child = $walker.GetNextSibling($child)
                    }
                    if ($labels -contains 'Save password?' -or $labels -contains 'Save password') {
                        $action.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
                        Write-Output 'save invoked'
                        exit
                    }
                    if ($group.Equals($root)) { break }
                    $group = $walker.GetParent($group)
                }
            }
        } catch [Windows.Automation.ElementNotAvailableException] {}
    }
    Start-Sleep -Milliseconds 120
} while ($timer.ElapsedMilliseconds -lt 6500)
throw 'WebView2 did not expose an accessible Save password prompt for the seeded login'
"""
    return powershell(script.replace("__HWND__", str(hwnd)).replace("__PID__", str(browser_pid))).strip()


def owned_seed_window(native, child):
    matches = []

    @native.enumerator
    def visit(hwnd, _):
        if native.pid(hwnd) == child.pid and native.visible(hwnd):
            title = ctypes.create_unicode_buffer(128)
            native.window_title(hwnd, title, len(title))
            if title.value == SEED_WINDOW:
                matches.append(hwnd)
        return True

    require(native.enum_windows(visit, 0) and len(matches) <= 1, "Invalid fixture window inventory")
    return matches[0] if matches else None


@contextmanager
def broker_lifetime(pid):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    open_process = bind(kernel, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
    close = bind(kernel, "CloseHandle", w.BOOL, w.HANDLE)
    wait = bind(kernel, "WaitForSingleObject", w.DWORD, w.HANDLE, w.DWORD)
    handle = open_process(0x00100000, False, pid)  # SYNCHRONIZE, no termination or memory rights
    require(bool(handle), "Could not bind the fixture WebView2 broker lifetime")
    try:
        yield lambda: wait(handle, 8000) == 0  # WAIT_OBJECT_0
    finally:
        close(handle)


def seed(helper, data, out, fixture, keyboard):
    native = Native()
    environment = dict(os.environ, ASTRA_CREDENTIAL_FIXTURE_ROOT=str(data))
    log = out / "seed-host.log"
    with log.open("wb") as stream:
        child = subprocess.Popen([str(helper), "--data-dir", str(data), str(fixture.server_port)],
                                 env=environment, stdin=subprocess.DEVNULL, stdout=stream,
                                 stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic() + 24
            ready = None
            while time.monotonic() < deadline:
                require(child.poll() is None, "The credential seeding host exited before readiness")
                hwnd = owned_seed_window(native, child)
                ready = re.search(r"(?m)^ready ([1-9][0-9]*)\s*$", log.read_text(encoding="utf-8"))
                if hwnd and ready and fixture.snapshot()["ready"] == 1:
                    break
                time.sleep(0.1)
            else:
                raise SmokeFailure("The seed window and secure loopback sign-in form did not both become ready")
            keyboard.control(hwnd, "Fixture username", "Edit")
            keyboard.keys(hwnd, text=USERNAME)
            keyboard.control(hwnd, "Fixture password", "Edit")
            keyboard.keys(hwnd, text=PASSWORD)
            keyboard.control(hwnd, "Sign in to fixture", "Button")
            keyboard.keys(hwnd, key=0x20)
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                events = fixture.snapshot()
                require(not (events["rejected"] or events["untrusted"]), "The fixture rejected the sign-in event")
                if events["trusted-submit"] == events["submitted"] == 1:
                    break
                time.sleep(0.1)
            else:
                raise SmokeFailure("The loopback server did not receive the trusted synthetic sign-in")
            broker_pid = int(ready[1])
            with broker_lifetime(broker_pid) as broker_closed:
                require(save_prompt(hwnd, broker_pid) == "save invoked", "WebView2 did not accept the save action")
                # Keep the controller alive after Invoke and close its owned host normally.
                time.sleep(0.8)
                require(native.pid(hwnd) == child.pid and native.post_message(hwnd, WM_CLOSE, 0, 0),
                        "Could not close the credential seeding host")
                require(child.wait(timeout=8) == 0, "The credential seeding host failed to exit cleanly")
                require(broker_closed(), "The seeding WebView2 broker stayed alive before restart")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)


class HostedRun(CredentialRun):
    profile_name = "Default"

    def autofill(self, keyboard, expected):
        before = self.fixture.snapshot()
        self.browser.navigate(self.frame, self.fixture.login)
        self.wait("the secure loopback credential form", lambda: (
            self.fixture.snapshot()["ready"] == before["ready"] + 1
            and self.browser.state(self.frame) == (f"{TITLE} — Astra", self.fixture.login)))
        keyboard.control(self.frame, "Check fixture autofill", "Button")
        keyboard.keys(self.frame, key=0x20)

        def outcome():
            events = self.fixture.snapshot() - before
            for unexpected in {"matched", "empty", "unexpected", "untrusted", "submitted", "insecure"} - {expected}:
                require(events[unexpected] == 0, f"Unexpected disposable autofill result {unexpected}")
            return events[expected] == 1

        self.wait(f"the fixture's {expected} autofill outcome", outcome)


def digest(path):
    with path.open("rb") as binary:
        return hashlib.file_digest(binary, "sha256").hexdigest()


def main():
    env = os.environ
    if (sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8
            or env.get("ASTRA_DESKTOP_SCOPE") != "credentials"
            or not hosted(env, scope="credentials")
            or any(key.startswith("WEBVIEW2_") for key in env)):
        raise SystemExit("The credential fixture requires the opt-in GitHub-hosted Windows job and clean WebView2 environment")
    version = sys.getwindowsversion()
    if version.platform_version[2] != 20348 or version.product_type != 3:
        raise SystemExit("The credential fixture requires the Windows Server 2022 image")
    root = Path(__file__).resolve().parents[1]
    if root != Path.cwd().resolve() or root != Path(env["GITHUB_WORKSPACE"]).resolve(strict=True):
        raise SystemExit("Run credential verification from the trusted Actions checkout")
    exe = root / "candidate/astra.exe"
    helper = root / "target/release/examples/credential_fixture.exe"
    if any(path.resolve(strict=True) != path or not path.is_file() for path in (exe, helper)):
        raise SystemExit("The exact candidate and the same-checkout fixture host are required")
    if (digest(exe) != env["ASTRA_BUILD_SHA256"]
            or digest(helper) != env.get("ASTRA_CREDENTIAL_FIXTURE_SHA256")):
        raise SystemExit("The candidate or fixture host changed after verification")
    out = root / "out/desktop/credentials"
    out.mkdir(parents=True, exist_ok=False)
    evidence = {"status": "failed", "sha256": digest(exe), "helper_sha256": digest(helper),
                "commit": env["GITHUB_SHA"], "checks": {}}
    checks = evidence["checks"]
    try:
        Preferences()  # The hosted foreground session must exist. No settings are changed.
        keyboard = DesktopInput()
        with disposable_workspace() as scratch, loopback() as fixture:
            data = scratch / "credential-profile"
            run = HostedRun(SimpleNamespace(exe=exe, out=out, timeout=10), fixture, data)
            with run.start(label="initialize"):
                pass
            seed(helper, data, out, fixture, keyboard)
            checks["seed"] = "WebView2 Save invoked after one trusted loopback submission, then the seeding broker exited."
            with run.start(label="before-removal"):
                run.read_password_tools(PASSWORD_OFF)
                run.autofill(keyboard, "matched")
                checks["before_removal"] = "Both synthetic fields matched by autofill after a fresh Astra process start."
                run.remove_passwords(accept=True)
                checks["remove"] = "Astra reported WebView2 completion for the password-only clear."
            with run.start(label="after-removal"):
                run.read_password_tools(PASSWORD_OFF)
                run.autofill(keyboard, "empty")
                checks["after_removal"] = "Both fields remained empty after restart and the same trusted autofill probe."
            require(fixture.snapshot()["submitted"] == 1, "The probe unexpectedly submitted a login")
        evidence["status"] = "passed"
    except (OSError, RuntimeError, SmokeFailure, ValueError, subprocess.SubprocessError) as error:
        evidence["reason"] = str(error)
    finally:
        report = json.dumps(evidence, indent=2)
        (out / "results.json").write_text(report + "\n", encoding="utf-8")
        print(report, flush=True)
    return int(evidence["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
