"""Observe public website surfaces in disposable Astra profiles on Windows."""

from __future__ import annotations

import argparse
import base64
import ctypes
from ctypes import wintypes
from dataclasses import dataclass, field
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit, urlunsplit
import zlib


@dataclass(frozen=True)
class Case:
    name: str
    url: str
    scenario: str
    host: str
    path: str
    markers: tuple[tuple[str, ...], ...] = ()
    document_title: str | None = None


# Each marker group requires at least one matching name under the web document.
# The direct deep links are intentionally stable and unauthenticated.
CASES = (
    Case("x", "https://x.com/NASA", "Public NASA profile", "x.com", "/nasa",
         (("NASA",), ("Followers",))),
    Case("youtube", "https://www.youtube.com/results?search_query=NASA+Artemis",
         "Public NASA Artemis search results", "youtube.com", "/results",
         (("Artemis",), ("NASA",), ("Filters", "View full playlist", "views")),
         document_title="NASA Artemis - YouTube"),
    Case("twitch", "https://www.twitch.tv/directory/category/just-chatting",
         "Just Chatting channel directory", "twitch.tv", "/directory/category/just-chatting",
         (("Just Chatting",), ("viewers",), ("Live Channels",))),
    Case("kick", "https://kick.com/category/just-chatting",
         "Just Chatting channel directory", "kick.com", "/category/just-chatting",
         (("Just Chatting",),)),
    Case("reddit", "https://www.reddit.com/r/rust/", "Public Rust community feed",
         "reddit.com", "/r/rust", (("Rust",), ("Join", "Community", "Posts"))),
    Case("discord", "https://discord.com/channels/@me", "Web client entry",
         "discord.com", "/channels/@me"),
    Case("github", "https://github.com/rust-lang/rust", "Public Rust repository and file listing",
         "github.com", "/rust-lang/rust", (("rust-lang",),)),
    Case("chatgpt", "https://chatgpt.com/", "Anonymous composer entry",
         "chatgpt.com", "/", (("Attach", "Voice"),)),
    Case("google-search", "https://www.google.com/search?q=Rust+programming+language+ownership",
         "Ownership search and result text", "google.com", "/search",
         (("Ownership",), ("Rust Programming Language", "Understanding Ownership"))),
    Case("gmail", "https://mail.google.com/mail/u/0/", "Mailbox sign-in entry",
         "mail.google.com", "/mail/u/0"),
    Case("google-drive", "https://drive.google.com/drive/u/0/my-drive", "My Drive sign-in entry",
         "drive.google.com", "/drive/u/0/my-drive"),
)

FRAME_CLASS = "AstraBrowserFrame"
DIALOG_CLASS = "#32770"
CLOSE_TITLE = "Close pages?"
CLOSE_BODY = "A page may have unsaved changes or could not be checked. Close anyway?"
CLOSE_TEXT_ID = 100
IDOK = 1
BM_CLICK = 0x00F5
WM_CLOSE = 0x0010
WM_GETTEXT = 0x000D
GW_OWNER = 4
GW_CHILD = 5
GW_HWNDNEXT = 2
SMTO_ABORTIFHUNG = 0x0002
PW_RENDERFULLCONTENT = 0x00000002


def bind(library, name, result, *arguments):
    function = getattr(library, name)
    function.restype = result
    function.argtypes = arguments
    return function


class WindowAPI:
    def __init__(self):
        self.user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        self.enum_windows = bind(self.user32, "EnumWindows", wintypes.BOOL, self.callback, wintypes.LPARAM)
        self.get_class = bind(self.user32, "GetClassNameW", ctypes.c_int, wintypes.HWND,
                              wintypes.LPWSTR, ctypes.c_int)
        self.get_pid = bind(self.user32, "GetWindowThreadProcessId", wintypes.DWORD, wintypes.HWND,
                            ctypes.POINTER(wintypes.DWORD))
        self.is_visible = bind(self.user32, "IsWindowVisible", wintypes.BOOL, wintypes.HWND)
        self.get_window = bind(self.user32, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        self.get_parent = bind(self.user32, "GetParent", wintypes.HWND, wintypes.HWND)
        self.get_dialog_item = bind(self.user32, "GetDlgItem", wintypes.HWND, wintypes.HWND, ctypes.c_int)
        self.is_enabled = bind(self.user32, "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)
        self.get_title = bind(self.user32, "GetWindowTextW", ctypes.c_int, wintypes.HWND,
                              wintypes.LPWSTR, ctypes.c_int)
        self.send_timeout = bind(self.user32, "SendMessageTimeoutW", wintypes.LPARAM, wintypes.HWND,
                                 wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM, wintypes.UINT,
                                 wintypes.UINT, ctypes.POINTER(ctypes.c_size_t))
        self.post = bind(self.user32, "PostMessageW", wintypes.BOOL, wintypes.HWND, wintypes.UINT,
                         wintypes.WPARAM, wintypes.LPARAM)

    def owned(self, hwnd: int, pid: int, class_name: str) -> bool:
        owner = wintypes.DWORD()
        name = ctypes.create_unicode_buffer(128)
        self.get_pid(hwnd, ctypes.byref(owner))
        return (owner.value == pid and self.is_visible(hwnd)
                and self.get_class(hwnd, name, len(name)) > 0
                and name.value.casefold() == class_name.casefold())

    def windows(self, pid: int, class_name: str) -> list[int]:
        frames = []

        @self.callback
        def visit(hwnd, _):
            if self.owned(hwnd, pid, class_name):
                frames.append(hwnd)
            return True

        self.enum_windows(visit, 0)
        return frames

    def frames(self, pid: int) -> list[int]:
        return self.windows(pid, FRAME_CLASS)

    def address(self, frame: int, pid: int) -> str:
        child = self.get_window(frame, GW_CHILD)
        while child:
            if self.owned(child, pid, "Edit"):
                return self.control_text(child)
            child = self.get_window(child, GW_HWNDNEXT)
        return ""

    def control_text(self, hwnd: int) -> str:
        value = ctypes.create_unicode_buffer(4096)
        result = ctypes.c_size_t()
        if self.send_timeout(hwnd, WM_GETTEXT, len(value), ctypes.addressof(value),
                             SMTO_ABORTIFHUNG, 500, ctypes.byref(result)):
            return value.value
        return ""

    def title(self, hwnd: int) -> str:
        value = ctypes.create_unicode_buffer(1024)
        self.get_title(hwnd, value, len(value))
        return value.value


# UI Automation requests only names and control types from onscreen web nodes.
# Its root is the launch-owned frame. A timed child isolates hung providers.
UIA_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$frame = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]HWND_VALUE)
if ($frame.Current.ProcessId -ne PROCESS_VALUE) { throw 'Frame ownership changed' }
$type = [Windows.Automation.AutomationElement]::ControlTypeProperty
$offscreen = [Windows.Automation.AutomationElement]::IsOffscreenProperty
$document = [Windows.Automation.PropertyCondition]::new($type, [Windows.Automation.ControlType]::Document)
$visible = [Windows.Automation.PropertyCondition]::new($offscreen, $false)
$docCondition = [Windows.Automation.AndCondition]::new($document, $visible)
$scope = [Windows.Automation.TreeScope]::Descendants
$documents = $frame.FindAll($scope, $docCondition)
$titles = [Collections.Generic.List[string]]::new()
$controls = [Collections.Generic.List[object]]::new()
for ($index = 0; $index -lt [Math]::Min(3, $documents.Count); $index++) {
    $doc = $documents[$index]
    $titles.Add($doc.Current.Name)
    $nodes = $doc.FindAll($scope, $visible)
    for ($item = 0; $item -lt [Math]::Min(250, $nodes.Count); $item++) {
        try {
            $current = $nodes[$item].Current
            $name = $current.Name
            $controlType = $current.ControlType.ProgrammaticName
            if ($name -or $controlType -eq 'ControlType.Edit') {
                $controls.Add(@{
                    name = if ($name) { $name.Substring(0, [Math]::Min(300, $name.Length)) } else { '' }
                    type = $controlType
                })
            }
        } catch [Windows.Automation.ElementNotAvailableException] {}
    }
}
ConvertTo-Json -InputObject @{ titles = $titles; nodes = $controls } -Depth 4 -Compress
"""


def accessibility(hwnd: int, pid: int, timeout: float) -> dict:
    script = UIA_SCRIPT.replace("HWND_VALUE", str(hwnd)).replace("PROCESS_VALUE", str(pid))
    command = base64.b64encode(script.encode("utf-16le")).decode("ascii")
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    try:
        output = subprocess.run(
            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", command],
            creationflags=subprocess.CREATE_NO_WINDOW, capture_output=True, timeout=timeout,
            encoding="utf-8", errors="replace", check=True,
        )
        return json.loads(output.stdout)
    except subprocess.TimeoutExpired:
        return {"error": "Accessibility read timed out"}
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        return {"error": f"Accessibility read failed ({type(error).__name__})"}


def scrub_url(value: str) -> str:
    """Record the route, omitting redirect parameters and fragments from evidence."""
    try:
        parsed = urlsplit(value)
        if parsed.scheme not in {"https", "http"} or not parsed.hostname:
            return ""
        return urlunsplit((parsed.scheme, parsed.hostname, parsed.path, "", ""))
    except ValueError:
        return ""


def matching_name(nodes: list[dict], terms: tuple[str, ...]) -> str | None:
    for term in terms:
        pattern = r"(?<!\w)" + re.escape(term) + r"(?!\w)"
        if any(re.search(pattern, node["name"], re.IGNORECASE) for node in nodes):
            return term
    return None


def outcome(case: Case, url: str, frame_title: str, ui: dict) -> tuple[str, list[str]]:
    titles = ui.get("titles", [])
    nodes = ui.get("nodes", [])
    title_nodes = [{"name": title} for title in [frame_title, *titles] if title]
    parsed = urlsplit(url)
    host = parsed.hostname or ""
    path = parsed.path.rstrip("/").casefold() or "/"

    challenge = matching_name(nodes + title_nodes, (
        "Verify you are human", "Just a moment", "Access Denied", "You've been blocked",
        "network security", "unusual traffic", "Checking your browser", "You're blocked",
        "Prove your humanity",
    ))
    if challenge:
        return "access_challenge_observed", [challenge]
    if host.startswith("consent.") and (host.endswith(".google.com") or host.endswith(".youtube.com")):
        return "consent_boundary_observed", ["Google consent route"]

    if case.name == "gmail":
        gmail_title = any(title.strip().casefold() == "gmail" for title in titles)
        sign_in = matching_name(nodes, ("Sign in",))
        has_editor = any(node.get("type") == "ControlType.Edit" for node in nodes)
        if (parsed.scheme == "https" and host == "accounts.google.com"
                and path == "/v3/signin/identifier" and gmail_title and sign_in and has_editor):
            return "auth_boundary_observed", ["Google sign-in route", "Gmail document", sign_in, "Editable control"]
        return "rendering_inconclusive", []

    if case.name == "google-drive":
        drive_sign_in = (
            parsed.scheme == "https" and host == "accounts.google.com"
            and path == "/v3/signin/identifier"
            and any(title.strip().casefold() == "google drive: sign-in" for title in titles)
        )
        if drive_sign_in and matching_name(nodes, ("Sign in",)):
            return "auth_boundary_observed", ["Google Drive sign-in document", "Sign in"]
        return "rendering_inconclusive", []

    auth_host = host in {"accounts.google.com", "auth.openai.com", "auth0.openai.com"}
    auth_route = path in {"/login", "/signin", "/auth/login", "/i/flow/login"}
    site_host = host == case.host or host.endswith("." + case.host)
    if case.name == "x" and host in {"twitter.com", "www.twitter.com"}:
        site_host = True
    if case.name == "reddit" and host in {"reddit.com", "www.reddit.com"}:
        auth_route = auth_route or path == "/account/login"
    auth_marker = matching_name(nodes + title_nodes, (
        "Sign in", "Log in", "Email or Phone Number", "Welcome back", "Choose an account",
    ))
    if auth_host or (site_host and auth_route):
        signals = ["Sign-in route"]
        if auth_marker:
            signals.append(auth_marker)
        return "auth_boundary_observed", signals

    if not site_host or path != case.path:
        return "rendering_inconclusive", []

    # The scrubbed search route omits the query, so require evidence from the document.
    if case.document_title is not None and case.document_title not in titles:
        return "rendering_inconclusive", []

    if case.name == "kick":
        if parsed.scheme != "https" or host not in {"kick.com", "www.kick.com"}:
            return "rendering_inconclusive", []
        category = matching_name(nodes, case.markers[0])
        viewer_count = re.compile(
            r"(?<!\w)[0-9]+(?:[.,\s][0-9]+)*\s*[KMB]?\s+viewers?\b", re.IGNORECASE
        )
        has_viewers = any(viewer_count.search(node["name"]) for node in nodes)
        signals = [category] if category else []
        if has_viewers:
            signals.append("Numeric viewer count")
        if category and has_viewers:
            return "public_surface_observed", signals
        return "rendering_inconclusive", signals

    if case.name == "discord":
        detected = any(node["name"].strip().casefold() == "discord app detected" for node in nodes)
        continuation = any(
            node.get("type") in {"ControlType.Button", "ControlType.Hyperlink"}
            and node["name"].strip().casefold() == "continue in browser"
            for node in nodes
        )
        if detected and continuation:
            return "external_app_prompt_observed", ["Discord App Detected", "Continue in Browser"]

    if not case.markers and auth_marker:
        return "auth_boundary_observed", [auth_marker]

    marker_hits = [matching_name(nodes, terms) for terms in case.markers]
    signals = [hit for hit in marker_hits if hit]
    if case.name == "github":
        link_names = {node["name"].strip().casefold() for node in nodes
                      if node.get("type") == "ControlType.Hyperlink"}
        for entry, kind in (("Cargo.toml", "File"), ("README.md", "File"), ("compiler", "Directory")):
            if {entry.casefold(), f"{entry}, ({kind})".casefold()} & link_names:
                signals.append(f"{entry} link")
                break
        else:
            return "rendering_inconclusive", signals
    if case.name == "chatgpt":
        prompt_names = ("What can I help with", "Where should we begin", "Ask anything",
                        "Ask ChatGPT", "Message ChatGPT", "ChatGPT Prompt")
        editors = [node for node in nodes if node.get("type") == "ControlType.Edit"]
        composer = matching_name(editors, prompt_names)
        # A contenteditable prompt can have an empty UIA name and a nearby heading.
        if not composer and any(not node["name"].strip() for node in editors):
            composer = matching_name(nodes, prompt_names)
        if not composer:
            return "rendering_inconclusive", signals
        signals.extend((composer, "Editable control"))
    if case.markers and all(marker_hits):
        return "public_surface_observed", signals
    return "rendering_inconclusive", signals


class BitmapInfo(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("width", wintypes.LONG), ("height", wintypes.LONG),
                ("planes", wintypes.WORD), ("bits", wintypes.WORD), ("compression", wintypes.DWORD),
                ("image_size", wintypes.DWORD), ("x_density", wintypes.LONG), ("y_density", wintypes.LONG),
                ("colors", wintypes.DWORD), ("important_colors", wintypes.DWORD)]


def png_chunk(kind: bytes, data: bytes) -> bytes:
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def capture_owned_window(hwnd: int, pid: int, destination: Path) -> dict:
    ui = WindowAPI()
    if not ui.owned(hwnd, pid, FRAME_CLASS):
        raise OSError("Frame ownership changed")
    get_rect = bind(ui.user32, "GetWindowRect", wintypes.BOOL, wintypes.HWND, ctypes.POINTER(wintypes.RECT))
    print_window = bind(ui.user32, "PrintWindow", wintypes.BOOL, wintypes.HWND, wintypes.HDC, wintypes.UINT)
    set_dpi = bind(ui.user32, "SetThreadDpiAwarenessContext", wintypes.HANDLE, wintypes.HANDLE)
    set_dpi(-4)  # Per-monitor aware v2, so the capture uses physical window pixels.
    rect = wintypes.RECT()
    if not get_rect(hwnd, ctypes.byref(rect)):
        raise OSError("Could not read frame bounds")
    width, height = rect.right - rect.left, rect.bottom - rect.top
    if not (0 < width <= 5120 and 0 < height <= 5120):
        raise OSError("Unexpected frame dimensions")
    gdi = ctypes.WinDLL("gdi32", use_last_error=True)
    make_dc = bind(gdi, "CreateCompatibleDC", wintypes.HDC, wintypes.HDC)
    delete_dc = bind(gdi, "DeleteDC", wintypes.BOOL, wintypes.HDC)
    make_dib = bind(gdi, "CreateDIBSection", wintypes.HBITMAP, wintypes.HDC,
                    ctypes.POINTER(BitmapInfo), wintypes.UINT, ctypes.POINTER(ctypes.c_void_p),
                    wintypes.HANDLE, wintypes.DWORD)
    select = bind(gdi, "SelectObject", wintypes.HANDLE, wintypes.HDC, wintypes.HANDLE)
    delete_object = bind(gdi, "DeleteObject", wintypes.BOOL, wintypes.HANDLE)
    flush = bind(gdi, "GdiFlush", wintypes.BOOL)
    dc = make_dc(None)
    bitmap = old = None
    try:
        if not dc:
            raise OSError("Could not create capture context")
        bits = ctypes.c_void_p()
        info = BitmapInfo(ctypes.sizeof(BitmapInfo), width, -height, 1, 32)
        bitmap = make_dib(dc, ctypes.byref(info), 0, ctypes.byref(bits), None, 0)
        if not bitmap or not bits.value:
            raise OSError("Could not create capture bitmap")
        old = select(dc, bitmap)
        if not old or old == ctypes.c_void_p(-1).value:
            old = None
            raise OSError("Could not select capture bitmap")
        if not ui.owned(hwnd, pid, FRAME_CLASS) or not print_window(hwnd, dc, PW_RENDERFULLCONTENT):
            raise OSError("Window-only capture was unavailable")
        flush()
        bgra = ctypes.string_at(bits, width * height * 4)
    finally:
        if old:
            select(dc, old)
        if bitmap:
            delete_object(bitmap)
        if dc:
            delete_dc(dc)

    # DIB data is BGRA with unspecified alpha. Write scanlines as opaque RGB.
    rgb = bytearray(width * height * 3)
    rgb[0::3], rgb[1::3], rgb[2::3] = bgra[2::4], bgra[1::4], bgra[0::4]
    stride = width * 3
    scanlines = b"".join(b"\0" + rgb[offset:offset + stride] for offset in range(0, len(rgb), stride))
    png = (b"\x89PNG\r\n\x1a\n"
           + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
           + png_chunk(b"IDAT", zlib.compress(scanlines, 6)) + png_chunk(b"IEND", b""))
    destination.write_bytes(png)
    return {"file": destination.name, "width": width, "height": height}


def capture(hwnd: int, pid: int, destination: Path) -> dict:
    try:
        result = subprocess.run([sys.executable, __file__, "--_capture", str(hwnd), str(pid), destination],
                                capture_output=True, check=True, timeout=8)
        return json.loads(result.stdout)
    except subprocess.TimeoutExpired:
        return {"error": "Window-only capture timed out"}
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        return {"error": f"Window-only capture failed ({type(error).__name__})"}


def profile_marker(path: Path) -> bool:
    info = path.lstat()
    return (stat.S_ISREG(info.st_mode) and info.st_size == 0
            and not info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT)


@dataclass
class CloseFixture:
    profile: Path
    identity: os.stat_result
    frame: int | None = None
    evidence: dict = field(default_factory=lambda: {"shown": False, "click_posted": False, "accepted": False})

    def owns_profile(self) -> bool:
        try:
            folder = self.profile / "profiles" / "Default"
            return (self.profile.parent == Path(tempfile.gettempdir()).resolve()
                    and self.profile.name.startswith("astra-web-test-")
                    and self.profile.resolve(strict=True) == self.profile
                    and os.path.samestat(self.identity, self.profile.stat())
                    and folder.resolve(strict=True) == folder
                    and profile_marker(self.profile / ".astra-data-v1")
                    and profile_marker(folder / ".astra-profile-v1"))
        except OSError:
            return False

    def observe(self, api: WindowAPI, pid: int):
        if self.frame is None or self.evidence["click_posted"] or not api.owned(self.frame, pid, FRAME_CLASS):
            return
        dialogs = [hwnd for hwnd in api.windows(pid, DIALOG_CLASS)
                   if api.get_window(hwnd, GW_OWNER) == self.frame and api.title(hwnd) == CLOSE_TITLE]
        if len(dialogs) != 1:
            return
        dialog = dialogs[0]
        message = api.get_dialog_item(dialog, CLOSE_TEXT_ID)
        if (not message or not api.owned(message, pid, "Edit") or api.get_parent(message) != dialog
                or api.control_text(message) != CLOSE_BODY):
            return
        self.evidence.update(shown=True, title=CLOSE_TITLE, message=CLOSE_BODY)
        button = api.get_dialog_item(dialog, IDOK)
        if (not button or not api.owned(button, pid, "Button") or api.get_parent(button) != dialog
                or api.control_text(button) != "Yes" or not api.is_enabled(button)):
            return
        if self.owns_profile() and api.owned(dialog, pid, DIALOG_CLASS) and api.owned(button, pid, "Button"):
            self.evidence["click_posted"] = bool(api.post(button, BM_CLICK, 0, 0))


def stop_trial(api: WindowAPI, process: subprocess.Popen, fixture: CloseFixture | None = None) -> str:
    if process.poll() is not None:
        return "already_exited"
    frames = api.frames(process.pid)
    close_sent = set()
    for frame in frames:
        if api.owned(frame, process.pid, FRAME_CLASS) and api.post(frame, WM_CLOSE, 0, 0):
            close_sent.add(frame)
    if fixture and frames == [fixture.frame] and fixture.frame in close_sent:
        deadline = time.monotonic() + 8
        while process.poll() is None and time.monotonic() < deadline:
            fixture.observe(api, process.pid)
            time.sleep(0.08)
        if process.poll() is not None:
            fixture.evidence["accepted"] = fixture.evidence["click_posted"] and process.returncode == 0
            return "closed"
    else:
        try:
            process.wait(timeout=8)
            return "closed"
        except subprocess.TimeoutExpired:
            pass
    process.kill()
    process.wait(timeout=5)
    return "terminated_trial_process"


def clean_profile(profile: Path) -> str | None:
    end = time.monotonic() + 8
    while time.monotonic() < end:
        try:
            shutil.rmtree(profile)
            return None
        except FileNotFoundError:
            return None
        except OSError:
            time.sleep(0.3)
    return str(profile)


def trial(api: WindowAPI, exe: Path, case: Case, directory: Path, timeout: float, settle: float,
          confirm_close_for_public_fixture: bool = False) -> dict:
    result = {"site": case.name, "scenario": case.scenario, "requested_url": case.url,
              "outcome": "frame_timeout", "signals": []}
    profile = Path(tempfile.mkdtemp(prefix="astra-web-test-")).resolve()
    fixture = None
    process = None
    start = time.monotonic()
    try:
        if confirm_close_for_public_fixture:
            fixture = CloseFixture(profile, profile.stat())
            result["close_confirmation"] = fixture.evidence
        process = subprocess.Popen([exe, "--data-dir", profile, "--no-first-run", "--no-restore",
                                    "--size", "1280x800", case.url], cwd=profile)
        deadline = start + timeout
        frame = None
        next_read = start + settle
        while time.monotonic() < deadline and process.poll() is None:
            frames = api.frames(process.pid)
            if frames and time.monotonic() >= next_read:
                frame = frames[0]
                if fixture and fixture.frame is None:
                    fixture.frame = frame
                url = scrub_url(api.address(frame, process.pid))
                title = api.title(frame)
                probe_timeout = max(0.2, min(5, deadline - time.monotonic()))
                ui = accessibility(frame, process.pid, probe_timeout)
                current_url = scrub_url(api.address(frame, process.pid))
                result.update(address=current_url, frame_title=api.title(frame),
                              document_titles=ui.get("titles", []), observed_node_count=len(ui.get("nodes", [])))
                if ui.get("error"):
                    result["accessibility_error"] = ui["error"]
                else:
                    result.pop("accessibility_error", None)
                if url == current_url:
                    status, signals = outcome(case, url, title, ui)
                    result.update(outcome=status, signals=signals)
                    if status != "rendering_inconclusive":
                        break
                else:
                    result.update(outcome="rendering_inconclusive", signals=[])
                next_read = time.monotonic() + 2
            time.sleep(0.2)

        result["observation_seconds"] = round(time.monotonic() - start, 2)
        if process.poll() is not None:
            result.update(outcome="process_exited", exit_code=process.returncode, signals=[])
        elif frame and api.owned(frame, process.pid, FRAME_CLASS):
            result["screenshot"] = capture(frame, process.pid, directory / f"{case.name}.png")
        return result
    except OSError as error:
        result.update(outcome="trial_error", error=str(error), signals=[])
        return result
    finally:
        if process is not None:
            result["shutdown"] = stop_trial(api, process, fixture)
        retained = clean_profile(profile)
        if retained:
            result["profile_cleanup_error"] = retained


def main() -> int:
    if len(sys.argv) == 5 and sys.argv[1] == "--_capture":
        print(json.dumps(capture_owned_window(int(sys.argv[2]), int(sys.argv[3]), Path(sys.argv[4]))))
        return 0

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path("target/release/astra.exe"))
    parser.add_argument("--output", type=Path, default=Path("out/website-tests"), help="Parent report directory")
    parser.add_argument("--site", action="append", choices=[case.name for case in CASES],
                        help="Select a case. Repeat to select multiple cases. Defaults to all.")
    parser.add_argument("--timeout", type=float, default=24, help="Observation limit per site in seconds")
    parser.add_argument("--settle", type=float, default=5, help="Seconds before the first observation")
    parser.add_argument("--confirm-close-for-public-fixture", action="store_true",
                        help="Record and accept Astra's exact unsaved-changes warning in owned disposable trials")
    parser.add_argument("--list", action="store_true", help="List the fixed public scenarios without launching")
    args = parser.parse_args()
    cases = [case for case in CASES if not args.site or case.name in args.site]
    if args.list:
        for case in cases:
            print(f"{case.name:14} {case.scenario}  {case.url}")
        return 0
    if os.name != "nt":
        parser.error("Astra website tests require a Windows desktop session")
    if not 0 < args.settle < args.timeout:
        parser.error("--timeout must be greater than --settle, which must be positive")
    exe = args.exe.resolve()
    if not exe.is_file() or exe.suffix.casefold() != ".exe":
        parser.error(f"Specify a built Astra executable with --exe. Checked {exe}")

    api = WindowAPI()
    started = datetime.now(timezone.utc)
    directory = args.output.resolve() / started.strftime("%Y%m%dT%H%M%S.%fZ")
    directory.mkdir(parents=True)
    report_path = directory / "report.json"
    with exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    runner_digest = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    report = {"started_utc": started.isoformat(), "executable": str(exe), "sha256": digest,
              "runner_sha256": runner_digest,
              "requested_window_size": "1280x800", "timeout_seconds": args.timeout,
              "settle_seconds": args.settle, "results": []}
    for case in cases:
        result = trial(api, exe, case, directory, args.timeout, args.settle, args.confirm_close_for_public_fixture)
        report["results"].append(result)
        report_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"{case.name:14} {result['outcome']}", flush=True)
    print(report_path)
    observed = {"public_surface_observed", "auth_boundary_observed", "access_challenge_observed",
                "consent_boundary_observed", "external_app_prompt_observed"}
    return int(any(result["outcome"] not in observed or result.get("profile_cleanup_error")
                   or result.get("screenshot", {}).get("error") for result in report["results"]))


if __name__ == "__main__":
    sys.exit(main())
