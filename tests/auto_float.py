"""Check automatic video detachment or its background guard with a local muted stream."""

import argparse
from collections import Counter
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import http.server
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import threading
import time

import smoke
from isolated_checks import check_desktop
from lifecycle import require
from wheel_live import IsolatedWheel


VIDEO = b"""<!doctype html><title>Floating video</title>
<style>body { margin:0; background:#15203a } video { width:100vw; height:100vh }</style>
<video autoplay muted playsinline></video>
<script>
const video = document.querySelector("video");
const canvas = document.createElement("canvas");
canvas.width = 640;
canvas.height = 360;
const ctx = canvas.getContext("2d");
let x = 0;
function draw() {
    ctx.fillStyle = "#284e8f";
    ctx.fillRect(0,0,640,360);
    ctx.fillStyle = "#72edcf";
    ctx.fillRect(x,70,100,220);
    x = (x + 15) % 640;
}
draw();
video.srcObject = canvas.captureStream(12);
video.muted = true;
video.play();
setInterval(draw, 80);
const documentId = crypto.randomUUID();
let previous = -1;
function frame(now, metadata) {
    if (!document.hidden && video.muted && !video.paused && video.videoWidth > 0 &&
        metadata.mediaTime > previous) {
        previous = metadata.mediaTime;
        fetch(["frame", documentId, metadata.presentedFrames, video.readyState,
               video.getVideoPlaybackQuality().totalVideoFrames].join("/"));
    }
    video.requestVideoFrameCallback(frame);
}
video.requestVideoFrameCallback(frame);
</script>"""


class Fixture(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        parts = self.path.strip("/").split("/")
        if len(parts) < 2 or parts[0] not in ("on", "off"):
            return self.send_error(404)
        case, page, *data = parts
        if page == "video":
            body = VIDEO
        elif page == "prepare":
            body = b"<!doctype html><title>Setup</title>"
        elif page == "other":
            body = b"<!doctype html><title>Destination</title><h1>Second tab</h1>"
        elif page == "frame" and len(data) == 4 and all(n.isdigit() for n in data[1:]):
            body = b""
        else:
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[self.path] += 1
        self.send_response(200 if body else 204)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class AutoFloat(smoke.Smoke):
    def __init__(self, args, profile, server, isolated):
        super().__init__(args, profile, server)
        self.isolated = isolated
        if isolated:
            self.native = isolated.native()

    def launch(self):
        self.start(restore=False)
        (self.main,) = self.wait("one Astra frame", lambda: self.window_count(1))
        if self.isolated:
            self.isolated.window_thread(self.browser, self.main)
        self.blank_tab(self.main)

    def close(self):
        # Astra checks documents asynchronously. Finish each window close
        # before sending the next request.
        for hwnd in self.browser.frames():
            if hwnd != self.main:
                self.browser.post(hwnd, smoke.WM_CLOSE)
                self.wait("floating window close", lambda: not self.browser.owns(hwnd))
        self.browser.post(self.main, smoke.WM_CLOSE)
        require(
            self.browser.process.wait(timeout=3) == 0, "Astra failed to close cleanly"
        )

    def configure(self, enabled):
        require(self.browser.process.poll() == 0, "Profile is still in use")
        (database,) = self.profile.rglob("session.sqlite3")
        with closing(sqlite3.connect(database)) as db, db:
            where = " WHERE kind=0 AND owner=0 AND position=0"
            settings = json.loads(
                db.execute("SELECT payload FROM session_rows" + where).fetchone()[0]
            )
            require(
                "auto_float_video" in settings,
                "Build lacks the auto_float_video setting",
            )
            settings["auto_float_video"] = enabled
            db.execute(
                "UPDATE session_rows SET payload=?" + where, (json.dumps(settings),)
            )

    def topmost(self, hwnd):
        self.browser.require_owned(hwnd)
        style = smoke.bind(
            ctypes.WinDLL("user32", use_last_error=True),
            "GetWindowLongW",
            wintypes.LONG,
            wintypes.HWND,
            ctypes.c_int,
        )
        ctypes.set_last_error(0)
        flags = style(hwnd, -20)  # GWL_EXSTYLE
        if not flags and ctypes.get_last_error():
            raise smoke.win_error("GetWindowLongW")
        return bool(flags & 8)  # WS_EX_TOPMOST

    def foreground(self, phase):
        self.browser.require_owned(self.main)
        user = ctypes.WinDLL("user32", use_last_error=True)
        get = smoke.bind(user, "GetForegroundWindow", wintypes.HWND)
        if get() == self.main:
            return
        activate = smoke.bind(
            user, "SetForegroundWindow", wintypes.BOOL, wintypes.HWND
        )
        detail = ""
        if not activate(self.main):
            detail = " after Windows declined SetForegroundWindow"
            print(
                "Select the disposable Astra window to continue the auto-float check.",
                flush=True,
            )
        self.wait(
            f"Astra to be foreground {phase}{detail}", lambda: get() == self.main
        )

    def require_background(self):
        self.browser.require_owned(self.main)
        self.isolated.window_thread(self.browser, self.main)
        get = smoke.bind(self.isolated.user, "GetForegroundWindow", wintypes.HWND)
        require(get() != self.main, "The isolated Astra frame became foreground")

    def exercise(self, enabled, result):
        self.configure(enabled)
        self.launch()
        browser, main = self.browser, self.main
        case = "on" if enabled else "off"
        base = f"http://127.0.0.1:{self.server.server_port}/{case}/"
        destination = ("Destination \u2014 Astra", base + "other")
        playing = ("Floating video \u2014 Astra", base + "video")

        def latest():
            with self.server.lock:
                samples = [
                    k.split("/")
                    for k in self.server.ready
                    if k.startswith(f"/{case}/frame/")
                ]
            if not samples:
                return 0
            require(len({s[-4] for s in samples}) == 1, "Video document changed")
            newest = max(samples, key=lambda s: int(s[-3]))
            result["video_document"] = newest[-4]
            result["ready_state"] = int(newest[-2])
            result["quality_total_frames"] = int(newest[-1])
            return int(newest[-3])

        # Prepare tab two before playback, so Ctrl+Tab is the only possible
        # transition away from the playing document.
        browser.navigate(main, base + "prepare")
        self.wait(
            "first tab",
            lambda: browser.state(main) == ("Setup \u2014 Astra", base + "prepare"),
        )
        browser.key(main, ord("T"), smoke.VK_CONTROL)
        self.blank_tab(main)
        browser.navigate(main, destination[1])
        self.wait("destination", lambda: browser.state(main) == destination)
        browser.key(main, ord("1"), smoke.VK_CONTROL)
        self.wait(
            "return to first tab",
            lambda: browser.state(main) == ("Setup \u2014 Astra", base + "prepare"),
        )
        if self.isolated:
            self.require_background()
        else:
            self.foreground("before starting video playback")
        browser.navigate(main, playing[1])
        self.wait(
            "muted playback", lambda: browser.state(main) == playing and latest() >= 3
        )
        require(
            browser.frames() == [main] and not self.topmost(main),
            "Unexpected initial window",
        )
        if self.isolated:
            self.require_background()
        else:
            self.foreground("before switching away from the playing tab")
        result["frame_before_switch"] = latest()
        browser.key(main, 9, smoke.VK_CONTROL)  # Ctrl+Tab
        self.wait("Ctrl+Tab destination", lambda: browser.state(main) == destination)
        expect_float = enabled and not self.isolated
        if expect_float:
            frames = self.wait("two Astra frames", lambda: self.window_count(2))
            (floating,) = (f for f in frames if f != main)
            self.wait(
                "topmost video",
                lambda: self.topmost(floating) and browser.state(floating) == playing,
            )
            baseline = latest()
            self.wait("continued visible playback", lambda: latest() >= baseline + 3)
            result["frame_after_float"] = latest()
            result["floating_topmost"] = self.topmost(floating)
            require(result["floating_topmost"], "Floating window lost topmost style")
            browser.capture(floating, smoke.PW_RENDERFULLCONTENT).save(
                self.args.out / "floating.png"
            )
        else:
            reason = "the background guard" if self.isolated else "the disabled setting"
            until = time.monotonic() + 2.05
            while time.monotonic() < until:
                require(
                    browser.frames() == [main] and not self.topmost(main),
                    f"Astra floated the video despite {reason}",
                )
                time.sleep(0.05)
        require(
            browser.state(main) == destination and not self.topmost(main),
            "Destination window changed",
        )
        if self.isolated:
            self.require_background()
            baseline = latest()
            decoded = result["quality_total_frames"]
            browser.key(main, ord("1"), smoke.VK_CONTROL)
            self.wait(
                "the original video document to resume rendering",
                lambda: browser.state(main) == playing
                and latest() >= baseline + 3
                and result["quality_total_frames"] >= decoded + 3,
            )
            result["frame_after_return"] = latest()
            self.require_background()
        result["windows"] = len(browser.frames())
        require(
            result["windows"] == (2 if expect_float else 1), "Unexpected final window count"
        )
        with self.server.lock:
            result["video_requests"] = self.server.ready[f"/{case}/video"]
        require(result["video_requests"] == 1, "Video page was requested again")
        self.close()
        description = (
            "background guard and resumed playback" if self.isolated else "foreground auto-float"
        )
        self.passed(
            f"{description}, auto_float_video={enabled}, {result['windows']} window(s), one video request"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/auto-float"))
    args = parser.parse_args()
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 4
    start = time.monotonic()
    report = {
        "exe": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed",
    }
    try:
        isolated = None
        if "ASTRA_DIAGNOSTIC_DESKTOP" in os.environ:
            check_desktop()
            isolated = IsolatedWheel()
        report["evidence_scope"] = "background_guard" if isolated else "foreground_auto_float"
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-float-", ignore_cleanup_errors=True
            ) as temp,
            http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server,
        ):
            server.ready = Counter()
            server.lock = threading.Lock()
            worker = threading.Thread(
                target=server.serve_forever, args=(0.05,), daemon=True
            )
            worker.start()
            test = AutoFloat(args, Path(temp) / "profile", server, isolated)
            try:
                test.launch()
                test.close()
                for enabled in (True, False):
                    test.exercise(
                        enabled, report.setdefault("on" if enabled else "off", {})
                    )
                report["status"] = "passed"
            finally:
                if test.browser:
                    test.browser.cleanup()
                server.shutdown()
                worker.join()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - start, 2)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2), encoding="utf-8"
        )


if __name__ == "__main__":
    main()
