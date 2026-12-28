"""Play a generated CENC video through WebView2 Clear Key on loopback.

Use isolated_checks.py with case eme_playback_live and set
ASTRA_TEST_SHAKA_PACKAGER to an official Windows Shaka Packager executable.
FFmpeg with libx264 is required.
"""

import argparse
from base64 import urlsafe_b64encode
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
from threading import Event, Lock, Thread
from xml.etree import ElementTree

from isolated_checks import check_desktop
from media_controls import MediaBrowser, verify_playback_state
from performance_settings import START_FRESH
from playback import ffmpeg_path
from runner import Browser, verify_profile_policy
from smoke import SmokeFailure
from wizard import disposable_workspace


TITLE = "Astra Clear Key playback fixture"
WIDTH, HEIGHT = 320, 180
PAGE = f"""<!doctype html><meta charset="utf-8"><title>{TITLE}</title>
<video width="{WIDTH}" height="{HEIGHT}" muted playsinline loop></video>
<script src="/eme-playback.js" type="module"></script>""".encode("utf-8")
SCRIPT = Path(__file__).with_name("fixtures") / "eme_playback.js"


def base64url(value):
    return urlsafe_b64encode(value).decode("ascii").rstrip("=")


def generate(directory, ffmpeg, packager, kid, key):
    subprocess.run([
        str(ffmpeg), "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i",
        f"testsrc2=s={WIDTH}x{HEIGHT}:r=24:d=12", "-an", "-c:v", "libx264", "-preset", "ultrafast",
        "-profile:v", "baseline", "-level:v", "3.0", "-pix_fmt", "yuv420p", "-threads", "2",
        "-g", "96", "-sc_threshold", "0", "-bf", "0", "synthetic.mp4",
    ], cwd=directory, check=True, timeout=15)
    try:
        packaged = subprocess.run([
            str(packager), "in=synthetic.mp4,stream=video,init_segment=init.mp4,"
            "segment_template=encrypted-$Number$.m4s,drm_label=VIDEO",
            "--enable_raw_key_encryption", "--keys", f"label=VIDEO:key_id={kid.hex()}:key={key.hex()}",
            "--protection_scheme", "cenc", "--protection_systems", "CommonSystem", "--clear_lead", "0",
            "--segment_duration", "4", "--generate_static_live_mpd", "--mpd_output", "encrypted.mpd",
        ], cwd=directory, text=True, capture_output=True, timeout=15)
    except subprocess.TimeoutExpired:
        raise SmokeFailure("Shaka Packager timed out encrypting the synthetic clip") from None
    if packaged.returncode:
        detail = packaged.stderr.replace(key.hex(), "[fixture key]").strip()
        raise SmokeFailure(f"Shaka Packager returned {packaged.returncode}: {detail}")

    manifest = ElementTree.parse(directory / "encrypted.mpd")
    representation = manifest.find(".//{*}Representation")
    codec = representation.get("codecs", "") if representation is not None else ""
    if not re.fullmatch(r"avc1\.[0-9a-fA-F]{6}", codec):
        raise SmokeFailure("Shaka Packager did not identify an AVC representation")
    mime = f'video/mp4; codecs="{codec}"'
    paths = ["init.mp4", *(f"encrypted-{index}.m4s" for index in range(1, 4))]
    media = {f"/{name}": (directory / name).read_bytes() for name in paths}
    configuration = {"mime": mime, "kid": base64url(kid), "resources": list(media)}
    evidence = {
        "source": "FFmpeg testsrc2, 320×180 at 24 fps for 12 seconds",
        "scheme": "cenc",
        "clear_lead_seconds": 0,
        "mime": mime,
        "media_sha256": {path: hashlib.sha256(data).hexdigest() for path, data in media.items()},
    }
    return configuration, media, evidence


class Handler(BaseHTTPRequestHandler):
    def respond(self, status, body=b"", content_type="application/json"):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if self.path == "/":
            self.send_header("Permissions-Policy", "encrypted-media=(self)")
            self.send_header("Content-Security-Policy",
                             "default-src 'none'; script-src 'self'; connect-src 'self'; media-src blob:")
        self.end_headers()
        if body:
            self.wfile.write(body)

    def do_GET(self):
        if self.path == "/finish":
            self.respond(204 if self.server.finish.wait(self.server.timeout) else 408)
        elif self.path in self.server.resources:
            body, content_type = self.server.resources[self.path]
            self.respond(200, body, content_type)
        else:
            self.respond(404)

    def do_POST(self):
        if self.headers.get("Origin") != self.server.origin or self.path not in {"/license", "/report"}:
            self.respond(403)
            return
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 4096:
                raise ValueError("Invalid request length")
            value = json.loads(self.rfile.read(size))
            if not isinstance(value, dict):
                raise ValueError("Expected an object")
        except (ValueError, UnicodeError):
            self.respond(400)
            return

        with self.server.lock:
            if self.path == "/license":
                if (value != self.server.license_request or "waiting" not in self.server.events
                        or self.server.licenses_issued != 0):
                    return self.respond(403)
                self.server.licenses_issued += 1
                return self.respond(200, self.server.license_response)
            event = value.get("event")
            if event not in ("waiting", "playing", "closed", "error") or event in self.server.events:
                return self.respond(400)
            self.server.events[event] = value
        self.respond(204)

    def do_CONNECT(self):
        self.respond(403)

    def log_message(self, *_):
        pass


@contextmanager
def fixture(config, media, key, timeout):
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.origin = f"http://127.0.0.1:{server.server_port}"
        server.timeout = timeout
        server.resources = {
            "/": (PAGE, "text/html; charset=utf-8"),
            "/eme-playback.js": (SCRIPT.read_bytes(), "text/javascript; charset=utf-8"),
            "/media.json": (json.dumps(config).encode("utf-8"), "application/json"),
            **{path: (body, "video/mp4") for path, body in media.items()},
        }
        server.license_request = {"kids": [config["kid"]], "type": "temporary"}
        server.license_response = json.dumps({
            "type": "temporary", "keys": [{"kty": "oct", "kid": config["kid"], "k": base64url(key)}],
        }).encode("utf-8")
        server.lock = Lock()
        server.events = {}
        server.licenses_issued = 0
        server.finish = Event()
        worker = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.finish.set()
            server.shutdown()
            worker.join()


def wait_event(browser, server, event):
    def read():
        with server.lock:
            if error := server.events.get("error"):
                raise SmokeFailure(f"The WebView2 fixture failed: {error!r}")
            return server.events.get(event)

    return browser.wait(f"encrypted playback report {event!r}", read)


def verify_playback(waiting, playing, licenses_issued):
    if (waiting["requestType"] != "license-request" or waiting["initDataType"] != "cenc"
            or waiting["elapsedMs"] < 700 or waiting["count"] != 0
            or any(snapshot["total"] != 0 or not 0 <= snapshot["time"] < .1
                   for snapshot in (waiting["before"], waiting["after"]))):
        raise SmokeFailure(f"Encrypted video advanced before receiving its license: {waiting!r}")
    frames = playing["presentation"]
    first, last = frames["first"], frames["last"]
    quality = playing["quality"]
    if (licenses_issued != 1 or playing["keySystem"] != "org.w3.clearkey"
            or playing["scheme"] != "cenc" or playing["keyStatus"] != "usable"
            or playing["sessionType"] != "temporary" or playing["visible"] is not True
            or playing["playing"] is not True or frames["count"] < 24
            or last["time"] - first["time"] < 1 or last["presented"] <= first["presented"]
            or any(frame["dimensions"] != [WIDTH, HEIGHT] for frame in (first, last))
            or quality["time"] < 1 or quality["total"] - quality["dropped"] < 24):
        raise SmokeFailure(f"The licensed video did not present the expected advancing frames: {playing!r}")


def run(args, result):
    if any(os.environ.get(name) for name in ("WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER")):
        raise SmokeFailure("A WebView2 environment override is active. Use the installed runtime and disposable profile.")
    verify_profile_policy(Browser("Astra", args.exe, result["exe_sha256"]))
    with disposable_workspace() as workspace:
        kid, key = secrets.token_bytes(16), secrets.token_bytes(16)
        config, media, evidence = generate(workspace, args.ffmpeg, args.packager, kid, key)
        result["fixture"] = evidence
        with fixture(config, media, key, args.timeout) as server:
            result["events"] = server.events
            browser = MediaBrowser(args.exe, workspace / "data", args.out, server.server_port, args.timeout)
            try:
                browser.click_task(browser.dialog("Astra setup"), START_FRESH)
                frame = browser.wait("the Astra frame with an address field", lambda: next(
                    (window for window in browser.frames() if browser.address(window)), None,
                ))
                url = f"{server.origin}/"
                browser.navigate(frame, url)
                browser.wait("the Clear Key fixture in Astra", lambda: browser.state(frame) == (f"{TITLE} — Astra", url))
                waiting = wait_event(browser, server, "waiting")
                playing = wait_event(browser, server, "playing")
                verify_playback(waiting, playing, server.licenses_issued)
                stats = result["native_statistics"] = browser.shortcut_statistics(frame)
                verify_playback_state(stats, "Playing")
                counters = re.search(r"\b(\d+)/(\d+) frames dropped\b", stats)
                if (f"{WIDTH}×{HEIGHT}" not in stats or counters is None
                        or int(counters[2]) - int(counters[1]) < 24):
                    raise SmokeFailure(f"Astra did not report the licensed video's dimensions and frame counters: {stats!r}")
                server.finish.set()
                wait_event(browser, server, "closed")
            finally:
                result["licenses_issued"] = server.licenses_issued
                server.finish.set()
                browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--ffmpeg", type=Path, default=ffmpeg_path())
    parser.add_argument("--packager", type=Path, default=os.environ.get("ASTRA_TEST_SHAKA_PACKAGER"))
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Provide a Windows Astra executable and a finite positive timeout")
    if not os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP"):
        parser.error("Run eme_playback_live through tests/isolated_checks.py")
    check_desktop()
    if args.packager is None or not args.packager.is_absolute() or not args.packager.is_file():
        parser.error("Set ASTRA_TEST_SHAKA_PACKAGER to the absolute path of the Shaka Packager executable")
    if args.ffmpeg is None or not args.ffmpeg.is_file():
        parser.error("FFmpeg with libx264 is required")
    args.exe, args.out, args.ffmpeg = args.exe.resolve(), args.out.resolve(), args.ffmpeg.resolve()
    args.out.mkdir(parents=True, exist_ok=False)
    with args.exe.open("rb") as executable, args.packager.open("rb") as packaging_tool:
        result = {"exe_sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
                  "packager_sha256": hashlib.file_digest(packaging_tool, "sha256").hexdigest()}
    try:
        run(args, result)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError, ElementTree.ParseError) as error:
        result.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    else:
        result["status"] = "passed"
        print("PASS  WebView2 waited for its Clear Key license, then presented CENC video in Astra", flush=True)
    (args.out / "results.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return int(result["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
