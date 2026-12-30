"""Verify WebView2 rich text and PNG clipboard transfers on a disposable Windows VM."""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import subprocess
import sys

from address_ops_live import AddressFixture, HostedAddressRun, PROFILE_ENV, STATION_ENV
from hosted_clipboard import HOSTED_CLIPBOARD, require_hosted_candidate
from hosted_screen_reader import Input, KEYEVENTF_KEYUP, key_event
from keyboard_nav import GuiThreadInfo
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, bind, loopback_fixture, win_error
from tabflows import mouse_coordinates
from video_link_live import HostedLinkInput
from wizard import disposable_workspace


SCOPE = "rich-clipboard"
PATH = "/astra-rich-clipboard"
TITLE = "Astra rich clipboard fixture"
EVENTS = ("ready", "copied-rich", "pasted-rich", "copied-png", "pasted-png", "unexpected")
PAGE = """<!doctype html><meta charset="utf-8"><title>@TITLE@</title>
<style>#test { position: fixed; inset: 0; display: grid; place-items: center; }
#editor { min-width: 18rem; min-height: 4rem; border: 1px solid; }</style>
<main id="test">
  <button type="button">Copy formatted fixture text</button>
  <div id="editor" contenteditable="true" aria-label="Paste fixture editor" hidden></div>
</main>
<script>
const button = document.querySelector('button');
const editor = document.querySelector('#editor');
const text = 'Astra fixture Ω';
const html = '<strong>' + text + '</strong>';
const pixels = '31,91,177,255,229,118,41,255';
const mark = event => navigator.sendBeacon(location.pathname + '/' + event);
const canvas = document.createElement('canvas');
canvas.width = 2;
canvas.height = 1;
const context = canvas.getContext('2d');
context.putImageData(new ImageData(Uint8ClampedArray.from(pixels.split(',')), 2, 1), 0, 0);
const image = new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
let stage = 'rich';
let copied = false;
button.addEventListener('click', async event => {
    if (!event.isTrusted || !navigator.userActivation.isActive || copied || stage === 'done') {
        return mark('unexpected');
    }
    copied = true;
    try {
        const data = stage === 'rich' ? {
            'text/plain': new Blob([text], {type: 'text/plain'}),
            'text/html': new Blob([html], {type: 'text/html'}),
        } : {'image/png': image};
        await navigator.clipboard.write([new ClipboardItem(data)]);
        editor.hidden = false;
        button.hidden = true;
        editor.focus();
        if (document.activeElement !== editor) return mark('unexpected');
        mark('copied-' + stage);
    } catch {
        mark('unexpected');
    }
});
editor.addEventListener('paste', async event => {
    const data = event.clipboardData;
    if (!event.isTrusted || !copied || !data || document.activeElement !== editor) {
        event.preventDefault();
        return mark('unexpected');
    }
    copied = false;
    if (stage === 'rich') {
        const formatted = new DOMParser().parseFromString(data.getData('text/html'), 'text/html');
        if (data.getData('text/plain') === text && formatted.querySelector('strong')?.textContent === text) return;
        event.preventDefault();
        return mark('unexpected');
    }
    event.preventDefault();
    const file = [...data.items].find(item => item.kind === 'file' && item.type === 'image/png')?.getAsFile();
    if (stage !== 'png' || !file) return mark('unexpected');
    stage = 'done';
    try {
        const bitmap = await createImageBitmap(file);
        const shapeMatches = bitmap.width === 2 && bitmap.height === 1;
        context.clearRect(0, 0, 2, 1);
        context.drawImage(bitmap, 0, 0);
        bitmap.close();
        mark(shapeMatches && String(context.getImageData(0, 0, 2, 1).data) === pixels ? 'pasted-png' : 'unexpected');
    } catch {
        mark('unexpected');
    }
});
editor.addEventListener('input', event => {
    const formatted = editor.querySelector('strong, b, span');
    if (!event.isTrusted || event.inputType !== 'insertFromPaste' || stage !== 'rich' ||
        editor.textContent !== text || formatted?.textContent !== text ||
        Number(getComputedStyle(formatted).fontWeight) < 600) return mark('unexpected');
    stage = 'png';
    editor.replaceChildren();
    editor.hidden = true;
    button.textContent = 'Copy fixture image';
    button.hidden = false;
    mark('pasted-rich');
});
addEventListener('load', () => mark(isSecureContext && navigator.clipboard && window.ClipboardItem ? 'ready' : 'unexpected'));
</script>
""".replace("@TITLE@", TITLE).encode("utf-8")


class RichClipboardFixture(AddressFixture):
    def do_GET(self):
        if self.path != PATH:
            return super().do_GET()
        with self.server.lock:
            self.server.gets[PATH] += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(PAGE)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; "
                         "style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'")
        self.end_headers()
        self.wfile.write(PAGE)

    def do_POST(self):
        origin = f"http://127.0.0.1:{self.server.server_port}"
        path, _, event = self.path.rpartition("/")
        if (self.headers.get("Origin") != origin or self.headers.get("Content-Length", "0") != "0"
                or path != PATH or event not in EVENTS):
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[event] += 1
        self.send_response(204)
        self.end_headers()


class RichClipboardRun(HostedAddressRun):
    def __init__(self, args, fixture, profile, isolated):
        super().__init__(args, fixture, profile, isolated)
        user = isolated.user
        self.sequence = bind(user, "GetClipboardSequenceNumber", w.DWORD)
        self.owner = bind(user, "GetClipboardOwner", w.HWND)
        self.send = bind(user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(Input), ctypes.c_int)
        self.url = f"http://127.0.0.1:{fixture.server_port}{PATH}"

    def wait_for_event(self, event):
        def observed():
            if self.fixture.beacons("unexpected"):
                raise SmokeFailure(f"The WebView2 document rejected the fixture action before {event}")
            return self.fixture.beacons(event) == 1

        self.wait(f"the fixture to report {event}", observed)

    def require_active_view(self, renderer):
        self.browser.require_owned(self.frame)
        self.isolated.window_thread(self.browser, self.frame)
        if (self.isolated.foreground() != self.frame or not self.isolated.is_child(self.frame, renderer)
                or self.browser.state(self.frame) != (f"{TITLE} — Astra", self.url)):
            raise SmokeFailure("The Astra fixture document lost foreground ownership")
        self.isolated.window_thread(self.browser, renderer)

    def copy(self, renderer, point):
        self.require_active_view(renderer)
        if not self.isolated.to_client(renderer, ctypes.byref(point)):
            raise win_error("ScreenToClient(WebView2 clipboard fixture)")
        position = mouse_coordinates((point.x, point.y))
        # The owned render window receives the click directly. The page also
        # requires WebView2 to report a trusted activation before writing.
        for message, flags in ((0x0200, 0), (0x0201, 1), (0x0202, 0)):
            if not self.native.post_message(renderer, message, flags, position):
                raise win_error("PostMessageW(WebView2 clipboard fixture click)")

    def require_fixture_clipboard(self, renderer, sequence):
        self.require_active_view(renderer)
        owner = self.owner()
        if (not owner or self.native.pid(owner) not in (self.browser.process.pid, self.native.pid(renderer))
                or self.sequence() != sequence):
            raise SmokeFailure("The clipboard no longer holds the Astra fixture payload")

    def paste(self, renderer, sequence):
        self.require_fixture_clipboard(renderer, sequence)
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if (not self.isolated.pointer.gui(0, ctypes.byref(info)) or info.active != self.frame
                or not info.focus or info.focus == self.frame
                or not (info.focus == renderer or self.isolated.is_child(info.focus, renderer))
                or info.capture or info.menu_owner or info.move_size
                or any(self.isolated.key_state(key) & 0x8000 for key in (VK_CONTROL, VK_SHIFT, 0x12, ord("V")))):
            raise SmokeFailure("The fixture editor does not own unmodified keyboard input")
        events = (Input * 4)(key_event(VK_CONTROL), key_event(ord("V")),
                             key_event(ord("V"), KEYEVENTF_KEYUP), key_event(VK_CONTROL, KEYEVENTF_KEYUP))
        sent = self.send(len(events), events, ctypes.sizeof(Input))
        if sent != len(events):
            releases = (Input * 2)(events[2], events[3])
            self.send(len(releases), releases, ctypes.sizeof(Input))
            raise SmokeFailure("Windows did not deliver the complete WebView2 paste shortcut")

    def run(self):
        self.browser = self.start_hosted_browser(self.url)
        try:
            self.open_address()
            self.wait_for_event("ready")
            for kind in ("rich", "png"):
                renderer, point = self.wait("the fixture WebView2 renderer", lambda: self.isolated.target(
                    self.browser, self.frame))
                self.require_active_view(renderer)
                before = self.sequence()
                self.copy(renderer, point)
                self.wait_for_event("copied-" + kind)
                sequence = self.sequence()
                if sequence in (0, before):
                    raise SmokeFailure(f"Copying {kind} did not change the hosted fixture clipboard")
                self.paste(renderer, sequence)
                self.wait_for_event("pasted-" + kind)
                self.require_fixture_clipboard(renderer, sequence)
                self.report[kind] = {"trusted_copy_and_paste": True, "clipboard_preserved_by_paste": True}
            self.report["events"] = {event: self.fixture.beacons(event) for event in EVENTS}
            with self.fixture.lock:
                self.report["document_requests"] = self.fixture.gets[PATH]
            expected_events = {event: int(event != "unexpected") for event in EVENTS}
            if self.report["events"] != expected_events or self.report["document_requests"] != 1:
                raise SmokeFailure("The clipboard fixture observed a duplicate document or unexpected action")
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.timeout = 8
    report = {"clipboard_scope": HOSTED_CLIPBOARD, "phase": "hosted admission"}
    output_ready = False
    try:
        if any(key in os.environ for key in ("ASTRA_DIAGNOSTIC_DESKTOP", STATION_ENV, PROFILE_ENV)):
            raise SmokeFailure("Rich clipboard verification requires a fresh hosted worker")
        require_hosted_candidate(args.exe, scope=SCOPE)
        report.update(phase="WebView2", sha256=os.environ["ASTRA_BUILD_SHA256"])
        args.out.mkdir(parents=True, exist_ok=False)
        output_ready = True
        with loopback_fixture() as fixture, disposable_workspace() as root:
            profile = root / "profile"
            profile.mkdir()
            fixture.gets = Counter()
            fixture.connects = Counter()
            fixture.RequestHandlerClass = RichClipboardFixture
            check = RichClipboardRun(args, fixture, profile, HostedLinkInput())
            report["checks"] = {"L232": check.report}
            check.run()
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    if output_ready:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=True))
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
