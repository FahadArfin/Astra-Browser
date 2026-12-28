"""Compare Astra's native EME report with capability negotiation on loopback.

    python -B tests/eme_live.py --exe target/release/astra.exe --out out/eme-live

Uses a disposable profile and an interactive Windows desktop. The fixture
requests temporary configurations without creating MediaKeys or sessions.
"""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
from threading import Lock, Thread

from media_controls import DIALOG_TEXT, MediaBrowser
from performance_settings import START_FRESH
from smoke import SmokeFailure, WM_CLOSE
from wizard import disposable_workspace


REPORT_TITLE = "Encrypted media capabilities"
BASELINES = {
    "widevine": "Widevine",
    "playready": "PlayReady (recommendation)",
    "clearkey": "Clear Key",
}
STATUS_TEXT = {
    "accepted": "Configuration accepted",
    "unsupported": "Configuration unavailable",
    "denied": "Access denied",
}
POLICY_TEXT = "This page’s permissions policy blocks encrypted media."

PAGE = b"""<!doctype html><meta charset="utf-8"><title>{title}</title>
<p>Local encrypted media capability fixture</p><script src="/eme.js" defer></script>"""
PROBE = b"""(async () => {
    const policy = document.permissionsPolicy ?? document.featurePolicy;
    const result = {
        secure: isSecureContext,
        allowed: policy?.allowsFeature?.("encrypted-media") ?? null,
        exposed: typeof navigator.requestMediaKeySystemAccess === "function"
    };
    if (result.secure && result.allowed !== false && result.exposed) {
        result.systems = {};
        const contentType = 'video/mp4; codecs="avc1.42E01E"';
        const systems = {
            widevine: "com.widevine.alpha",
            playready: "com.microsoft.playready.recommendation",
            clearkey: "org.w3.clearkey"
        };
        await Promise.all(Object.entries(systems).map(async ([name, system]) => {
            try {
                const access = await navigator.requestMediaKeySystemAccess(system, [{
                    distinctiveIdentifier: "not-allowed",
                    persistentState: "not-allowed",
                    sessionTypes: ["temporary"],
                    initDataTypes: ["cenc"],
                    videoCapabilities: [{contentType}]
                }]);
                const selected = access.getConfiguration();
                const matched = access.keySystem === system &&
                    selected.distinctiveIdentifier === "not-allowed" &&
                    selected.persistentState === "not-allowed" &&
                    selected.sessionTypes?.length === 1 && selected.sessionTypes[0] === "temporary" &&
                    selected.initDataTypes?.length === 1 && selected.initDataTypes[0] === "cenc" &&
                    selected.videoCapabilities?.length === 1 &&
                    selected.videoCapabilities[0].contentType === contentType &&
                    (selected.audioCapabilities?.length ?? 0) === 0;
                result.systems[name] = matched ? "accepted" : "unexpected-configuration";
            } catch (error) {
                if (error?.name === "NotSupportedError") result.systems[name] = "unsupported";
                else if (["SecurityError", "NotAllowedError"].includes(error?.name)) {
                    result.systems[name] = "denied";
                } else result.systems[name] = "unknown";
            }
        }));
    }
    await fetch(location.pathname, {
        method: "POST", headers: {"Content-Type": "application/json"}, body: JSON.stringify(result)
    });
})();"""

TITLES = {"/allowed": "Astra EME allowed fixture", "/blocked": "Astra EME blocked fixture"}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/eme.js":
            self.respond(PROBE, "text/javascript; charset=utf-8")
        elif self.path in TITLES:
            body = PAGE.replace(b"{title}", TITLES[self.path].encode("ascii"))
            self.respond(body, "text/html; charset=utf-8")
        else:
            self.send_error(404)

    def respond(self, body, content_type):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if self.path in TITLES:
            policy = "encrypted-media=()" if self.path == "/blocked" else "encrypted-media=(self)"
            self.send_header("Permissions-Policy", policy)
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'self'; connect-src 'self'")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if self.path not in TITLES:
            self.send_error(404)
            return
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 4096:
                raise ValueError("Unexpected report size")
            value = json.loads(self.rfile.read(size))
            if not isinstance(value, dict):
                raise ValueError("Expected an object")
        except (ValueError, UnicodeError):
            self.send_error(400)
            return
        with self.server.report_lock:
            self.server.reports[self.path] = value
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        self.send_error(403)

    def log_message(self, *_):
        pass


@contextmanager
def fixture():
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.report_lock = Lock()
        server.reports = {}
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def observe(browser, frame, server, path):
    url = f"http://127.0.0.1:{server.server_port}{path}"
    title = TITLES[path]

    def read_page():
        with server.report_lock:
            return server.reports.get(path)

    browser.navigate(frame, url)
    page = browser.wait(f"capability response from {title}", read_page)
    browser.wait(f"native title for {title}", lambda: browser.state(frame) == (f"{title} — Astra", url))
    browser.open_media_controls(frame)
    browser.choose("Control media on a tab", title, single=True)
    browser.choose("Media controls", f"{REPORT_TITLE}…")
    dialog = browser.dialog(REPORT_TITLE)
    text = browser.edit_text(browser.control(dialog, DIALOG_TEXT)).strip()
    browser.post(dialog, WM_CLOSE)
    browser.wait("EME dialog to close", lambda: dialog not in browser.owned_windows())
    return page, text


def verify_allowed(page, text):
    if page.get("secure") is not True or page.get("allowed") is not True:
        raise SmokeFailure("The allowed fixture did not receive a secure context with EME permission")
    if page.get("exposed") is False:
        if text != "WebView2 does not expose the EME API on this page.":
            raise SmokeFailure("The native report disagreed with the unavailable EME API")
        return None
    systems = page.get("systems")
    if page.get("exposed") is not True or not isinstance(systems, dict) or systems.keys() != BASELINES.keys():
        raise SmokeFailure("The fixture did not return all three EME capability outcomes")
    if "Selected page · Temporary sessions only" not in text or "cannot confirm protected playback" not in text:
        raise SmokeFailure("The native report omitted the EME checks' scope")
    lines = text.splitlines()
    for name, label in BASELINES.items():
        outcome = STATUS_TEXT.get(systems[name])
        if outcome is None or f"{label}    {outcome}" not in lines:
            raise SmokeFailure(f"The native report and independent negotiation did not agree for {label}")
    return systems


def verify(args, report):
    with disposable_workspace() as workspace, fixture() as server:
        browser = MediaBrowser(args.exe, workspace / "data", args.out, server.server_port, args.timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.wait("Astra browser frame", lambda: next(iter(browser.frames()), None))
            page, text = observe(browser, frame, server, "/allowed")
            report["allowed_report"] = text
            report["baseline"] = verify_allowed(page, text)

            page, text = observe(browser, frame, server, "/blocked")
            report["blocked_report"] = text
            if page.get("secure") is not True or page.get("allowed") is not False or text != POLICY_TEXT:
                raise SmokeFailure("The native dialog did not report the loopback Permissions-Policy denial")
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=25)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Provide an existing Windows Astra executable and a finite positive timeout")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"executable": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    try:
        verify(args, report)
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr)
    else:
        report["status"] = "passed"
        accepted = [name for name, result in (report["baseline"] or {}).items() if result == "accepted"]
        report["accepted_temporary_configurations"] = accepted
        print("PASS  Native EME capability and policy reports agreed with WebView2")
        print("Accepted temporary configurations: " + (", ".join(accepted) or "none observed"))
    (args.out / "eme-live-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
