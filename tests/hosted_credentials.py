"""Verify Astra's password-saving consent, WebView2 Save, and removal on a hosted VM."""

from collections import Counter
from contextlib import ExitStack, contextmanager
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
import traceback
from urllib.parse import urlencode, urlsplit

from credential_storage_live import CredentialRun
from features import IDOK, WM_COMMAND
from hosted_credential_prompt import save_prompt
from hosted_display import Preferences, hosted
from keyboard_nav import GuiThreadInfo
from msaa_live import require
from origin_live import DC_HASDEFID, DM_GETDEFID, GW_OWNER, IDCANCEL, PASSWORD_OFF, PASSWORD_TOOLS
from permissions_live import HostedPermissionInput
from smoke import SmokeFailure, bind
from wheel_live import GA_ROOT, Input as PointerInput, MouseInput, WheelInput
from msaa_live import click_main_menu
from wizard import WM_CHAR, disposable_workspace


USERNAME = "astra-fixture@example.invalid"
PASSWORD = "Astra-Public-Test-Only-42"
TITLE = "Astra synthetic credential form"
SAVING_TITLE = "WebView2 password saving"
PASSWORD_ON = "WebView2 password autosave is on. General autofill is off."
SAVING_ENABLED = "WebView2 password saving is on for this Astra profile."
SAVING_DISABLED = ("WebView2 password saving is off for this Astra profile. "
                   "Previously saved passwords can still autofill until you remove them.")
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
        target = urlsplit(self.path)
        if target.path == "/login" and re.fullmatch(r"visit=[1-9][0-9]*", target.query):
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


class HostedRun(CredentialRun):
    profile_name = "Default"
    form_visits = 0

    def find_surface(self, window_class, *, title=None, exclude=None):
        name = ctypes.create_unicode_buffer(256)
        caption = ctypes.create_unicode_buffer(512)
        for hwnd in self.windows():
            if hwnd == exclude or not self.browser.owns(hwnd):
                continue
            # A transient native popup can disappear after EnumWindows returns.
            if not self.native.class_name(hwnd, name, len(name)) or name.value != window_class:
                continue
            if title is not None and (
                not self.native.window_title(hwnd, caption, len(caption)) or caption.value != title
            ):
                continue
            if self.browser.owns(hwnd) and self.native.visible(hwnd):
                return hwnd
        return None

    def dialog(self, title):
        def find_dialog():
            hwnd = self.find_surface("#32770", title=title)
            if not hwnd:
                return None
            owner = self.get_window(hwnd, GW_OWNER)
            if not self.browser.owns(hwnd):
                return None
            require(owner == self.frame, f"{title!r} is not a native modal owned by the fixture window")
            return hwnd

        return self.wait(repr(title), find_dialog)

    def open_password_tools(self):
        def choose(mnemonic, exclude=None):
            hwnd = self.find_surface("#32768", exclude=exclude)
            if not hwnd:
                return None
            try:
                self.browser.post(hwnd, WM_CHAR, ord(mnemonic), 1)
            except (OSError, SmokeFailure):
                self.browser.ensure_running()
                if self.browser.owns(hwnd):
                    raise
                return None
            return hwnd

        click_main_menu(self.browser, self.frame)
        main = self.wait("Astra's main menu", lambda: choose("o"))  # T&ools
        self.wait("Astra's Tools submenu", lambda: choose("w", exclude=main))  # Pass&words and autofill
        return self.dialog(PASSWORD_TOOLS)

    def set_password_saving(self, *, enabled, accept=True):
        verb = "Turn on" if enabled else "Turn off"
        before = self.browser.state(self.frame), self.tab_count()
        self.select_row(self.open_password_tools(), f"{verb} WebView2 password saving…")
        prompt = self.dialog(SAVING_TITLE)
        text = self.detail(prompt)
        scope = "every website in this profile" if enabled else "previously saved passwords"
        require(text.startswith(f"{verb} WebView2 password saving for the Astra profile {self.profile_name}?")
                and scope in text, "The consent confirmation omitted the profile or effect")
        require(self.scalar(prompt, DM_GETDEFID) == ((DC_HASDEFID << 16) | IDCANCEL),
                "The password saving confirmation does not default to No")
        self.browser.post(prompt, WM_COMMAND, IDOK if accept else IDCANCEL)
        self.wait("the password saving confirmation to close", lambda: prompt not in self.windows())
        if accept:
            result = self.dialog(SAVING_TITLE)
            require(self.detail(result) == (SAVING_ENABLED if enabled else SAVING_DISABLED),
                    "Astra did not confirm the WebView2 password-saving change")
            self.close_dialog(result)
        else:
            self.close_dialog(self.dialog(PASSWORD_TOOLS))
        require(self.browser.frames() == [self.frame]
                and (self.browser.state(self.frame), self.tab_count()) == before,
                "Changing password saving altered the current browsing context")

    def open_form(self):
        before = self.fixture.snapshot()
        self.form_visits += 1
        url = f"{self.fixture.login}?visit={self.form_visits}"
        self.browser.navigate(self.frame, url)
        self.wait("the secure loopback credential form", lambda: (
            self.fixture.snapshot()["ready"] == before["ready"] + 1
            and self.browser.state(self.frame) == (f"{TITLE} — Astra", url)))
        return before

    def hold_broker(self, handles):
        expected = self.profile / "profiles" / "Default" / "WebView2"
        pid = self.wait("the owned WebView2 broker for the disposable profile", lambda: self.webview_child(expected))
        return pid, handles.enter_context(broker_lifetime(pid))

    def save_synthetic_login(self, keyboard, broker_pid, checks):
        enter_field(self.fixture, keyboard, self.browser, self.frame, "username", USERNAME)
        enter_field(self.fixture, keyboard, self.browser, self.frame, "password", PASSWORD)
        keyboard.click(self.browser, self.frame, "submit")

        def completed():
            events = self.fixture.snapshot()
            require(not (events["rejected"] or events["untrusted"]), "The fixture rejected the sign-in event")
            return (events["trusted-submit"] == events["submitted"] == events["complete-shown"] == 1
                    and self.browser.state(self.frame) == (
                        "Synthetic sign-in complete — Astra", f"http://{self.fixture.authority}/complete"))

        self.wait("the exact trusted login and its successful navigation", completed)
        checks["trusted_submit"] = "Native input submitted the exact synthetic login and displayed the success page."
        require(save_prompt(self.frame, self.browser.process.pid, broker_pid) == "save invoked",
                "WebView2 did not accept the save action")
        # Keep the controller alive briefly after Invoke so WebView2 can commit the save.
        time.sleep(0.8)

    def autofill(self, keyboard, expected):
        before = self.open_form()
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
    if exe.resolve(strict=True) != exe or not exe.is_file():
        raise SystemExit("The exact Astra candidate is required")
    candidate_hash = digest(exe)
    if candidate_hash != env["ASTRA_BUILD_SHA256"]:
        raise SystemExit("The Astra candidate changed after verification")
    out = root / "out/desktop/credentials"
    out.mkdir(parents=True, exist_ok=False)
    evidence = {"status": "failed", "sha256": candidate_hash, "commit": env["GITHUB_SHA"], "checks": {}}
    checks = evidence["checks"]
    try:
        evidence["stage"] = "hosted input desktop"
        Preferences()  # The hosted foreground session must exist. No settings are changed.
        keyboard = DesktopInput()
        with disposable_workspace() as scratch, loopback() as fixture:
            data = scratch / "credential-profile"
            run = HostedRun(SimpleNamespace(exe=exe, out=out, timeout=10), fixture, data)
            with ExitStack() as broker_handles:
                evidence["stage"] = "fresh Astra profile password-saving consent"
                with run.start(label="save"):
                    run.read_password_tools(PASSWORD_OFF)
                    run.set_password_saving(enabled=True, accept=False)
                    run.read_password_tools(PASSWORD_OFF)
                    run.set_password_saving(enabled=True)
                    run.read_password_tools(PASSWORD_ON)
                    checks["consent"] = "The Start-page Tools flow defaulted to No, preserved Off when declined, and confirmed On when accepted."
                    evidence["stage"] = "Astra synthetic sign-in and WebView2 Save prompt"
                    run.open_form()
                    broker, broker_closed = run.hold_broker(broker_handles)
                    run.save_synthetic_login(keyboard, broker, checks)
                    checks["save"] = "Invoked the native WebView2 Save prompt owned by the disposable Astra session."
                require(broker_closed(), "The WebView2 broker stayed alive before the autofill restart")
            with ExitStack() as broker_handles:
                evidence["stage"] = "persisted saving consent and autofill after restart"
                with run.start(label="before-removal"):
                    run.read_password_tools(PASSWORD_ON)
                    run.autofill(keyboard, "matched")
                    _, broker_closed = run.hold_broker(broker_handles)
                    checks["before_removal"] = "Astra kept saving On and autofilled both synthetic fields after a full restart."
                    evidence["stage"] = "turn saving off from the live tab"
                    run.set_password_saving(enabled=False)
                    run.read_password_tools(PASSWORD_OFF)
                    run.autofill(keyboard, "matched")
                    checks["opt_out"] = "Astra confirmed saving Off while the existing synthetic login still autofilled."
                    evidence["stage"] = "Astra password-only removal"
                    run.remove_passwords(accept=True)
                    checks["remove"] = "Astra reported WebView2 completion for the password-only clear."
                require(broker_closed(), "The WebView2 broker stayed alive before the removal restart")
            evidence["stage"] = "autofill after removal and restart"
            with run.start(label="after-removal"):
                run.read_password_tools(PASSWORD_OFF)
                run.autofill(keyboard, "empty")
                checks["after_removal"] = "Astra kept saving Off, and both fields remained empty on the same trusted probe after restart."
            require(fixture.snapshot()["submitted"] == 1, "The probe unexpectedly submitted a login")
        evidence.update(status="passed", stage="complete")
    except (OSError, RuntimeError, SmokeFailure, ValueError, subprocess.SubprocessError) as error:
        evidence["reason"] = str(error)
        evidence["failure_location"] = [
            f"{Path(frame.filename).name}:{frame.lineno} in {frame.name}"
            for frame in traceback.extract_tb(error.__traceback__)
        ]
    finally:
        report = json.dumps(evidence, indent=2)
        (out / "results.json").write_text(report + "\n", encoding="utf-8")
        print(report, flush=True)
    return int(evidence["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
