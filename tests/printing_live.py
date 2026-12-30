"""Check Astra's WebView2 print preview and local PDF export on an isolated desktop."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import threading
import time

from features import GW_OWNER, VK_ESCAPE
from isolated_checks import check_desktop
from performance_settings import START_FRESH
from reading_live import ReadingBrowser
from smoke import (
    FixtureHandler, FixtureServer, Smoke, SmokeFailure, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, bind,
    win_error,
)
from wheel_live import IsolatedWheel, WEBVIEW_RENDER_CLASS
from wizard import BM_CLICK, DETAIL_TEXT, EDIT1, FILENAME_COMBO, IDOK, assert_equal, disposable_workspace


TITLE = "Astra Printing Fixture"
DIALOG_TITLE = "Print to a new PDF file"
EXISTING_FILE_MESSAGE = "A file with that name already exists. Choose a new PDF filename."
DEFAULT_NAMES = {"page", "page.pdf"}
EM_SETSEL = 0x00B1
EM_REPLACESEL = 0x00C2
PRINT_LINK = "/print-document/paper"
SCREEN_LINK = "/print-document/screen"
PAGE = f"""<!doctype html><meta charset="utf-8"><title>{TITLE}</title>
<link rel="icon" href="data:,">
<style>
.for-print {{ display: none }}
@media print {{ .for-print {{ display: block }} .for-screen {{ display: none }} }}
</style>
<h1>Harbor tide records</h1>
<p>Two harbor readings were recorded at the east pier.</p>
<a class="for-print" href="{PRINT_LINK}">Printed source reference</a>
<a class="for-screen" href="{SCREEN_LINK}">Screen source reference</a>
<script>
const documentId = location.pathname.split('/').pop();
let sequence = 0;
const report = event => navigator.sendBeacon(`/print-event/${{documentId}}/${{event}}/${{++sequence}}`);
addEventListener('load', () => report('ready'), {{once: true}});
addEventListener('beforeprint', () => report('beforeprint'));
addEventListener('afterprint', () => report('afterprint'));
</script>
""".encode("utf-8")


class PrintingHandler(FixtureHandler):
    def do_GET(self):
        if self.path not in {"/smoke/printing", "/smoke/printing-preview"}:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(PAGE)))
        self.end_headers()
        self.wfile.write(PAGE)

    def do_POST(self):
        event = re.fullmatch(
            r"/print-event/(printing|printing-preview)/(ready|beforeprint|afterprint)/([1-9][0-9]{0,2})",
            self.path,
        )
        if event is None:
            self.send_error(404)
            return
        document, name, sequence = event.groups()
        with self.server.lock:
            key = (document, name)
            self.server.ready[key] = max(self.server.ready[key], int(sequence))
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        self.send_error(403)


@contextmanager
def printing_fixture():
    with FixtureServer() as server:
        server.RequestHandlerClass = PrintingHandler
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def require_new_file(path):
    try:
        path.lstat()
    except FileNotFoundError:
        return
    raise SmokeFailure("The disposable PDF path is already occupied")


class PrintingBrowser(ReadingBrowser):
    def owned_dialog(self, isolated, frame, title):
        dialog = self.dialog(title)
        isolated.window_thread(self, dialog)
        get_window = bind(isolated.user, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        assert_equal(get_window(dialog, GW_OWNER), frame, f"{title} dialog owner")
        return dialog

    def save_pdf(self, isolated, frame, path, *, already_exists=False):
        dialog = self.owned_dialog(isolated, frame, DIALOG_TITLE)

        def filename_edit():
            candidates = []
            for child in self.owned_windows(dialog):
                name = self.class_of(child).casefold()
                if (name != "edit" and not name.startswith("richedit")) or not self.is_enabled(child):
                    continue
                if self.edit_text(child).strip('"').casefold() not in DEFAULT_NAMES:
                    continue
                candidates.append(child)
            if len(candidates) == 1:
                return candidates[0]
            for child in candidates:
                parent = self.get_parent(child)
                if parent == dialog and self.control_id(child) == EDIT1:
                    return child
                while parent and parent != dialog and self.owns(parent):
                    if self.control_id(parent) == FILENAME_COMBO:
                        return child
                    parent = self.get_parent(parent)
            return None

        edit = self.wait("the seeded PDF filename field", filename_edit)
        # The Explorer-style picker can seed its filename after creating its edit.
        time.sleep(0.30)
        assert_equal(filename_edit(), edit, "PDF filename field after initialization")
        isolated.window_thread(self, edit)
        self.scalar(edit, EM_SETSEL, 0, -1)
        self.send(edit, EM_REPLACESEL, 1, ctypes.create_unicode_buffer(str(path)))
        time.sleep(0.20)

        save = self.control(dialog, IDOK)
        isolated.window_thread(self, save)
        assert_equal(self.class_of(save).casefold(), "button", "PDF save control class")
        assert_equal(self.edit_text(save).replace("&", "").strip().casefold(), "save", "PDF save button")
        assert_equal(self.edit_text(edit), str(path), "PDF destination before saving")
        assert_equal(path.parent.resolve(strict=True), path.parent, "Disposable PDF directory")
        if already_exists:
            assert_equal(path.is_file(), True, "Existing PDF before duplicate save")
        else:
            require_new_file(path)
        self.post(save, BM_CLICK)
        self.wait("the PDF save dialog to close", lambda: not self.owns(dialog))


def inspect_pdf(path, origin):
    with path.open("rb") as document:
        pdf = document.read(2 * 1024 * 1024)
        if document.read(1):
            raise SmokeFailure("The one-page fixture PDF exceeded 2 MiB")
    if not pdf.startswith(b"%PDF-") or not pdf.rstrip().endswith(b"%%EOF"):
        raise SmokeFailure("The generated file is missing its PDF header or trailer")
    assert_equal(len(re.findall(rb"/Type\s*/Page\b", pdf)), 1, "PDF page count")
    if not re.search(rb"/Subtype\s*/Link\b", pdf):
        raise SmokeFailure("The generated document has no link annotation")
    links = re.findall(rb"/URI\s*\(([^()\r\n]*)\)", pdf)
    if (origin + PRINT_LINK).encode("ascii") not in links:
        raise SmokeFailure("The PDF is missing the fixture's print-only link")
    if (origin + SCREEN_LINK).encode("ascii") in links:
        raise SmokeFailure("The PDF retained the fixture's screen-only link")
    return {
        "filename": path.name,
        "bytes": len(pdf),
        "sha256": hashlib.sha256(pdf).hexdigest(),
        "page_count": 1,
        "print_only_link_present": True,
        "screen_only_link_absent": True,
    }


def verify_preview(browser, isolated, frame, server):
    native = browser.native
    (render, _) = browser.wait("the loopback WebView2 render widget", lambda: isolated.target(browser, frame))
    webview_pid = native.pid(render)
    if not webview_pid:
        raise SmokeFailure("The loopback WebView2 render widget disappeared")

    def render_widgets():
        widgets = {}

        @native.enumerator
        def visit(hwnd, _):
            pid = wintypes.DWORD()
            thread = native.window_pid(hwnd, ctypes.byref(pid))
            if thread and pid.value == webview_pid:
                name = ctypes.create_unicode_buffer(128)
                native.class_name(hwnd, name, len(name))
                if name.value == WEBVIEW_RENDER_CLASS:
                    widgets[hwnd] = thread
            return True

        browser.require_owned(frame)
        browser.enum_children(frame, visit, 0)
        return widgets

    prior_widgets = render_widgets()
    prior_before = server.beacons(("printing-preview", "beforeprint"))
    prior_after = server.beacons(("printing-preview", "afterprint"))
    assert_equal((prior_before, prior_after), (0, 0), "Print preview event baseline")

    def preview_widget():
        event = server.beacons(("printing-preview", "beforeprint"))
        matches = [(hwnd, thread) for hwnd, thread in render_widgets().items()
                   if hwnd not in prior_widgets and native.visible(hwnd)]
        if event > prior_before and len(matches) == 1:
            return (*matches[0], event)
        return None

    browser.page_command(frame, isolated, "r")  # Page → P&rint preview…
    try:
        hwnd, thread, before_print = browser.wait("a new WebView2 render widget and beforeprint", preview_widget)
    except SmokeFailure as error:
        event = server.beacons(("printing-preview", "beforeprint"))
        count = len(render_widgets().keys() - prior_widgets.keys())
        raise SmokeFailure(f"{error} beforeprint event sequence: {event}. New render widgets: {count}.") from error

    assert_equal(isolated.window_thread(browser, hwnd), thread, "Print preview widget thread")
    assert_equal(preview_widget(), (hwnd, thread, before_print), "Verified Print preview target")
    after_before_escape = server.beacons(("printing-preview", "afterprint"))
    escape = 1 | ((native.map_key(VK_ESCAPE, 4) & 0xFF) << 16)
    if not native.post_message(hwnd, WM_KEYDOWN, VK_ESCAPE, escape):
        raise win_error("PostMessageW(Escape) to the Print preview widget")
    if render_widgets().get(hwnd) == thread and native.visible(hwnd):
        if not native.post_message(hwnd, WM_KEYUP, VK_ESCAPE, ctypes.c_int32(escape | (3 << 30)).value):
            raise win_error("PostMessageW(Escape release) to the Print preview widget")

    browser.wait("the owned Print preview widget to close after Escape",
                 lambda: render_widgets().get(hwnd) != thread or not native.visible(hwnd))
    deadline = time.monotonic() + 0.75
    after_print = server.beacons(("printing-preview", "afterprint"))
    while after_print <= prior_after and time.monotonic() < deadline:
        time.sleep(0.05)
        after_print = server.beacons(("printing-preview", "afterprint"))
    if after_print and after_print <= before_print:
        raise SmokeFailure("The fixture reported afterprint before beforeprint")
    return {
        "window_class": WEBVIEW_RENDER_CLASS,
        "beforeprint_sequence": before_print,
        "afterprint_sequence": after_print or None,
        "afterprint_observed_before_escape": bool(after_before_escape),
        "closed_by_escape": True,
    }


def exercise(smoke, isolated, workspace, report):
    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame with an address edit", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    smoke.blank_tab(frame)

    server = smoke.server
    url = server.url("printing")
    expected_page = (f"{TITLE} \u2014 Astra", url)
    browser.navigate(frame, url)
    smoke.wait("the print fixture to load", lambda: browser.state(frame) == expected_page
               and server.beacons(("printing", "ready")))

    destination = workspace / "printing"
    destination.mkdir()
    path = destination / "Astra \u2013 mar\u00e9es.PDF"
    browser.page_command(frame, isolated, "p")  # Page → Print to &PDF…
    browser.save_pdf(isolated, frame, path)
    browser.wait(
        "the new PDF and removal of its staging directory",
        lambda: path.is_file() and [entry.name for entry in destination.iterdir()] == [path.name],
    )
    origin = f"http://127.0.0.1:{server.server_port}"
    report["pdf"] = inspect_pdf(path, origin)
    print("PASS  Print to PDF produced a one-page document with the fixture's print-only link", flush=True)

    original = path.stat()
    browser.page_command(frame, isolated, "p")
    browser.save_pdf(isolated, frame, path, already_exists=True)
    error = browser.owned_dialog(isolated, frame, "Print to PDF")
    message = browser.control(error, DETAIL_TEXT)
    isolated.window_thread(browser, message)
    assert_equal(browser.edit_text(message), EXISTING_FILE_MESSAGE, "Duplicate PDF destination message")
    browser.close_dialog(error)
    assert_equal(path.stat().st_ino, original.st_ino, "Original PDF file identity")
    assert_equal(inspect_pdf(path, origin), report["pdf"], "Original PDF after duplicate save")
    assert_equal([entry.name for entry in destination.iterdir()], [path.name], "PDF directory contents")
    report["existing_destination"] = {"rejected": True, "original_preserved": True}
    print("PASS  Print to PDF rejected a duplicate filename and preserved the original", flush=True)

    # A fresh fixture document gives preview its own event sequence. Delayed
    # events from PDF export remain associated with the first document.
    url = server.url("printing-preview")
    expected_page = (f"{TITLE} \u2014 Astra", url)
    browser.navigate(frame, url)
    smoke.wait("the fresh preview fixture to load", lambda: browser.state(frame) == expected_page
               and server.beacons(("printing-preview", "ready")))
    report["preview"] = verify_preview(browser, isolated, frame, server)
    assert_equal(browser.state(frame), expected_page, "Page after canceling Print preview")
    print("PASS  The owned WebView2 Print preview opened and closed", flush=True)
    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 4
    started = time.monotonic()
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {"exe": str(args.exe), "sha256": checksum, "status": "failed"}
    try:
        with disposable_workspace() as workspace, printing_fixture() as server:
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            browser = PrintingBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, workspace, report)
            finally:
                browser.cleanup()
        report["status"] = "passed"
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - started, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
