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
from keyboard_nav import GuiThreadInfo
from msaa_live import require
from origin_live import PASSWORD_OFF
from permissions_live import HostedPermissionInput
from smoke import Native, SmokeFailure, WM_CLOSE, bind
from wheel_live import GA_ROOT, Input as PointerInput, MouseInput, WheelInput
from wizard import disposable_workspace


USERNAME = "astra-fixture@example.invalid"
PASSWORD = "Astra-Public-Test-Only-42"
TITLE = "Astra synthetic credential form"
SEED_WINDOW = "Astra credential seed fixture"
EVENTS = {"ready", "username-focused", "password-focused", "trusted-submit", "complete-shown",
          "untrusted", "insecure", "matched", "empty", "unexpected"}
# The synthetic controls are positioned at these fractions of the renderer viewport.
CONTROLS = {"username": 25, "password": 40, "submit": 55, "probe": 75}
VK_LBUTTON = 0x01
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004
PAGE = f"""<!doctype html><meta charset="utf-8"><title>{TITLE}</title>
<style>
body {{ margin: 0; overflow: hidden; }}
h1 {{ text-align: center; margin: 0.5rem; }}
input, label, button {{ position: fixed; left: 50%; transform: translate(-50%, -50%); }}
label[for] {{ margin-top: -1.4rem; }}
#username, label[for=username] {{ top: {CONTROLS['username']}%; }}
#password, label[for=password] {{ top: {CONTROLS['password']}%; }}
#submit {{ top: {CONTROLS['submit']}%; }}
#probe {{ top: {CONTROLS['probe']}%; }}
</style>
<h1>Synthetic sign-in fixture</h1>
<form action="/complete" method="post" autocomplete="on">
  <label for="username">Fixture username</label>
  <input id="username" name="username" autocomplete="username" required>
  <label for="password">Fixture password</label>
  <input id="password" name="password" type="password" autocomplete="current-password" required>
  <button id="submit" type="submit">Sign in to fixture</button>
</form>
<button type="button" id="probe">Check fixture autofill</button>
<script>
const form = document.querySelector('form');
const user = document.querySelector('#username');
const pass = document.querySelector('#password');
const signal = value => navigator.sendBeacon('/events/' + value);
signal(isSecureContext ? 'ready' : 'insecure');
for (const field of [user, pass]) {{
  field.addEventListener('click', event => {{
    if (event.isTrusted && navigator.userActivation.isActive && document.activeElement === field) {{
      signal(field.id + '-focused');
    }} else signal('untrusted');
  }});
}}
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
COMPLETE = b"""<!doctype html><meta charset=utf-8><title>Synthetic sign-in complete</title>
<p>Fixture accepted.</p><script>navigator.sendBeacon('/events/complete-shown')</script>"""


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
                         "style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'")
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
        self.renderer = HostedPermissionInput()
        self.pointer = WheelInput()
        user = self.renderer.user
        self.is_child = bind(user, "IsChild", w.BOOL, w.HWND, w.HWND)
        self.key_state = bind(user, "GetAsyncKeyState", ctypes.c_short, ctypes.c_int)
        self.send = bind(user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(Input), ctypes.c_int)

    def input_state(self, hwnd):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        require(self.pointer.foreground() == hwnd and self.pointer.gui(0, ctypes.byref(info))
                and info.active == hwnd and not (info.capture or info.menu_owner or info.move_size),
                "The credential fixture does not own foreground input")
        return info

    def click(self, owner, hwnd, name):
        pointer = self.pointer
        if pointer.foreground() != hwnd:
            pointer.activate(hwnd)
        self.input_state(hwnd)
        deadline = time.monotonic() + 5
        while not (target := self.renderer.target(owner, hwnd)):
            require(time.monotonic() < deadline, "The credential fixture renderer was not found")
            time.sleep(0.05)
        renderer, _ = target
        bounds = w.RECT()
        require(self.renderer.client_rect(renderer, ctypes.byref(bounds))
                and bounds.right > 0 and bounds.bottom > 0, "The credential renderer has no client area")
        point = w.POINT(bounds.right // 2, bounds.bottom * CONTROLS[name] // 100)
        require(self.renderer.to_screen(renderer, ctypes.byref(point)), "Could not locate the fixture control")
        position = point.x, point.y
        previous = pointer.cursor()
        try:
            require(pointer.move(*position), "Could not move the pointer to the credential fixture")
            hit = pointer.hit(point)
            owner.require_owned(hwnd)
            self.input_state(hwnd)
            require(hit and hit != hwnd and pointer.root(hit, GA_ROOT) == hwnd
                    and (hit == renderer or self.is_child(hit, renderer) or self.is_child(renderer, hit))
                    and pointer.cursor() == position and not (self.key_state(VK_LBUTTON) & 0x8000),
                    "The fixture control is outside the foreground WebView2 renderer")
            clicks = (PointerInput * 2)(PointerInput(mouse=MouseInput(flags=MOUSEEVENTF_LEFTDOWN)),
                                        PointerInput(mouse=MouseInput(flags=MOUSEEVENTF_LEFTUP)))
            sent = pointer.send(len(clicks), clicks, ctypes.sizeof(PointerInput))
            if sent == 1:
                pointer.send(1, ctypes.byref(clicks[1]), ctypes.sizeof(PointerInput))
            require(sent == len(clicks), "Windows did not deliver the credential fixture click")
        finally:
            if pointer.cursor() == position:
                require(pointer.move(*previous), "Could not restore the hosted guest pointer")

    def type_text(self, hwnd, text):
        info = self.input_state(hwnd)
        require(info.focus and self.pointer.root(info.focus, GA_ROOT) == hwnd,
                "The keyboard focus has left the credential fixture")
        events = (Input * (len(text) * 2))()
        for index, character in enumerate(text):
            for offset, flag in enumerate((KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)):
                events[2 * index + offset] = Input(1, InputPayload(keyboard=KeyboardInput(0, ord(character), flag)))
        require(self.send(len(events), events, ctypes.sizeof(Input)) == len(events),
                "Windows did not deliver the credential fixture input")


def enter_field(fixture, keyboard, owner, hwnd, field, text):
    keyboard.click(owner, hwnd, field)
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        events = fixture.snapshot()
        require(not events["untrusted"], "The fixture rejected the input focus gesture")
        if events[field + "-focused"] == 1:
            owner.require_owned(hwnd)
            keyboard.type_text(hwnd, text)
            return
        time.sleep(0.05)
    raise SmokeFailure(f"The fixture did not confirm trusted focus on the {field} field")


def save_prompt(hwnd, host_pid, browser_pid):
    # UIA may expose the prompt beneath the host or as a top-level window
    # owned by the fresh seed process or its WebView2 browser process.
    script = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$hostWindow = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$desktop = [Windows.Automation.AutomationElement]::RootElement
$processProperty = [Windows.Automation.AutomationElement]::ProcessIdProperty
$knownPids = @([int]__HOST_PID__, [int]__BROWSER_PID__)
$button = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::Button)
$descendants = [Windows.Automation.TreeScope]::Descendants
$walker = [Windows.Automation.TreeWalker]::RawViewWalker
$heading = '(?i)^(save (?:this )?password\??|would you like to save (?:this|your) password\??|microsoft edge will save and fill your password\b.*)$'
$save = @('Save', 'Save password')
$rootsSeen = 0
$saveSeen = $false
$headingSeen = $false
$invokeExposed = $false
$timer = [Diagnostics.Stopwatch]::StartNew()
do {
    $roots = @($hostWindow)
    foreach ($pidToCheck in $knownPids) {
        $process = [Windows.Automation.PropertyCondition]::new($processProperty, $pidToCheck)
        foreach ($popup in $desktop.FindAll([Windows.Automation.TreeScope]::Children, $process)) {
            try {
                if ($popup.Current.NativeWindowHandle -and $popup.Current.NativeWindowHandle -ne __HWND__ -and
                        -not $popup.Current.IsOffscreen) { $roots += $popup }
            } catch [Windows.Automation.ElementNotAvailableException] {}
        }
    }
    $rootsSeen = [Math]::Max($rootsSeen, $roots.Count)
    foreach ($root in $roots) {
        try {
            foreach ($action in $root.FindAll($descendants, $button)) {
                $control = $action.Current
                if ($control.IsOffscreen -or -not $control.IsEnabled -or $save -notcontains $control.Name) { continue }
                $saveSeen = $true
                $group = $walker.GetParent($action)
                for ($depth = 0; $group -and $depth -lt 10; $depth++) {
                    $labels = @($group.Current.Name)
                    $child = $walker.GetFirstChild($group)
                    for ($index = 0; $child -and $index -lt 40; $index++) {
                        if (-not $child.Equals($action) -and -not $child.Current.IsOffscreen) {
                            $labels += $child.Current.Name
                        }
                        $child = $walker.GetNextSibling($child)
                    }
                    if ($labels -match $heading) {
                        $headingSeen = $true
                        $invoke = $null
                        if ($action.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
                            $invokeExposed = $true
                            $invoke.Invoke()
                            Write-Output 'save invoked'
                            exit
                        }
                    }
                    if ($group.Equals($root)) { break }
                    $group = $walker.GetParent($group)
                }
            }
        } catch [Windows.Automation.ElementNotAvailableException] {}
    }
    Start-Sleep -Milliseconds 120
} while ($timer.ElapsedMilliseconds -lt 6500)
[Console]::Out.WriteLine("Astra UIA diagnostic: WebView2 save prompt not invoked. Roots: $rootsSeen. Visible save action: $saveSeen. Nearby prompt heading: $headingSeen. Invoke available: $invokeExposed.")
exit 1
"""
    return run_uia("Find and invoke the WebView2 save prompt",
                   script.replace("__HWND__", str(hwnd)).replace("__HOST_PID__", str(host_pid))
                   .replace("__BROWSER_PID__", str(browser_pid)))


def run_uia(operation, script):
    # Encoded commands can marshal stderr as CLIXML. Emit only fixture-controlled
    # diagnostics to stdout, without exception messages or UI Automation values.
    marker = "Astra UIA diagnostic: "
    wrapper = "try {\n" + script + """
} catch {
    [Console]::Out.WriteLine("Astra UIA diagnostic: $($_.Exception.GetType().Name) at script line $($_.InvocationInfo.ScriptLineNumber).")
    exit 1
}
"""
    try:
        return powershell(wrapper).strip()
    except subprocess.TimeoutExpired as error:
        raise SmokeFailure(f"{operation} timed out.") from error
    except subprocess.CalledProcessError as error:
        detail = next(
            (line.removeprefix(marker) for line in (error.stdout or "").splitlines() if line.startswith(marker)),
            "UI Automation returned no scoped diagnostic.",
        )
        raise SmokeFailure(f"{operation} failed ({error.returncode}). {detail[:220]}") from error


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
                status = child.poll()
                contents = log.read_text(encoding="utf-8")
                stages = re.findall(r"(?m)^seed-stage ([a-z-]+)\s*$", contents)
                stage = stages[-1] if stages else "host startup"
                require(status is None, f"The credential seeding host exited with code {status} during {stage}.")
                hwnd = owned_seed_window(native, child)
                ready = re.search(r"(?m)^ready ([1-9][0-9]*)\s*$", contents)
                if hwnd and ready and fixture.snapshot()["ready"] == 1:
                    break
                time.sleep(0.1)
            else:
                events = fixture.snapshot()
                raise SmokeFailure(f"The seed form did not become ready at {stage}. Window visible: {bool(hwnd)}. "
                                   f"Broker announced: {bool(ready)}. Ready events: {events['ready']}. "
                                   f"Insecure events: {events['insecure']}.")
            def require_seed_window(candidate):
                require(candidate == owned_seed_window(native, child), "The fixture host window changed")

            owner = SimpleNamespace(native=native, owns=lambda handle: native.pid(handle) == child.pid,
                                    require_owned=require_seed_window)
            enter_field(fixture, keyboard, owner, hwnd, "username", USERNAME)
            enter_field(fixture, keyboard, owner, hwnd, "password", PASSWORD)
            keyboard.click(owner, hwnd, "submit")
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                events = fixture.snapshot()
                require(not (events["rejected"] or events["untrusted"]), "The fixture rejected the sign-in event")
                if events["trusted-submit"] == events["submitted"] == events["complete-shown"] == 1:
                    break
                time.sleep(0.1)
            else:
                raise SmokeFailure("The trusted synthetic sign-in or its success document was not observed")
            broker_pid = int(ready[1])
            with broker_lifetime(broker_pid) as broker_closed:
                require(save_prompt(hwnd, child.pid, broker_pid) == "save invoked",
                        "WebView2 did not accept the save action")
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
        keyboard.click(self.browser, self.frame, "probe")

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
        evidence["stage"] = "hosted input desktop"
        Preferences()  # The hosted foreground session must exist. No settings are changed.
        keyboard = DesktopInput()
        with disposable_workspace() as scratch, loopback() as fixture:
            data = scratch / "credential-profile"
            run = HostedRun(SimpleNamespace(exe=exe, out=out, timeout=10), fixture, data)
            evidence["stage"] = "fresh Astra profile"
            with run.start(label="initialize"):
                pass
            evidence["stage"] = "WebView2 synthetic save"
            seed(helper, data, out, fixture, keyboard)
            checks["seed"] = "WebView2 Save invoked after one trusted loopback submission, then the seeding broker exited."
            evidence["stage"] = "autofill after restart"
            with run.start(label="before-removal"):
                run.read_password_tools(PASSWORD_OFF)
                run.autofill(keyboard, "matched")
                checks["before_removal"] = "Both synthetic fields matched by autofill after a fresh Astra process start."
                evidence["stage"] = "Astra password-only removal"
                run.remove_passwords(accept=True)
                checks["remove"] = "Astra reported WebView2 completion for the password-only clear."
            evidence["stage"] = "autofill after removal and restart"
            with run.start(label="after-removal"):
                run.read_password_tools(PASSWORD_OFF)
                run.autofill(keyboard, "empty")
                checks["after_removal"] = "Both fields remained empty after restart and the same trusted autofill probe."
            require(fixture.snapshot()["submitted"] == 1, "The probe unexpectedly submitted a login")
        evidence.update(status="passed", stage="complete")
    except (OSError, RuntimeError, SmokeFailure, ValueError, subprocess.SubprocessError) as error:
        evidence["reason"] = str(error)
    finally:
        report = json.dumps(evidence, indent=2)
        (out / "results.json").write_text(report + "\n", encoding="utf-8")
        print(report, flush=True)
    return int(evidence["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
