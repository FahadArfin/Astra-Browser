"""Verify cross-process Windows OLE drops against the exact hosted candidate.

Run only from the foreground scope of the verified Windows desktop workflow:
    python -B tests/ole_drop_live.py --exe candidate/astra.exe --out out/desktop/ole-drop
"""

import argparse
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
import secrets
import subprocess
import sys
import threading
import time
from urllib.parse import parse_qs, urlsplit

from features import FeatureRun, GW_OWNER
from msaa_live import ROLE_PAGE_TAB, client_for, require
from smoke import Browser, SmokeFailure, WM_GETTEXT, bind, win_error
from wheel_live import Input, MouseInput
from wizard import disposable_workspace


ROOT = Path(__file__).resolve().parents[1]
REPOSITORY = "FahadArfin/Astra-Browser"
WORKFLOW_REF = f"{REPOSITORY}/.github/workflows/windows-desktop.yml@refs/heads/main"
PAGE_TITLE = "Astra OLE file target"
PROMPT_TITLE = "Open dropped link"
LIVE_ERRORS = (OSError, SmokeFailure, ValueError, subprocess.SubprocessError)

LEFT_DOWN = 0x0002
LEFT_UP = 0x0004
ABSOLUTE_MOVE = 0x8000 | 0x4000 | 0x0001  # ABSOLUTE | VIRTUALDESK | MOVE
GA_ROOT = 2
SW_MAXIMIZE = 3
WM_COMMAND = 0x0111
IDYES = 6


def require_hosted(exe, output):
    expected = {
        "GITHUB_ACTIONS": "true",
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REPOSITORY": REPOSITORY,
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_WORKFLOW_REF": WORKFLOW_REF,
        "GITHUB_JOB": "desktop",
        "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "Windows",
        "RUNNER_ARCH": "X64",
        "ImageOS": "win22",
        "ASTRA_DESKTOP_SCOPE": "foreground",
    }
    commit = os.environ.get("GITHUB_SHA", "")
    digest = os.environ.get("ASTRA_BUILD_SHA256", "")
    require(
        sys.platform == "win32" and ctypes.sizeof(w.HANDLE) == 8
        and all(os.environ.get(key) == value for key, value in expected.items())
        and re.fullmatch(r"[1-9][0-9]{0,17}", os.environ.get("GITHUB_RUN_ID", ""))
        and re.fullmatch(r"[0-9a-f]{40}", commit)
        and os.environ.get("GITHUB_WORKFLOW_SHA") == commit
        and re.fullmatch(r"[0-9a-f]{64}", digest)
        and not any(key in os.environ for key in (
            "ASTRA_DIAGNOSTIC_DESKTOP", "ASTRA_ADDRESS_TEST_STATION",
            "ASTRA_ADDRESS_TEST_PROFILE", "ASTRA_OLE_SOURCE_NONCE",
        )),
        "OLE input requires the public GitHub-hosted Windows desktop workflow on main.",
    )
    require(
        os.environ.get("GITHUB_WORKSPACE")
        and Path(os.environ["GITHUB_WORKSPACE"]).resolve(strict=True) == ROOT == Path.cwd().resolve()
        and exe == ROOT / "candidate" / "astra.exe"
        and output.is_relative_to(ROOT / "out" / "desktop"),
        "Use the verified candidate and a fresh output directory in the workflow checkout.",
    )
    with exe.open("rb") as binary:
        require(hashlib.file_digest(binary, "sha256").hexdigest() == digest,
                "The candidate changed after artifact verification.")

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    get_system_directory = bind(kernel, "GetSystemDirectoryW", w.UINT, w.LPWSTR, w.UINT)
    directory = ctypes.create_unicode_buffer(260)
    if not 0 < get_system_directory(directory, len(directory)) < len(directory):
        raise win_error("GetSystemDirectoryW")
    powershell = Path(directory.value) / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    # Validate the dedicated Windows VM outside the workflow environment variables.
    machine_check = r"""
$ErrorActionPreference = 'Stop'
$machine = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if ($machine.Manufacturer -cne 'Microsoft Corporation' -or $machine.Model -cne 'Virtual Machine' -or
    $machine.PartOfDomain -or $os.BuildNumber -cne '20348' -or $os.ProductType -ne 3 -or
    $identity.Name -ine "$($machine.Name)\runneradmin") { exit 1 }
"""
    checked = subprocess.run(
        [str(powershell), "-NoProfile", "-NonInteractive", "-Command", machine_check],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW, timeout=10, check=False,
    )
    require(checked.returncode == 0, "The dedicated Windows Server 2022 VM account was not confirmed.")
    return powershell, commit, digest


class Server(ThreadingHTTPServer):
    daemon_threads = True
    block_on_close = False

    def __init__(self, nonce):
        self.nonce = nonce
        self.page = (ROOT / "tests" / "fixtures" / "ole_drop.html").read_bytes()
        self.lock = threading.Lock()
        self.counts = Counter()
        self.drops = []
        super().__init__(("127.0.0.1", 0), Handler)

    def snapshot(self):
        with self.lock:
            return dict(self.counts), list(self.drops)

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server_port}/drop/{self.nonce}"

    @property
    def link_origin(self):
        return f"https://127.0.0.1:{self.server_port}"

    @property
    def link_url(self):
        return f"{self.link_origin}/dropped/{self.nonce}"


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(2)

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path == f"/drop/{self.server.nonce}":
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(self.server.page)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(self.server.page)
            return
        event = url.path.removeprefix("/event/")
        if event not in ("ready", "drop", "unexpected-drop") or len(url.query) > 1024:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.counts[event] += 1
            if event == "drop":
                self.server.drops.append(parse_qs(url.query, strict_parsing=True, max_num_fields=4))
        self.send_response(204)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

    def log_message(self, *_args):
        pass


@contextmanager
def fixture(nonce):
    with Server(nonce) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


class InputDesktop:
    def __init__(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        user = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, point = w.HWND, w.POINT
        self.client_rect = bind(user, "GetClientRect", w.BOOL, hwnd, ctypes.POINTER(w.RECT))
        self.to_screen = bind(user, "ClientToScreen", w.BOOL, hwnd, ctypes.POINTER(point))
        self.root = bind(user, "GetAncestor", hwnd, hwnd, w.UINT)
        self.hit = bind(user, "WindowFromPoint", hwnd, point)
        self.cursor_pos = bind(user, "GetCursorPos", w.BOOL, ctypes.POINTER(point))
        self.metric = bind(user, "GetSystemMetrics", ctypes.c_int, ctypes.c_int)
        self.send = bind(user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(Input), ctypes.c_int)
        self.show = bind(user, "ShowWindow", w.BOOL, hwnd, ctypes.c_int)
        self.async_key = bind(user, "GetAsyncKeyState", ctypes.c_short, ctypes.c_int)
        self.get_item = bind(user, "GetDlgItem", hwnd, hwnd, ctypes.c_int)
        self.open_input = bind(user, "OpenInputDesktop", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        self.close_desktop = bind(user, "CloseDesktop", w.BOOL, w.HANDLE)
        self.get_station = bind(user, "GetProcessWindowStation", w.HANDLE)
        self.thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
        self.thread = bind(kernel, "GetCurrentThreadId", w.DWORD)
        self.object_info = bind(
            user, "GetUserObjectInformationW", w.BOOL,
            w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD),
        )
        session_id = bind(kernel, "ProcessIdToSessionId", w.BOOL, w.DWORD, ctypes.POINTER(w.DWORD))
        session = w.DWORD()
        require(session_id(os.getpid(), ctypes.byref(session)) and session.value != 0,
                "The runner has no interactive Windows session.")
        self.require_active()

    def name(self, handle):
        name = ctypes.create_unicode_buffer(128)
        size = w.DWORD()
        if not handle or not self.object_info(handle, 2, name, ctypes.sizeof(name), ctypes.byref(size)):
            raise win_error("GetUserObjectInformationW")
        return name.value.casefold()

    def require_active(self):
        active = self.open_input(0, False, 1)  # DESKTOP_READOBJECTS
        if not active:
            raise win_error("OpenInputDesktop")
        try:
            require(
                self.name(self.get_station()) == "winsta0"
                and self.name(self.thread_desktop(self.thread())) == self.name(active) == "default",
                "The runner's default input desktop is unavailable.",
            )
        finally:
            self.close_desktop(active)

    def at(self, window, across=0.5, down=0.5):
        rect = w.RECT()
        if not self.client_rect(window, ctypes.byref(rect)):
            raise win_error("GetClientRect")
        require(rect.right > 0 and rect.bottom > 0, "The fixture window has no client area.")
        point = w.POINT(round(rect.right * across), round(rect.bottom * down))
        if not self.to_screen(window, ctypes.byref(point)):
            raise win_error("ClientToScreen")
        return point.x, point.y

    def root_at(self, point):
        hwnd = self.hit(w.POINT(*point))
        return self.root(hwnd, GA_ROOT) if hwnd else None

    def move(self, point, root):
        require(self.root_at(point) == root, "The planned pointer location is outside the owned fixture.")
        left, top, width, height = (self.metric(index) for index in (76, 77, 78, 79))
        x, y = point[0] - left, point[1] - top
        require(0 <= x < width and 0 <= y < height, "The owned target is outside the virtual screen.")
        # Map to the center of the physical pixel in the normalized input range.
        self.inject(MouseInput(
            dx=(2 * x + 1) * 65536 // (2 * width),
            dy=(2 * y + 1) * 65536 // (2 * height),
            flags=ABSOLUTE_MOVE,
        ))
        deadline = time.monotonic() + 1
        while self.position() != point and time.monotonic() < deadline:
            time.sleep(0.01)
        self.require_at(point, root)

    def position(self):
        actual = w.POINT()
        if not self.cursor_pos(ctypes.byref(actual)):
            raise win_error("GetCursorPos")
        return actual.x, actual.y

    def require_at(self, point, root):
        require(self.position() == point and self.root_at(point) == root,
                "The cursor did not stay over the owned fixture.")

    def inject(self, mouse):
        self.require_active()
        event = Input(mouse=mouse)
        if self.send(1, ctypes.byref(event), ctypes.sizeof(event)) != 1:
            raise win_error("SendInput")


class DragRun(FeatureRun):
    def __init__(self, args, server, workspace, powershell):
        super().__init__(args, server, workspace / "profile")
        self.input = InputDesktop()
        self.workspace = workspace
        self.powershell = powershell
        self.filename = f"astra-drop-{server.nonce}.txt"
        self.contents = f"astra-drop-{server.nonce}"
        (workspace / self.filename).write_text(self.contents, encoding="ascii")

    def source_window(self, process, kind):
        windows = []
        expected_title = f"Astra OLE source {kind} {self.fixture.nonce}"

        @self.native.enumerator
        def visit(window, _):
            if self.native.pid(window) == process.pid and self.native.visible(window):
                title = ctypes.create_unicode_buffer(128)
                self.native.window_title(window, title, len(title))
                if title.value == expected_title:
                    windows.append(window)
            return True

        if process.poll() is not None:
            raise SmokeFailure(f"The {kind} drag source exited with code {process.returncode}.")
        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return windows[0] if len(windows) == 1 else None

    def wait_source(self, process, marker):
        def read():
            if marker.is_file():
                text = marker.read_text(encoding="ascii")
                if text:
                    return text
            require(process.poll() is None, "The OLE drag source exited before the drag completed.")
            return None

        return self.wait(f"the external {marker.name} marker", read)

    def drag(self, kind, point, allowed_effect, evidence):
        x, y = self.input.at(self.frame, 0.66, 0.68)
        command = [
            str(self.powershell), "-NoProfile", "-NonInteractive", "-STA", "-File",
            str(ROOT / "tests" / "ole_drag_source.ps1"), "-Kind", kind,
            "-Nonce", self.fixture.nonce, "-Work", str(self.workspace),
            "-Port", str(self.fixture.server_port), "-X", str(x), "-Y", str(y),
        ]
        env = dict(os.environ, ASTRA_OLE_SOURCE_NONCE=self.fixture.nonce)
        log = self.args.out / f"source-{kind}.log"
        with log.open("xb") as stream:
            source = subprocess.Popen(
                command, stdin=subprocess.DEVNULL, stdout=stream, stderr=subprocess.STDOUT,
                env=env, creationflags=subprocess.CREATE_NO_WINDOW,
            )
        held = False
        try:
            require(source.pid != self.browser.process.pid, "The drag source must be a separate process.")
            source_window = self.wait("the independent WinForms drag source", lambda: self.source_window(source, kind))
            start = self.input.at(source_window)
            self.browser.require_owned(self.frame)
            require(self.input.root_at(point) == self.frame, "The Astra drop target is occluded.")
            require(not any(self.input.async_key(key) & 0x8000 for key in (1, 2, 0x10, 0x11, 0x12)),
                    "The input desktop already has a mouse button or modifier held.")
            evidence.update(source_pid=source.pid, astra_pid=self.browser.process.pid, drop_point=point)
            self.input.move(start, source_window)
            self.input.inject(MouseInput(flags=LEFT_DOWN))
            held = True
            source_pid = self.wait_source(source, self.workspace / f"{kind}-started")
            require(source_pid == str(source.pid), "The drag did not start in the owned source process.")
            self.browser.require_owned(self.frame)
            self.input.move(point, self.frame)
            feedback = self.wait_source(source, self.workspace / f"{kind}-feedback")
            require(feedback == str(allowed_effect), f"Unexpected OLE drag effect {feedback!r}.")
            self.input.require_at(point, self.frame)
            self.input.inject(MouseInput(flags=LEFT_UP))
            held = False
            require(source.wait(timeout=8) == 0, f"The {kind} OLE source did not finish cleanly.")
            effect = int((self.workspace / f"{kind}-result").read_text(encoding="ascii"))
            require(effect == allowed_effect, f"OLE did not return the accepted effect for the {kind} drop.")
            evidence.update(ole_feedback=int(feedback), ole_drop_effect=effect)
        finally:
            try:
                if held:
                    # Releasing an injected button is necessary even if the target changed.
                    self.input.inject(MouseInput(flags=LEFT_UP))
            finally:
                if source.poll() is None:
                    source.kill()
                    source.wait(timeout=5)

    def tabs(self):
        with client_for(self, self.frame) as client:
            return [client.location(child) for child in client.children()
                    if client.integer(13, "accRole", child) == ROLE_PAGE_TAB]

    def file_drop(self, evidence):
        self.drag("file", self.input.at(self.frame), 1, evidence)
        expected = {
            "name": [self.filename], "content": [self.contents],
            "count": ["1"], "visible": ["true"],
        }
        self.wait(
            "file name and content from a trusted DOM drop and its visible result",
            lambda: self.fixture.snapshot()[1] == [expected]
            and self.browser.state(self.frame) == (f"Dropped {self.filename} — Astra", self.fixture.url),
        )
        require(self.fixture.snapshot()[0] == {"ready": 1, "drop": 1} and len(self.tabs()) == 1,
                "The file drop navigated the tab or produced unexpected callbacks.")
        evidence.update(trusted_dragover=True, trusted_drop=True, matching_file_content=True,
                        visible_document_result=True, visible_window_title=f"Dropped {self.filename} — Astra",
                        tab_count=1)

    def link_drop(self, evidence):
        tabs = self.tabs()
        require(len(tabs) == 1 and self.browser.state(self.frame)[1] == self.fixture.url,
                "The native strip must still show only the loopback tab before the link drop.")
        left, top, width, height = tabs[0]
        require(width > 0 and height > 0, "The original tab has no visible bounds.")
        self.drag("link", (left + width // 2, top + height // 2), 4, evidence)
        dialog = self.dialog(PROMPT_TITLE)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                "The link confirmation is not an owned Win32 dialog.")
        require(len(self.tabs()) == 1 and self.browser.state(self.frame)[1] == self.fixture.url,
                "The link changed the browser before confirmation.")
        text = []
        control = self.child(dialog, "Static")
        while control:
            buffer = ctypes.create_unicode_buffer(1024)
            self.browser.send(control, WM_GETTEXT, len(buffer), buffer)
            text.append(buffer.value)
            control = self.child(dialog, "Static", after=control)
        require(f"Open this dropped link in a new tab?\n\n{self.fixture.link_origin}" in
                [value.replace("\r\n", "\n") for value in text], "The dialog did not show the canonical loopback origin.")
        button = self.input.get_item(dialog, IDYES)
        require(button and self.class_name(button) == "Button", "The Yes button is missing.")
        self.browser.post(dialog, WM_COMMAND, IDYES, button)
        self.wait(
            "the confirmed link address in a new native tab",
            lambda: dialog not in self.windows() and len(self.tabs()) == 2
            and self.browser.state(self.frame)[1] == self.fixture.link_url,
        )
        evidence.update(owned_native_prompt=True, confirmed_origin=self.fixture.link_origin,
                        visible_created_tab=True, address=self.fixture.link_url, tab_count=2)

    def run(self, checks):
        self.browser = Browser(
            self.native, self.args.exe, self.profile, self.args.out, restore=False,
            launch_args=("--no-address-menu-clipboard", self.fixture.url),
        )
        try:
            self.frame = self.wait("Astra's native frame", self.first_frame)
            self.browser.require_owned(self.frame)
            self.input.show(self.frame, SW_MAXIMIZE)
            self.wait(
                "the loopback WebView2 target",
                lambda: self.fixture.snapshot()[0] == {"ready": 1}
                and self.browser.state(self.frame) == (f"{PAGE_TITLE} — Astra", self.fixture.url),
            )
            for name, verify in (("file", self.file_drop), ("link", self.link_drop)):
                evidence = checks[name] = {"status": "failed"}
                try:
                    verify(evidence)
                except LIVE_ERRORS as error:
                    evidence["failure"] = str(error)
                else:
                    evidence["status"] = "passed"
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    try:
        args.exe, args.out = args.exe.resolve(), args.out.resolve()
        powershell, commit, digest = require_hosted(args.exe, args.out)
        args.out.mkdir(parents=True, exist_ok=False)
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        parser.error(str(error))

    args.timeout = 10
    evidence = {"status": "failed", "sha256": digest, "commit": commit, "checks": {}}
    try:
        with disposable_workspace() as workspace, fixture(secrets.token_hex(12)) as server:
            DragRun(args, server, workspace, powershell).run(evidence["checks"])
    except LIVE_ERRORS as error:
        evidence["failure"] = str(error)
    else:
        if all(evidence["checks"][name]["status"] == "passed" for name in ("file", "link")):
            evidence["status"] = "passed"
    result = json.dumps(evidence, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result, flush=True)
    return int(evidence["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
