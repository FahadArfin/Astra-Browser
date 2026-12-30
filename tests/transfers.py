"""Verify PDF viewing, text upload, and optional download in a disposable Astra profile.

    python tests/transfers.py --exe target/release/astra.exe --out out/transfers

All transfers use IPv4 loopback. Add --test-local-download to test the default
download flow against a single disposable file in a verified local Downloads folder.
Use --test-download-continuity on an isolated desktop to check the native
close guard against a download that is still receiving a response.
Use --test-download-close-race to check a second download admitted while
the first close warning is already open.
Use --test-file-upload on an isolated desktop to cancel the WebView2 native
chooser, reopen it, and verify a temporary file's multipart upload to loopback.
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

from features import FeatureRun, GW_OWNER, IDOK, WM_COMMAND, powershell
from isolated_checks import check_desktop
from smoke import PW_RENDERFULLCONTENT, VK_CONTROL, WM_CLOSE, WM_GETTEXT, WM_SETTEXT, Smoke, SmokeFailure, bind, win_error
from wheel_live import IsolatedWheel
from wizard import BM_CLICK, EDIT1, FILENAME_COMBO, TDM_CLICK_BUTTON


TRANSFER_ERRORS = (OSError, SmokeFailure, subprocess.SubprocessError)
IDCANCEL = 2
PDF_COLORS = ((211, 71, 113), (19, 131, 160))
UPLOAD_NAME = "astra-transfer.txt"
FILE_UPLOAD_PATH = "/file-upload"
WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON = 0x0200, 0x0201, 0x0202, 0x0001
GA_PARENT, GA_ROOTOWNER = 1, 3
FILE_UPLOAD_PAGE = b"""<!doctype html><meta charset="utf-8">
<title>Astra file upload fixture</title><link rel="icon" href="data:,">
<meta http-equiv="Content-Security-Policy" content="default-src 'none';
  img-src data:; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'">
<style>button { position: fixed; inset: 0; width: 100%; height: 100%; }</style>
<form><input type="file" name="sample" hidden required>
<button type="button">Choose test file</button></form>
<script>
const form = document.querySelector('form');
const field = form.elements.sample;
document.querySelector('button').addEventListener('click', event => {
  if (event.isTrusted && navigator.userActivation.isActive) {
    navigator.sendBeacon(location.pathname + '/activated');
    field.click();
  } else {
    document.title = 'Astra file upload click lacked trusted activation';
  }
});
field.addEventListener('change', async event => {
  if (!event.isTrusted || field.files.length !== 1) return;
  try {
    const response = await fetch(location.pathname, {method: 'POST', body: new FormData(form)});
    document.title = response.ok && await response.text() === 'verified\\n'
      ? 'Astra disk upload verified' : 'Astra disk upload rejected';
  } catch {
    document.title = 'Astra disk upload failed';
  }
});
field.addEventListener('cancel', event => {
  if (event.isTrusted && field.files.length === 0) {
    navigator.sendBeacon(location.pathname + '/cancelled');
  }
});
addEventListener('load', () => requestAnimationFrame(() => {
  navigator.sendBeacon(location.pathname + '/ready');
}), {once: true});
</script>"""
DOWNLOADS_ID = UUID("374de290-123f-4565-9164-39c4925e467b")
UNSAFE_FILE_ATTRIBUTES = (
    stat.FILE_ATTRIBUTE_REPARSE_POINT | stat.FILE_ATTRIBUTE_OFFLINE
    | 0x00040000 | 0x00080000 | 0x00100000 | 0x00400000  # Recall or cloud pinning.
)
WAIT_OPTION = "Wait for downloads in progress, then review closing"
CLOSE_ANYWAY = "Close anyway. Pending downloads may be lost."
CHANGED_TITLE = "Download activity changed"
CHANGED_MESSAGE = "These pages are still open. Review Downloads before trying to close again."
DOWNLOAD_PREFIX = 32 * 1024
WEBVIEW_OVERRIDES = (
    "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
    "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
    "WEBVIEW2_USER_DATA_FOLDER",
)


class DownloadUnavailable(Exception):
    pass


CLOSE_RACE_ERRORS = (*TRANSFER_ERRORS, DownloadUnavailable)


class LateDownload:
    def __init__(self):
        self.name = f"Astra-Late-Download-{secrets.token_hex(16)}.txt"
        self.button = f"Download {self.name}"
        self.payload = f"Astra late download {self.name}\n".encode() * 1024
        self.release_headers = threading.Event()
        self.release_body = threading.Event()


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
        self.upload_file = None
        self.pdf = build_pdf()
        self.download_name = f"Astra-Download-Check-{secrets.token_hex(16)}.txt"
        self.download_payload = f"Astra download check {self.download_name}\n".encode()
        self.download_button = f"Download {self.download_name}"
        self.download_enabled = False
        self.download_release = None
        self.late_download = None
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
    def respond(self, status, media_type, body=b"", *, disposition=None, release=None,
                event_prefix="download"):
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
            self.server.mark(f"{event_prefix}_prefix_sent")
            if not release.wait(30):
                self.server.mark(f"{event_prefix}_gate_timed_out")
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
        elif path == FILE_UPLOAD_PATH and self.server.upload_file is not None:
            self.respond(200, "text/html; charset=utf-8", FILE_UPLOAD_PAGE)
        elif path == "/inline.pdf":
            self.respond(200, "application/pdf", self.server.pdf, disposition="inline")
            self.server.mark("inline_pdf")
        elif self.server.download_enabled and path == "/download":
            late = self.server.late_download
            deferred = "" if late is None else f"""
<iframe name="late-download" title="Late attachment response" hidden></iframe>
<form action="/attachment/{late.name}" target="late-download">
<button type="submit">{late.button}</button></form>"""
            body = f"""<!doctype html><meta charset="utf-8">
<title>Astra local download</title><link rel="icon" href="data:,">
<form action="/attachment/{self.server.download_name}">
<button type="submit">{self.server.download_button}</button></form>{deferred}"""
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
        elif self.server.late_download and path == f"/attachment/{self.server.late_download.name}":
            self.serve_late_download()
        else:
            self.respond(404, "text/plain")

    def serve_late_download(self):
        late = self.server.late_download
        with self.server.lock:
            requested = self.server.ready["late_download_requested"]
            self.server.ready["late_download_requested"] += 1
        if requested:
            self.respond(410, "text/plain")
            return
        if not late.release_headers.wait(30):
            self.server.mark("late_headers_gate_timed_out")
            return
        try:
            if self.respond(
                200, "text/plain; charset=utf-8", late.payload,
                disposition=f'attachment; filename="{late.name}"',
                release=late.release_body, event_prefix="late_download",
            ):
                self.server.mark("late_download_served")
        except (ConnectionError, TimeoutError):
            self.server.mark("late_download_disconnected")

    def do_POST(self):
        path = urlsplit(self.path).path
        signal = {FILE_UPLOAD_PATH + "/ready": "disk_upload_page_ready",
                  FILE_UPLOAD_PATH + "/activated": "disk_upload_activated",
                  FILE_UPLOAD_PATH + "/cancelled": "disk_upload_cancelled"}.get(path)
        if signal and self.server.upload_file is not None:
            if self.headers.get("Origin") != self.server.url("") or self.headers.get("Content-Length", "0") != "0":
                self.respond(403, "text/plain")
                return
            self.server.mark(signal)
            self.respond(204, "text/plain")
            return
        if path == FILE_UPLOAD_PATH and self.server.upload_file is not None:
            if self.headers.get("Origin") != self.server.url(""):
                self.respond(403, "text/plain")
                return
            self.server.mark("disk_upload_attempt")
            name, expected = self.server.upload_file
            event = "matched_disk_upload"
        elif path == "/upload":
            name, expected = UPLOAD_NAME, self.server.payload.encode()
            event = "matched_upload"
        else:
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
            or part.get_filename() != name
            or part.get_content_type() != "text/plain"
            or part.get_payload(decode=True) != expected
        ):
            self.respond(422, "text/plain")
            return
        self.server.mark(event)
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
            if server.late_download is not None:
                server.late_download.release_headers.set()
                server.late_download.release_body.set()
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

    def reject_stale_close(self, late):
        before = self.browser.state(self.frame)
        if self.fixture.observed("late_download_prefix_sent"):
            raise SmokeFailure("Late response started before close consent")
        self.browser.post(self.frame, WM_CLOSE)
        prompt = self.owned_dialog("Closing may interrupt downloads")

        # Release the attachment headers only after the native warning appears.
        late.release_headers.set()
        self.wait("late attachment bytes with the close warning open",
                  lambda: self.fixture.observed("late_download_prefix_sent"))
        # A response prefix alone is not evidence that the browser accepted
        # the download. Require the unique new destination on local disk.
        late_file = local_downloads()[0] / late.name
        self.wait("late attachment on disk during close review", lambda: late_file.is_file())
        if not self.browser.owns(prompt):
            raise SmokeFailure("The close warning disappeared before stale consent")
        for prefix in ("download", "late_download"):
            if (self.fixture.observed(f"{prefix}_served")
                    or self.fixture.observed(f"{prefix}_gate_timed_out")
                    or self.fixture.observed(f"{prefix}_disconnected")):
                raise SmokeFailure("Both transfers must still be pending at the close decision")

        self.select_row(prompt, CLOSE_ANYWAY)
        notice = self.owned_dialog(CHANGED_TITLE)
        detail = self.child(notice, "Edit")
        message = ctypes.create_unicode_buffer(512)
        if detail is None:
            raise SmokeFailure("The protective close notice had no status text")
        self.browser.send(detail, WM_GETTEXT, len(message), message)
        if message.value != CHANGED_MESSAGE:
            raise SmokeFailure("The protective close notice did not keep the pages open")
        self.browser.post(notice, WM_COMMAND, IDOK)
        self.wait("the protective close notice to dismiss", lambda: not self.browser.owns(notice))
        if self.browser.state(self.frame) != before:
            raise SmokeFailure("Stale close consent changed the fixture page")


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

    def upload_file(self, frame, isolated):
        path = self.profile.parent / f"Astra upload {secrets.token_hex(12)}.txt"
        payload = self.server.payload.encode()
        with path.open("xb") as stream:
            stream.write(payload)
        self.server.upload_file = path.name, payload

        url = self.server.url(FILE_UPLOAD_PATH)
        ready_state = ("Astra file upload fixture \u2014 Astra", url)
        self.browser.navigate(frame, url)
        self.wait("the loopback file upload page", lambda: (
            self.server.observed("disk_upload_page_ready")
            and self.browser.state(frame) == ready_state))
        widget, point = self.wait("the upload page's WebView2 widget",
                                  lambda: isolated.target(self.browser, frame))

        user = isolated.user
        hwnd = wintypes.HWND
        ancestor = bind(user, "GetAncestor", hwnd, hwnd, wintypes.UINT)
        enum_children = bind(user, "EnumChildWindows", wintypes.BOOL, hwnd,
                             self.native.enumerator, wintypes.LPARAM)
        control_id = bind(user, "GetDlgCtrlID", ctypes.c_int, hwnd)
        enabled = bind(user, "IsWindowEnabled", wintypes.BOOL, hwnd)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        query_job = bind(kernel, "QueryInformationJobObject", wintypes.BOOL, wintypes.HANDLE,
                         ctypes.c_int, wintypes.LPVOID, wintypes.DWORD, wintypes.LPVOID)

        def job_members():
            # WebView2 may create the Open dialog in a separate process.
            # Query membership in the disposable runner job shared with Astra.
            info = ctypes.create_string_buffer(8 + 256 * ctypes.sizeof(ctypes.c_size_t))
            if not query_job(None, 3, info, len(info), None):  # JobObjectBasicProcessIdList
                raise SmokeFailure(str(win_error("QueryInformationJobObject(upload fixture)")))
            count = ctypes.cast(info, ctypes.POINTER(wintypes.DWORD))[1]
            entries = ctypes.cast(ctypes.byref(info, 8), ctypes.POINTER(ctypes.c_size_t))
            members = set(entries[:count])
            if not {os.getpid(), self.browser.process.pid, self.native.pid(widget)} <= members:
                raise SmokeFailure("The upload fixture and WebView2 are outside the same disposable job")
            return members

        def window_class(window):
            name = ctypes.create_unicode_buffer(128)
            self.native.class_name(window, name, len(name))
            return name.value

        def related_dialog(window):
            return (self.native.visible(window) and window_class(window) == "#32770"
                    and ancestor(window, GA_ROOTOWNER) == frame and self.native.pid(window) in job_members())

        def dialogs(*, owned=True):
            found = []

            @self.native.enumerator
            def visit(window, _):
                if (related_dialog(window) if owned else
                        self.native.visible(window) and window_class(window) == "#32770"):
                    found.append(window)
                return True

            self.native.enum_windows(visit, 0)
            return found

        job_members()
        if dialogs(owned=False) or self.server.observed("disk_upload_attempt"):
            raise SmokeFailure("Unexpected chooser or upload before fixture input")
        if not isolated.to_client(widget, ctypes.byref(point)):
            raise win_error("ScreenToClient(upload widget)")
        coordinates = (point.x & 0xFFFF) | ((point.y & 0xFFFF) << 16)

        def activated(count):
            with self.server.lock:
                return self.server.ready["disk_upload_activated"] == count

        def open_chooser(count):
            isolated.window_thread(self.browser, widget)
            if (not self.native.post_message(widget, WM_MOUSEMOVE, 0, coordinates)
                    or not self.native.post_message(widget, WM_LBUTTONDOWN, MK_LBUTTON, coordinates)
                    or not self.native.post_message(widget, WM_LBUTTONUP, 0, coordinates)):
                raise win_error("PostMessageW(upload input click)")
            self.wait("trusted activation of the fixture upload input", lambda: activated(count))
            (dialog,) = self.wait("a single chooser owned by the fixture", lambda: (
                windows if len(windows := dialogs()) == 1 else None))
            return dialog

        def chooser_controls(dialog, button_id):
            candidates = {"filename": [], "button": []}
            pid = self.native.pid(dialog)

            @self.native.enumerator
            def visit(window, _):
                if self.native.pid(window) != pid or not self.native.visible(window) or not enabled(window):
                    return True
                kind = window_class(window)
                if kind == "Button" and control_id(window) == button_id:
                    candidates["button"].append(window)
                if kind == "Edit":
                    parent = ancestor(window, GA_PARENT)
                    while parent and parent != dialog and self.native.pid(parent) == pid:
                        if control_id(parent) == FILENAME_COMBO:
                            break
                        parent = ancestor(parent, GA_PARENT)
                    if control_id(window) == EDIT1 or (parent and parent != dialog
                            and self.native.pid(parent) == pid and control_id(parent) == FILENAME_COMBO):
                        candidates["filename"].append(window)
                return True

            enum_children(dialog, visit, 0)
            if all(len(matches) == 1 for matches in candidates.values()):
                return candidates["filename"][0], candidates["button"][0]
            return None

        def send(control, message, value, buffer):
            result = ctypes.c_size_t()
            if not self.native.send_timeout(control, message, value, ctypes.addressof(buffer),
                                            0x23, 750, ctypes.byref(result)):
                raise win_error("SendMessageTimeoutW(file chooser)")
            return result.value

        def use_chooser(dialog, button_id):
            def controls():
                return chooser_controls(dialog, button_id)

            edit, button = self.wait("unique filename and action controls", controls)
            for window in (dialog, edit, button):
                isolated.window_thread(self.browser, window)
            if not related_dialog(dialog) or controls() != (edit, button):
                raise SmokeFailure("The file chooser or its controls changed before selection")

            native_path = ctypes.create_unicode_buffer(str(path))
            if not send(edit, WM_SETTEXT, 0, native_path):
                raise SmokeFailure("The chooser rejected the disposable path")
            readback = ctypes.create_unicode_buffer(len(native_path))
            send(edit, WM_GETTEXT, len(readback), readback)
            if readback.value != str(path) or not related_dialog(dialog) or controls() != (edit, button):
                raise SmokeFailure("The chooser did not retain the disposable path")
            if not self.native.post_message(button, BM_CLICK, 0, 0):
                raise win_error("PostMessageW(file chooser action)")

        use_chooser(open_chooser(1), IDCANCEL)
        self.wait("canceled chooser and unchanged upload page", lambda: (
            self.server.observed("disk_upload_cancelled") and not dialogs()
            and self.browser.state(frame) == ready_state))
        if self.server.observed("disk_upload_attempt"):
            raise SmokeFailure("The canceled selection reached the upload endpoint")

        use_chooser(open_chooser(2), IDOK)
        self.wait("exact disk-file upload and browser acknowledgment", lambda: (
            self.server.observed("matched_disk_upload") and not dialogs()
            and self.browser.state(frame) == ("Astra disk upload verified \u2014 Astra", url)))
        with self.server.lock:
            if any(self.server.ready[event] != 1 for event in (
                "matched_disk_upload", "disk_upload_attempt", "disk_upload_cancelled",
            )):
                raise SmokeFailure("The fixture expected one canceled selection and one upload")
        path.unlink()
        return {"bytes_received": len(payload), "sha256": hashlib.sha256(payload).hexdigest(),
                "cancelled_without_upload": True,
                "source": "disposable disk file picked in WebView2", "destination": "IPv4 loopback"}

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

    def invoke_download(self, frame, *, button=None):
        self.browser.require_owned(frame)
        button = self.server.download_button if button is None else button
        script = f"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{frame})
if (!$root -or $root.Current.ProcessId -ne {self.browser.process.pid}) {{ exit 2 }}
$name = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::NameProperty, '{button}')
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
        if any(os.environ.get(key) for key in WEBVIEW_OVERRIDES):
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

    def close_download_race(self, frame):
        if any(os.environ.get(key) for key in WEBVIEW_OVERRIDES):
            raise SmokeFailure("WebView2 startup overrides are present")
        destination = local_downloads()
        late = LateDownload()
        server = self.server
        server.late_download = late
        server.download_release = threading.Event()
        server.download_payload *= 1024
        attachments = {
            "download": (destination[0] / server.download_name, server.download_payload),
            "late_download": (destination[0] / late.name, late.payload),
        }
        for path, _ in attachments.values():
            require_new_download(path)

        problem = None
        server.download_enabled = True
        try:
            url = server.url("/download")
            self.browser.navigate(frame, url)
            self.wait(
                "owned download fixture page",
                lambda: self.browser.state(frame) == ("Astra local download \u2014 Astra", url),
            )
            if local_downloads() != destination:
                raise DownloadUnavailable("Local Downloads changed before the fixture clicks")
            for path, _ in attachments.values():
                require_new_download(path)
            self.wait("the first attachment button", lambda: self.invoke_download(frame))
            self.wait("the first attachment prefix", lambda: server.observed("download_prefix_sent"))
            # WebView2 can suppress multiple downloads from one document.
            # Use a second tab in the same window, keeping both in the scope
            # of the same close request and preserving the first controller.
            self.browser.key(frame, ord("T"), VK_CONTROL)
            self.blank_tab(frame)
            self.browser.navigate(frame, url)
            self.wait("second download page", lambda: self.browser.state(frame) == (
                "Astra local download \u2014 Astra", url))
            self.wait("the late attachment button", lambda: self.invoke_download(frame, button=late.button))
            self.wait("the held late request", lambda: server.observed("late_download_requested"))
            DownloadCloseControls(self, frame).reject_stale_close(late)
        except CLOSE_RACE_ERRORS as error:
            problem = str(error)
        finally:
            server.download_release.set()
            late.release_headers.set()
            late.release_body.set()

        pending = {key: value for key, value in attachments.items() if server.observed(f"{key}_requested")}
        verified = {}
        deadline = time.monotonic() + self.args.timeout
        while pending and time.monotonic() < deadline:
            if local_downloads() != destination:
                raise DownloadUnavailable("Local Downloads changed during fixture cleanup")
            for key, (path, payload) in tuple(pending.items()):
                if server.observed(f"{key}_served") and verify_and_remove_download(path, payload):
                    verified[key] = {
                        "bytes_received": len(payload),
                        "sha256": hashlib.sha256(payload).hexdigest(),
                    }
                    del pending[key]
            if pending:
                time.sleep(0.15)
        with server.lock:
            report = {"server_events": dict(server.ready), "verified_downloads": verified}
        if problem is not None:
            return {"status": "failed", "reason": problem, **report}
        if set(verified) != set(attachments):
            return {"status": "failed", "reason": "Both protected downloads must match their fixture bytes", **report}
        self.browser.post(frame, WM_CLOSE)
        status = self.browser.process.wait(timeout=self.args.timeout)
        with server.lock:
            report["server_events"] = dict(server.ready)
        if any(report["server_events"].get(f"{key}_requested") != 1 for key in attachments):
            return {"status": "failed", "reason": "A protected attachment was requested again", **report}
        if status != 0:
            return {"status": "failed", "reason": "Astra did not exit cleanly on the new close request", **report}
        return {"status": "passed", "stale_close_kept_page": True, "fresh_close_exited": True, **report}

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
    download.add_argument("--test-file-upload", action="store_true",
                          help="Only test the native file chooser and upload to the loopback fixture")
    download.add_argument("--test-local-download", action="store_true",
                          help="Opt in to using Windows' verified local Downloads known folder")
    download.add_argument("--test-download-continuity", action="store_true",
                          help="Only test the download close guard using the verified local Downloads folder")
    download.add_argument("--test-download-close-race", action="store_true",
                          help="Only test stale close consent with a delayed second loopback attachment")
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    isolated = None
    if args.test_file_upload and any(key.upper().startswith("WEBVIEW2_") for key in os.environ):
        parser.error("WebView2 startup overrides are present")
    if args.test_file_upload or args.test_download_continuity or args.test_download_close_race:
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
                if args.test_file_upload:
                    routine_checks = (("file_upload", lambda window: test.upload_file(window, isolated)),)
                else:
                    routine_checks = () if isolated else (("upload", test.upload), ("inline_pdf", test.inline_pdf))
                for name, trial in routine_checks:
                    try:
                        checks[name] = {"status": "passed", **trial(frame)}
                        print(f"PASS  {name}", flush=True)
                    except TRANSFER_ERRORS as error:
                        checks[name] = {"status": "failed", "error": str(error)}
                        print(f"FAIL  {name} - {error}", file=sys.stderr, flush=True)
                if args.test_download_close_race:
                    try:
                        checks["download"] = test.close_download_race(frame)
                    except CLOSE_RACE_ERRORS as error:
                        checks["download"] = {"status": "failed", "reason": str(error)}
                    print(f"{checks['download']['status'].upper()}  download close race", flush=True)
                elif args.test_local_download or args.test_download_continuity:
                    checks["download"] = test.local_download(frame, continuity=args.test_download_continuity)
                    print(f"{checks['download']['status'].upper()}  download", flush=True)
            except TRANSFER_ERRORS as error:
                checks["startup"] = {"status": "failed", "error": str(error)}
                print(f"FAIL  startup - {error}", file=sys.stderr, flush=True)
            finally:
                if test.browser is not None:
                    test.browser.cleanup()
    required_download = args.test_download_continuity or args.test_download_close_race
    failed = (any(check["status"] == "failed" for check in checks.values())
              or (required_download and checks["download"]["status"] != "passed"))
    report["status"] = "failed" if failed else "passed"
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
