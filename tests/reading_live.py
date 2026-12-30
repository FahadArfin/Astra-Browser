"""Check native Reader mode, page screenshots and website appearance on an isolated desktop."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from html import escape
import json
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time

from isolated_checks import check_desktop
from performance_settings import CB_ERR, CB_SELECTSTRING, START_FRESH, SettingsBrowser
from settings_tab import notify_combo_changed, settings_status
from smoke import FixtureHandler, FixtureServer, Smoke, SmokeFailure, WM_CLOSE, bind
from wheel_live import IsolatedWheel
from msaa_live import click_main_menu
from wizard import (
    BM_CLICK, DETAIL_TEXT, EDIT1, FILENAME_COMBO, IDOK, WM_CHAR,
    assert_equal, disposable_workspace,
)


TITLE = "Astra Reading Fixture"
ARTICLE_HEADING = "The harbor survey"
ARTICLE_TEXT = "Survey crews recorded two tide levels at the east pier and tagged them <east>."
EXCLUDED = ("Navigation marker", "Hidden article marker", "Other main marker", "Brief card")
READER_SIZE = 102
READER_FONT = 104
WM_GETFONT = 0x0031
PAGE_THEME = 118
DEFAULT_SCREENSHOT_NAMES = {"screenshot", "screenshot.png"}
PALETTES = {"light": ((236, 214, 99), (81, 167, 224)), "dark": ((34, 50, 70), (74, 38, 80))}


def fixture_html():
    def stops(scheme):
        left, right = ("#%02x%02x%02x" % color for color in PALETTES[scheme])
        return f"linear-gradient(to right, {left} 50%, {right} 50%)"

    return f"""<!doctype html><meta charset="utf-8"><title>{TITLE}</title>
<link rel="icon" href="data:,">
<style>
html {{background: {stops('light')}; color: #15212b; forced-color-adjust: none}}
@media (prefers-color-scheme: dark) {{html {{background: {stops('dark')}; color: #f7f9ff}}}}
</style>
<nav><article><p>{(EXCLUDED[0] + ' ') * 10}</p></article></nav>
<article><p>{EXCLUDED[3]}</p></article>
<article><h1>{ARTICLE_HEADING}</h1><p>{escape(ARTICLE_TEXT)}</p><p hidden>{EXCLUDED[1]}</p></article>
<main>{EXCLUDED[2]}</main>
<script>
const prefersDark = matchMedia('(prefers-color-scheme: dark)');
const report = () => navigator.sendBeacon('/reading-scheme/' + (prefersDark.matches ? 'dark' : 'light'));
addEventListener('load', report, {{once: true}});
prefersDark.addEventListener('change', report);
</script>
""".encode("utf-8")


class ReadingHandler(FixtureHandler):
    def do_GET(self):
        # Reject absolute proxy URLs and every route outside this fixture.
        if self.path != "/smoke/reading":
            self.send_error(404)
            return
        body = fixture_html()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        scheme = self.path.removeprefix("/reading-scheme/")
        if not self.path.startswith("/reading-scheme/") or scheme not in PALETTES:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.ready[scheme] += 1
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        self.send_error(403)


@contextmanager
def reading_fixture():
    with FixtureServer() as server:
        server.RequestHandlerClass = ReadingHandler
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class ReadingBrowser(SettingsBrowser):
    def popup(self, exclude=None):
        return next((hwnd for hwnd in self.owned_windows()
                     if hwnd != exclude and self.class_of(hwnd) == "#32768"), None)

    def page_command(self, frame, isolated, key):
        click_main_menu(self, frame)
        root = self.wait("the Astra menu", self.popup)
        isolated.window_thread(self, root)
        self.post(root, WM_CHAR, ord("p"), 1)
        page = self.wait("the Page submenu", lambda: self.popup(exclude=root))
        isolated.window_thread(self, page)
        self.post(page, WM_CHAR, ord(key), 1)
        self.wait("the Page menu to close", lambda: not self.popup())

    def close_dialog(self, dialog):
        self.post(self.control(dialog, IDOK), BM_CLICK)
        self.wait("the dialog to close", lambda: not self.owns(dialog))

    def select_reader_typography(self, reader, edit, control_id, initial, label):
        combo = self.control(reader, control_id)
        assert_equal(self.mode(combo), initial, "Initial Reader typography")
        before = self.scalar(edit, WM_GETFONT)
        if self.send(combo, CB_SELECTSTRING, CB_ERR, ctypes.create_unicode_buffer(label)) == CB_ERR:
            raise SmokeFailure(f"Missing Reader typography option {label!r}")
        assert_equal(self.mode(combo), label, "Selected Reader typography")
        notify_combo_changed(self, reader, combo, control_id)
        after = self.scalar(edit, WM_GETFONT)
        if not before or not after or after == before:
            raise SmokeFailure(f"Reader typography selection {label!r} did not change the font")

    def set_website_appearance(self, isolated, label):
        dialog = self.open_settings("Appearance")
        isolated.window_thread(self, dialog)
        combo = self.control(dialog, PAGE_THEME)
        if self.send(combo, CB_SELECTSTRING, CB_ERR, ctypes.create_unicode_buffer(label)) == CB_ERR:
            raise SmokeFailure(f"Missing website appearance option {label!r}")
        assert_equal(self.mode(combo), label, "Selected website appearance")
        notify_combo_changed(self, dialog, combo, PAGE_THEME)
        self.wait("website appearance to apply live", lambda: settings_status(self, dialog) == "Changes saved")
        self.close_settings(dialog)

    def save_path(self, dialog, path):
        def filename_edit():
            named = []
            classic = []
            for child in self.owned_windows(dialog):
                name = self.class_of(child).casefold()
                if (name != "edit" and not name.startswith("richedit")) or not self.is_enabled(child):
                    continue
                # Modern common dialogs can host this edit inside a DirectUI
                # pane with shell-specific IDs. The Save dialog seeded its name.
                if self.edit_text(child).strip('"').casefold() in DEFAULT_SCREENSHOT_NAMES:
                    named.append(child)
                parent = self.get_parent(child)
                if parent == dialog and self.control_id(child) == EDIT1:
                    classic.append(child)
                while parent and parent != dialog and self.owns(parent):
                    if self.control_id(parent) == FILENAME_COMBO:
                        classic.append(child)
                        break
                    parent = self.get_parent(parent)
            matches = named or classic
            return matches[0] if len(matches) == 1 else None

        try:
            edit = self.wait("the screenshot filename field", filename_edit)
        except (OSError, SmokeFailure) as error:
            children = []

            @self.native.enumerator
            def visit(hwnd, _):
                if self.owns(hwnd):
                    parent = self.get_parent(hwnd)
                    children.append({
                        "class": self.class_of(hwnd), "id": self.control_id(hwnd),
                        "parent_class": self.class_of(parent) if parent and self.owns(parent) else None,
                        "visible": bool(self.native.visible(hwnd)), "enabled": bool(self.is_enabled(hwnd)),
                    })
                return len(children) < 36

            if self.owns(dialog):
                self.enum_children(dialog, visit, 0)
            raise SmokeFailure(f"{error} Save dialog controls (up to 36): {children!r}") from error
        # Shell initialization can replace the seed after the field first
        # appears. Replace the selection as an edit so the filename model
        # observes EN_CHANGE, then confirm the owned control still agrees.
        time.sleep(0.30)
        if not self.owns(edit) or self.edit_text(edit).strip('"').casefold() not in DEFAULT_SCREENSHOT_NAMES:
            raise SmokeFailure("Save dialog unexpectedly changed its default name")
        if not self.native.send_timeout(edit, 0x00B1, 0, -1, 0x23, 750, ctypes.byref(ctypes.c_size_t())):
            raise SmokeFailure("Could not select the proposed filename")  # EM_SETSEL
        self.send(edit, 0x00C2, 1, ctypes.create_unicode_buffer(str(path)))  # EM_REPLACESEL
        time.sleep(0.20)
        assert_equal(Path(self.edit_text(edit)), path, "Screenshot filename")
        self.close_dialog(dialog)


class GdiPlusStartupInput(ctypes.Structure):
    _fields_ = [("version", wintypes.UINT), ("debug_callback", ctypes.c_void_p),
                ("no_background_thread", wintypes.BOOL), ("no_external_codecs", wintypes.BOOL)]


def require_gdi_success(status, operation):
    if status:
        raise SmokeFailure(f"{operation} failed with GDI+ status {status}")


def inspect_png(path, scheme):
    with path.open("rb") as stream:
        if stream.read(8) != b"\x89PNG\r\n\x1a\n":
            raise SmokeFailure("The saved screenshot does not have a PNG signature")

    gdip = ctypes.WinDLL("gdiplus.dll")
    pointer, reference = ctypes.c_void_p, ctypes.byref
    startup = bind(gdip, "GdiplusStartup", ctypes.c_int, ctypes.POINTER(ctypes.c_size_t),
                   ctypes.POINTER(GdiPlusStartupInput), pointer)
    shutdown = bind(gdip, "GdiplusShutdown", None, ctypes.c_size_t)
    load = bind(gdip, "GdipCreateBitmapFromFile", ctypes.c_int, wintypes.LPCWSTR, ctypes.POINTER(pointer))
    dispose = bind(gdip, "GdipDisposeImage", ctypes.c_int, pointer)
    get_pixel = bind(gdip, "GdipBitmapGetPixel", ctypes.c_int, pointer, ctypes.c_int, ctypes.c_int,
                     ctypes.POINTER(wintypes.DWORD))
    token, image = ctypes.c_size_t(), pointer()
    config = GdiPlusStartupInput(version=1, no_external_codecs=True)
    require_gdi_success(startup(reference(token), reference(config), None), "GdiplusStartup")
    try:
        require_gdi_success(load(str(path), reference(image)), "Decode screenshot")
        dimensions = []
        for name in ("Width", "Height"):
            measure = bind(gdip, "GdipGetImage" + name, ctypes.c_int, pointer, ctypes.POINTER(wintypes.UINT))
            value = wintypes.UINT()
            require_gdi_success(measure(image, reference(value)), "Read screenshot " + name.lower())
            dimensions.append(value.value)
        width, height = dimensions
        if width < 160 or height < 120:
            raise SmokeFailure(f"The screenshot viewport is too small: {width} × {height}")

        samples = []
        for x, expected in zip((width // 4, 3 * width // 4), PALETTES[scheme]):
            for y in (height // 2, 3 * height // 4):
                color = wintypes.DWORD()
                require_gdi_success(get_pixel(image, x, y, reference(color)), "Sample screenshot pixel")
                rgb = tuple((color.value >> shift) & 255 for shift in (16, 8, 0))
                if color.value >> 24 != 255 or any(abs(a - b) > 3 for a, b in zip(rgb, expected)):
                    raise SmokeFailure(f"{scheme.title()} screenshot pixel at ({x}, {y}): {rgb}, expected {expected}")
                samples.append({"xy": [x, y], "rgb": rgb, "expected_rgb": expected})
        return {"dimensions": dimensions, "sampled_pixels": samples}
    finally:
        if image:
            dispose(image)
        shutdown(token)


def capture_page(browser, isolated, frame, workspace, output, scheme):
    browser.page_command(frame, isolated, "o")  # Page → Capture screensh&ot…
    dialog = browser.dialog("Save screenshot")
    isolated.window_thread(browser, dialog)
    filename = f"page-{scheme}.png"
    path = workspace / filename
    browser.save_path(dialog, path)
    try:
        browser.wait(f"the saved {scheme} screenshot", path.is_file)
    except SmokeFailure as error:
        files = [(file.name, file.stat().st_size) for file in workspace.iterdir() if file.is_file()]
        raise SmokeFailure(f"{error} Disposable output files were {files!r}") from error
    evidence = inspect_png(path, scheme)
    shutil.copyfile(path, output / filename)
    return {"file": filename, **evidence}


def exercise(smoke, isolated, workspace, report):
    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame with an address edit", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    smoke.blank_tab(frame)

    browser.set_website_appearance(isolated, "Light")
    server = smoke.server
    url = server.url("reading")
    expected_page = (f"{TITLE} \u2014 Astra", url)
    browser.navigate(frame, url)
    smoke.wait("the ready fixture in light mode",
               lambda: browser.state(frame) == expected_page and server.beacons("light"))

    browser.page_command(frame, isolated, "e")  # Page → R&eader mode
    reader = browser.dialog("Reader")
    isolated.window_thread(browser, reader)
    edit = browser.control(reader, DETAIL_TEXT)
    text = browser.edit_text(edit)
    paragraphs = [line for line in text.splitlines() if line]
    assert_equal(paragraphs, [TITLE, ARTICLE_HEADING, ARTICLE_TEXT], "Reader text")
    browser.select_reader_typography(reader, edit, READER_SIZE, "Medium", "Extra large")
    browser.select_reader_typography(reader, edit, READER_FONT, "Serif", "Sans serif")
    assert_equal(browser.edit_text(edit), text, "Reader text after adjusting typography")
    browser.close_dialog(reader)
    assert_equal(browser.state(frame), expected_page, "Page after closing Reader")
    report["reader"] = {"paragraphs": paragraphs, "excluded_markers": list(EXCLUDED),
                        "typography": ["Extra large", "Sans serif"], "source_preserved": True}
    print("PASS  Reader extracted the article, adjusted its typography, and preserved the source page", flush=True)

    report["screenshot"] = capture_page(browser, isolated, frame, workspace, smoke.args.out, "light")
    print("PASS  Native Save screenshot produced a decoded PNG with the fixture colors", flush=True)

    preceding_dark = server.beacons("dark")
    browser.set_website_appearance(isolated, "Dark")
    smoke.wait("the open fixture to observe a dark color scheme", lambda: server.beacons("dark") > preceding_dark)
    dark_png = capture_page(browser, isolated, frame, workspace, smoke.args.out, "dark")
    preceding_light = server.beacons("light")
    browser.set_website_appearance(isolated, "Light")
    smoke.wait("the open fixture to return to a light color scheme", lambda: server.beacons("light") > preceding_light)
    assert_equal(browser.state(frame), expected_page, "Page after website appearance changes")
    report["website_appearance"] = {"sequence": ["light", "dark", "light"], "dark_screenshot": dark_png}
    print("PASS  The website appearance setting changed the open page and returned it to light", flush=True)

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
    args.timeout = 3
    started = time.monotonic()
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "exe": str(args.exe),
        "sha256": checksum,
        "status": "failed",
        "scope": "One semantic loopback article on WebView2. Dark mode exercises the profile preference on a page that responds to prefers-color-scheme.",
    }
    try:
        with disposable_workspace() as workspace, reading_fixture() as server:
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            browser = ReadingBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, workspace, report)
            finally:
                browser.cleanup()
        report["status"] = "passed"
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - started, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
