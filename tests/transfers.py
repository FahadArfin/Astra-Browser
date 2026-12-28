"""Verify PDF viewing, text upload, and optional download in a disposable Astra profile.

    python tests/transfers.py --exe target/release/astra.exe --out out/transfers

All transfers use IPv4 loopback. Add --test-local-download to test the default
download flow against a single disposable file in a verified local Downloads folder.
Use --test-download-continuity on an isolated desktop to check the native
close guard against a download that is still receiving a response.
"""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from email import policy
from email.parser import BytesParser
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import stat
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit
from uuid import UUID

from closing import IDCANCEL, IDOK, WM_COMMAND
from features import FeatureRun, GW_OWNER, powershell
from isolated_checks import check_desktop
from smoke import PW_RENDERFULLCONTENT, WM_CLOSE, WM_GETTEXT, Smoke, SmokeFailure, bind, win_error
from wheel_live import IsolatedWheel
from wizard import TDM_CLICK_BUTTON


TRANSFER_ERRORS = (OSError, SmokeFailure, subprocess.SubprocessError)
PDF_COLORS = ((211, 71, 113), (19, 131, 160))
UPLOAD_NAME = "astra-transfer.txt"
DOWNLOADS_ID = UUID("374de290-123f-4565-9164-39c4925e467b")
UNSAFE_FILE_ATTRIBUTES = (
    stat.FILE_ATTRIBUTE_REPARSE_POINT | stat.FILE_ATTRIBUTE_OFFLINE
    | 0x00040000 | 0x00080000 | 0x00100000 | 0x00400000  # Recall or cloud pinning.
)
WAIT_OPTION = "Wait for downloads in progress, then review closing"
DOWNLOAD_PREFIX = 32 * 1024


class DownloadUnavailable(Exception):
    pass


def local_downloads():
    shell = ctypes.WinDLL("shell32", use_last_error=True)
    ole = ctypes.WinDLL("ole32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    cloud = ctypes.WinDLL("cldapi", use_last_error=True)
    pointer = ctypes.c_void_p
    known_path = bind(shell, "SHGetKnownFolderPath", ctypes.c_long, pointer,
                      wintypes.DWORD, wintypes.HANDLE, ctypes.POINTER(pointer))
    free = bind(ole, "CoTaskMemFree", None, pointer)
    drive_type = bind(kernel, "GetDriveTypeW", wintypes.UINT, wintypes.LPCWSTR)
    sync_root = bind(cloud, "CfGetSyncRootInfoByPath", ctypes.c_long, wintypes.LPCWSTR,
                     ctypes.c_int, pointer, wintypes.DWORD, pointer)
    result = pointer()
    folder_id = ctypes.create_string_buffer(DOWNLOADS_ID.bytes_le)
    try:
        status = known_path(ctypes.byref(folder_id), 0, None, ctypes.byref(result))
        if status != 0 or not result.value:
            raise DownloadUnavailable("Windows did not return a Downloads known folder")
        folder = Path(ctypes.wstring_at(result.value))
    finally:
        free(result)

    profile = Path(os.environ.get("USERPROFILE", ""))
    if (not folder.is_absolute() or folder != profile / "Downloads"
            or len(folder.drive) != 2 or drive_type(folder.anchor) != 3):
        raise DownloadUnavailable("Downloads is redirected or not on a fixed local drive")
    for component in (folder, *folder.parents):
        info = component.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_file_attributes & UNSAFE_FILE_ATTRIBUTES:
            raise DownloadUnavailable("Downloads or an ancestor is redirected or cloud-managed")
    for key in ("OneDrive", "OneDriveConsumer", "OneDriveCommercial"):
        root = os.environ.get(key)
        if root and folder.is_relative_to(Path(root)):
            raise DownloadUnavailable("Downloads is inside a OneDrive folder")
    buffer = ctypes.create_string_buffer(1024)
    status = sync_root(str(folder), 0, buffer, len(buffer), None) & 0xFFFFFFFF
    if status not in (0x80070178, 0x80070186):  # Not a cloud file or outside a sync root.
        raise DownloadUnavailable("Windows Cloud Files could not establish a local Downloads folder")
    info = folder.lstat()
    return folder, (info.st_dev, info.st_ino)


def require_new_download(path):
    try:
        path.lstat()
    except FileNotFoundError:
        return
    raise DownloadUnavailable("The exact disposable filename is already present")


class FileInformation(ctypes.Structure):
    _fields_ = [
        ("attributes", wintypes.DWORD), ("created", wintypes.FILETIME),
        ("accessed", wintypes.FILETIME), ("written", wintypes.FILETIME),
        ("volume", wintypes.DWORD), ("size_high", wintypes.DWORD),
        ("size_low", wintypes.DWORD), ("links", wintypes.DWORD),
        ("index_high", wintypes.DWORD), ("index_low", wintypes.DWORD),
    ]


def verify_and_remove_download(path, payload):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    handle, pointer, dword = wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD
    create = bind(kernel, "CreateFileW", handle, wintypes.LPCWSTR, dword, dword, pointer,
                  dword, dword, handle)
    close = bind(kernel, "CloseHandle", wintypes.BOOL, handle)
    describe = bind(kernel, "GetFileInformationByHandle", wintypes.BOOL, handle,
                    ctypes.POINTER(FileInformation))
    final_path = bind(kernel, "GetFinalPathNameByHandleW", dword, handle, wintypes.LPWSTR, dword, dword)
    kind = bind(kernel, "GetFileType", dword, handle)
    read = bind(kernel, "ReadFile", wintypes.BOOL, handle, pointer, dword,
                ctypes.POINTER(dword), pointer)
    disposition = bind(kernel, "SetFileInformationByHandle", wintypes.BOOL, handle,
                       ctypes.c_int, pointer, dword)
    # Hold exclusive read/delete access and open the exact file without following links.
    file = create(str(path), 0x80010000, 0, None, 3, 0x00200000, None)
    if file == pointer(-1).value:
        if ctypes.get_last_error() in (2, 3, 32, 33):
            return False
        raise win_error("Open disposable download")
    try:
        info = FileInformation()
        if not describe(file, ctypes.byref(info)):
            raise win_error("Inspect disposable download")
        if (kind(file) != 1 or info.links != 1
                or info.attributes & (UNSAFE_FILE_ATTRIBUTES | stat.FILE_ATTRIBUTE_DIRECTORY)
                or info.size_high or info.size_low != len(payload)):
            raise SmokeFailure("The exact download did not match the expected file type or size")
        canonical = ctypes.create_unicode_buffer(32768)
        size = final_path(file, canonical, len(canonical), 0)
        if (not 0 < size < len(canonical) or not canonical.value.startswith("\\\\?\\")
                or Path(canonical.value[4:]) != path):
            raise SmokeFailure("The exact download path changed")
        buffer = ctypes.create_string_buffer(len(payload))
        returned = dword()
        if not read(file, buffer, len(payload), ctypes.byref(returned), None):
            raise win_error("Read disposable download")
        if returned.value != len(payload) or buffer.raw != payload:
            raise SmokeFailure("The exact download did not match the synthetic bytes")
        # FileDispositionInfo removes the verified file by handle, without reopening its path.
        delete = ctypes.c_ubyte(1)
        if not disposition(file, 4, ctypes.byref(delete), ctypes.sizeof(delete)):
            raise win_error("Remove verified disposable download")
    finally:
        close(file)
    require_new_download(path)
    return True


def build_pdf():
    rows = []
    for x, color in zip((0, 306), PDF_COLORS):
        rgb = " ".join(f"{component / 255:.6f}" for component in color)
        rows.append(f"{rgb} rg\n{x} 0 306 792 re f\n")
    rows.append("1 1 1 rg\nBT /F1 22 Tf 32 735 Td (ASTRA PDF VIEWING FIXTURE) Tj ET\n")
    drawing = "".join(rows).encode("ascii")
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
        f"<< /Length {len(drawing)} >>\nstream\n".encode() + drawing + b"endstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    pdf = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for number, obj in enumerate(objects, 1):
        offsets.append(len(pdf))
        pdf += f"{number} 0 obj\n".encode() + obj + b"\nendobj\n"
    xref = len(pdf)
    pdf += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        pdf += f"{offset:010d} 00000 n \n".encode()
    pdf += (
        f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\n"
        f"startxref\n{xref}\n%%EOF\n"
    ).encode()
    return bytes(pdf)


class TransferServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.ready = Counter()
        self.lock = threading.Lock()
        self.payload = f"Astra synthetic upload {secrets.token_hex(16)}\n"
        self.pdf = build_pdf()
        self.download_name = f"Astra-Download-Check-{secrets.token_hex(16)}.txt"
        self.download_payload = f"Astra download check {self.download_name}\n".encode()
        self.download_button = f"Download {self.download_name}"
        self.download_enabled = False
        self.download_release = None
        super().__init__(("127.0.0.1", 0), TransferHandler)

    def url(self, path):
        return f"http://127.0.0.1:{self.server_port}{path}"

    def mark(self, action):
        with self.lock:
            self.ready[action] += 1

    def observed(self, action):
        with self.lock:
            return self.ready[action] > 0


class TransferHandler(BaseHTTPRequestHandler):
    def respond(self, status, media_type, body=b"", *, disposition=None, release=None):
        self.send_response(status)
        self.send_header("Content-Type", media_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        if disposition:
            self.send_header("Content-Disposition", disposition)
        self.end_headers()
        if release is not None:
            self.connection.settimeout(5)
            self.wfile.write(body[:DOWNLOAD_PREFIX])
            self.wfile.flush()
            self.server.mark("download_prefix_sent")
            if not release.wait(30):
                self.server.mark("download_gate_timed_out")
                return False
            body = body[DOWNLOAD_PREFIX:]
        self.wfile.write(body)
        return True

    def do_GET(self):
        path = urlsplit(self.path).path
        if path == "/upload":
            body = f"""<!doctype html><meta charset="utf-8">
<title>Transfer fixture</title><link rel="icon" href="data:,">
<p>Testing the local text upload.</p><script>
const text = new File([{json.dumps(self.server.payload)}], {json.dumps(UPLOAD_NAME)},
  {{ type: 'text/plain' }});
const parts = new FormData();
parts.append('sample', text);
fetch('/upload', {{ method: 'POST', body: parts }}).then(response => {{
  document.title = response.ok ? 'Astra upload verified' : 'Astra upload rejected';
}});
</script>"""
            self.respond(200, "text/html; charset=utf-8", body.encode())
        elif path == "/inline.pdf":
            self.respond(200, "application/pdf", self.server.pdf, disposition="inline")
            self.server.mark("inline_pdf")
        elif self.server.download_enabled and path == "/download":
            body = f"""<!doctype html><meta charset="utf-8">
<title>Astra local download</title><link rel="icon" href="data:,">
<form action="/attachment/{self.server.download_name}">
<button type="submit">{self.server.download_button}</button></form>"""
            self.respond(200, "text/html; charset=utf-8", body.encode())
        elif self.server.download_enabled and path == f"/attachment/{self.server.download_name}":
            with self.server.lock:
                requested = self.server.ready["download_requested"]
                self.server.ready["download_requested"] += 1
            if requested:
                self.respond(410, "text/plain")
                return
            try:
                if self.respond(
                    200, "text/plain; charset=utf-8", self.server.download_payload,
                    disposition=f'attachment; filename="{self.server.download_name}"',
                    release=self.server.download_release,
                ):
                    self.server.mark("download_served")
            except (ConnectionError, TimeoutError):
                self.server.mark("download_disconnected")
        else:
            self.respond(404, "text/plain")

    def do_POST(self):
        if urlsplit(self.path).path != "/upload":
            self.respond(404, "text/plain")
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        content_type = self.headers.get("Content-Type", "")
        if not 0 < length <= 4096 or not content_type.startswith("multipart/form-data;"):
            self.respond(400, "text/plain")
            return
        self.connection.settimeout(5)
        payload = self.rfile.read(length)
        form = BytesParser(policy=policy.default).parsebytes(
            f"Content-Type: {content_type}\r\nMIME-Version: 1.0\r\n\r\n".encode() + payload
        )
        parts = list(form.iter_parts())
        if len(parts) != 1:
            self.respond(422, "text/plain")
            return
        (part,) = parts
        if (
            part.get_content_disposition() != "form-data"
            or part.get_param("name", header="Content-Disposition") != "sample"
            or part.get_filename() != UPLOAD_NAME
            or part.get_content_type() != "text/plain"
            or part.get_payload(decode=True) != self.server.payload.encode()
        ):
            self.respond(422, "text/plain")
            return
        self.server.mark("matched_upload")
        self.respond(200, "text/plain", b"verified\n")

    def log_message(self, format, *args):
        pass


@contextmanager
def serve_fixture():
    with TransferServer() as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            if server.download_release is not None:
                server.download_release.set()
            server.shutdown()
            thread.join()


class DownloadCloseControls(FeatureRun):
    def __init__(self, transfer, frame):
        super().__init__(transfer.args, transfer.server, transfer.profile)
        self.native = transfer.native
        self.browser = transfer.browser
        self.frame = frame

    def owned_dialog(self, title):
        hwnd = self.dialog(title)
        if self.class_name(hwnd) != "#32770" or self.get_window(hwnd, GW_OWNER) != self.frame:
            raise SmokeFailure(f"{title!r} is not a dialog owned by the fixture frame")
        return hwnd

    def wait_for_download(self):
        if (self.fixture.observed("download_served")
                or self.fixture.observed("download_gate_timed_out")):
            raise SmokeFailure("The response was not held open before the close request")
        self.browser.post(self.frame, WM_CLOSE)
        prompt = self.owned_dialog("Closing may interrupt downloads")
        self.select_row(prompt, WAIT_OPTION)
        return self.owned_dialog("Astra downloads")

    def hold_and_finish(self):
        self.wait("the first download bytes", lambda: self.fixture.observed("download_prefix_sent"))
        before = self.browser.state(self.frame)
        wait = self.wait_for_download()
        self.browser.post(wait, TDM_CLICK_BUTTON, IDCANCEL)
        self.wait("the download wait to dismiss", lambda: not self.browser.owns(wait))
        if self.browser.state(self.frame) != before:
            raise SmokeFailure("Canceling the wait changed the fixture page")

        wait = self.wait_for_download()
        self.fixture.download_release.set()
        self.wait("the wait dialog to finish", lambda: not self.browser.owns(wait))
        confirm = self.owned_dialog("Continue closing?")
        detail = self.child(confirm, "Edit")
        if detail is None:
            raise SmokeFailure("Completion confirmation had no status text")
        message = ctypes.create_unicode_buffer(512)
        self.browser.send(detail, WM_GETTEXT, len(message), message)
        if "have no pending downloads" not in message.value:
            raise SmokeFailure("Astra did not acknowledge that the download finished")
        return confirm


class Transfers(Smoke):
    def upload(self, frame):
        url = self.server.url("/upload")
        self.browser.navigate(frame, url)
        self.wait(
            "loopback upload acceptance and browser acknowledgment",
            lambda: self.server.observed("matched_upload")
            and self.browser.state(frame) == ("Astra upload verified \u2014 Astra", url),
        )
        return {
            "bytes_received": len(self.server.payload.encode()),
            "source": "synthetic File",
        }

    def inline_pdf(self, frame):
        url = self.server.url("/inline.pdf")
        self.browser.navigate(frame, url)
        self.wait(
            "inline PDF response and address",
            lambda: self.server.observed("inline_pdf")
            and (self.browser.state(frame) or (None, None))[1] == url,
        )

        def rendered_document():
            for flags in (PW_RENDERFULLCONTENT, 0):
                capture = self.browser.capture(frame, flags)
                samples = list(capture.samples())
                matches = [
                    sum(
                        all(abs(actual - target) <= 10 for actual, target in zip(pixel, color))
                        for pixel in samples
                    )
                    for color in PDF_COLORS
                ]
                if min(matches) >= max(12, len(samples) // 20):
                    return capture, matches
            return None

        capture, matches = self.wait("both document-specific PDF ink colors", rendered_document)
        capture.save(self.args.out / "inline-pdf.png")
        return {"screenshot": "inline-pdf.png", "ink_sample_matches": matches}

    def invoke_download(self, frame):
        self.browser.require_owned(frame)
        script = f"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{frame})
if (!$root -or $root.Current.ProcessId -ne {self.browser.process.pid}) {{ exit 2 }}
$name = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::NameProperty, '{self.server.download_button}')
$type = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
    [System.Windows.Automation.ControlType]::Button)
$condition = [System.Windows.Automation.AndCondition]::new($name, $type)
$buttons = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
if ($buttons.Count -ne 1) {{ exit }}
$button = $buttons.Item(0)
if (!$button.Current.IsEnabled -or $button.Current.IsOffscreen) {{ exit }}
$click = $null
if ($button.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$click)) {{
    $click.Invoke()
    Write-Output 'Clicked'
}}
"""
        return powershell(script).strip() == "Clicked"

    def local_download(self, frame, *, continuity=False):
        if any(os.environ.get(key) for key in (
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
            "WEBVIEW2_USER_DATA_FOLDER",
        )):
            return {"status": "skipped", "reason": "WebView2 startup overrides are present"}
        try:
            destination = local_downloads()
            path = destination[0] / self.server.download_name
            require_new_download(path)
        except DownloadUnavailable as error:
            return {"status": "skipped", "reason": str(error)}
        except (OSError, AttributeError):
            return {"status": "skipped", "reason": "Local Downloads identity could not be verified"}

        if continuity:
            self.server.download_release = threading.Event()
            self.server.download_payload *= 1024
        self.server.download_enabled = True
        confirm_close = None
        continuity_error = None
        try:
            url = self.server.url("/download")
            self.browser.navigate(frame, url)
            self.wait(
                "local download fixture",
                lambda: self.browser.state(frame) == ("Astra local download \u2014 Astra", url),
            )
            if local_downloads() != destination:
                raise DownloadUnavailable("Local Downloads changed before the click")
            require_new_download(path)
            self.wait("owned fixture download button", lambda: self.invoke_download(frame))
            if continuity:
                confirm_close = DownloadCloseControls(self, frame).hold_and_finish()
        except DownloadUnavailable as error:
            if not continuity:
                return {"status": "skipped", "reason": str(error)}
            continuity_error = str(error)
        except TRANSFER_ERRORS as error:
            # An accessibility provider can time out after sending the click. Still
            # check the one expected filename before giving up on this attempt.
            if continuity:
                continuity_error = str(error)
        finally:
            if self.server.download_release is not None:
                self.server.download_release.set()

        deadline = time.monotonic() + self.args.timeout
        while time.monotonic() < deadline:
            if self.server.observed("download_served"):
                try:
                    if local_downloads() != destination:
                        raise DownloadUnavailable("Local Downloads changed after the click")
                    if verify_and_remove_download(path, self.server.download_payload):
                        result = {
                            "status": "passed",
                            "bytes_received": len(self.server.download_payload),
                            "sha256": hashlib.sha256(self.server.download_payload).hexdigest(),
                            "test_filename": path.name,
                            "verified_file_removed": True,
                        }
                        if continuity_error is not None:
                            result.update(status="failed", reason=continuity_error)
                        elif confirm_close is not None:
                            result.update(wait_cancel_kept_page=True, wait_completed_download=True)
                            try:
                                self.finish_download_close(confirm_close)
                            except (OSError, SmokeFailure) as error:
                                result.update(status="failed", reason=str(error))
                            else:
                                result["clean_exit_after_confirmation"] = True
                        return result
                except DownloadUnavailable as error:
                    return {"status": "skipped", "reason": str(error), "test_filename": path.name}
                except SmokeFailure as error:
                    return {"status": "failed", "reason": str(error), "test_filename": path.name}
                except (OSError, AttributeError):
                    return {
                        "status": "failed", "reason": "Could not verify or remove the test file",
                        "test_filename": path.name,
                    }
            time.sleep(0.2)
        if continuity:
            with self.server.lock:
                events = dict(self.server.ready)
            return {
                "status": "failed",
                "reason": continuity_error or "The download file was not verified",
                "test_filename": path.name,
                "server_events": events,
            }
        if not self.server.observed("download_requested"):
            return {"status": "skipped", "reason": "The fixture click did not start a download"}
        return {
            "status": "skipped",
            "reason": "The runtime did not finish the file at the exact local destination",
            "test_filename": path.name,
        }

    def finish_download_close(self, confirm):
        with self.server.lock:
            if self.server.ready["download_requested"] != 1:
                raise SmokeFailure("The attachment was requested again after waiting")
        self.browser.post(confirm, WM_COMMAND, IDOK)
        try:
            status = self.browser.process.wait(timeout=self.args.timeout)
        except subprocess.TimeoutExpired as error:
            raise SmokeFailure("Astra stayed open after confirming download completion") from error
        if status != 0:
            raise SmokeFailure("Astra failed to close after confirming download completion")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/transfers"))
    parser.add_argument("--timeout", type=float, default=30)
    download = parser.add_mutually_exclusive_group()
    download.add_argument("--test-local-download", action="store_true",
                          help="Opt in to using Windows' verified local Downloads known folder")
    download.add_argument("--test-download-continuity", action="store_true",
                          help="Only test the download close guard using the verified local Downloads folder")
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    isolated = None
    if args.test_download_continuity:
        check_desktop()
        isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    checks = {
        "download": {
            "status": "skipped",
            "reason": "Local download check was not requested",
        },
    }
    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "checks": checks,
    }
    with tempfile.TemporaryDirectory(prefix="astra-transfers-", ignore_cleanup_errors=True) as root:
        with serve_fixture() as server:
            test = Transfers(args, Path(root) / "profile", server)
            if isolated:
                test.native = isolated.native()
            try:
                test.start(restore=False)
                (frame,) = test.wait("one Astra test frame", lambda: test.window_count(1))
                routine_checks = () if isolated else (("upload", test.upload), ("inline_pdf", test.inline_pdf))
                for name, trial in routine_checks:
                    try:
                        checks[name] = {"status": "passed", **trial(frame)}
                        print(f"PASS  {name}", flush=True)
                    except TRANSFER_ERRORS as error:
                        checks[name] = {"status": "failed", "error": str(error)}
                        print(f"FAIL  {name} - {error}", file=sys.stderr, flush=True)
                if args.test_local_download or args.test_download_continuity:
                    checks["download"] = test.local_download(frame, continuity=args.test_download_continuity)
                    print(f"{checks['download']['status'].upper()}  download", flush=True)
            except TRANSFER_ERRORS as error:
                checks["startup"] = {"status": "failed", "error": str(error)}
                print(f"FAIL  startup - {error}", file=sys.stderr, flush=True)
            finally:
                if test.browser is not None:
                    test.browser.cleanup()
    failed = (any(check["status"] == "failed" for check in checks.values())
              or (args.test_download_continuity and checks["download"]["status"] != "passed"))
    report["status"] = "failed" if failed else "passed"
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
