"""Check automatic floating video and its background guard with a local muted stream."""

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


CASES = {"on": True, "off": False, "opt-out": True}
AUTOMATIC_CLASS = "AstraAutomaticVideoWindow"
GW_OWNER = 4
GWL_EXSTYLE = -20
GWL_STYLE = -16
WS_EX_TOPMOST = 0x00000008
WS_EX_NOACTIVATE = 0x08000000
WS_THICKFRAME = 0x00040000
WM_MOUSEACTIVATE = 0x0021
WM_NCLBUTTONDOWN = 0x00A1
HTCAPTION = 2
MA_NOACTIVATE = 3
SWP_NOMOVE = 0x0002
SWP_NOZORDER = 0x0004
SWP_NOACTIVATE = 0x0010
SWP_ASYNCWINDOWPOS = 0x4000
VIDEO = b"""<!doctype html><title>Floating video</title>
<style>body { margin:0; background:#15203a } video { width:100vw; height:100vh }</style>
<video autoplay muted playsinline></video>
<script>
const video = document.querySelector("video");
fetch(`pip-opt-out/${video.disablePictureInPicture === true}`);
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
if (location.pathname.startsWith('/on/')) {
    const timer = setInterval(async () => {
        if ((await fetch('advance')).status !== 204) return;
        clearInterval(timer);
        location.assign('navigated');
    }, 250);
}
</script>"""


class Fixture(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        parts = self.path.strip("/").split("/")
        if len(parts) < 2 or parts[0] not in CASES:
            return self.send_error(404)
        case, page, *data = parts
        if page == "video":
            body = VIDEO
            if case == "opt-out":
                body = body.replace(
                    b"<video autoplay", b"<video disablepictureinpicture autoplay"
                )
        elif page == "prepare":
            body = b"<!doctype html><title>Setup</title>"
        elif page == "other":
            body = b"<!doctype html><title>Destination</title><h1>Second tab</h1>"
        elif page == "alternate":
            body = b"<!doctype html><title>Alternate destination</title><h1>Alternate tab</h1>"
        elif page == "navigated":
            body = b"<!doctype html><title>Navigated video tab</title>"
        elif page == "advance" and case == "on":
            if not self.server.advance.is_set():
                self.send_response(202)
                self.end_headers()
                return
            body = b""
        elif page == "frame" and len(data) == 4 and all(n.isdigit() for n in data[1:]):
            body = b""
        elif page == "pip-opt-out" and data in (["true"], ["false"]):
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
        if body:
            self.wfile.write(body)

    def log_message(self, *args):
        pass


class ForegroundUnavailable(smoke.SmokeFailure):
    pass


class AutoFloat(smoke.Smoke):
    def __init__(self, args, profile, server, isolated):
        super().__init__(args, profile, server)
        self.isolated = isolated
        if isolated:
            self.native = isolated.native()
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.get_foreground = smoke.bind(user, "GetForegroundWindow", wintypes.HWND)
        self.activate = smoke.bind(
            user, "SetForegroundWindow", wintypes.BOOL, wintypes.HWND
        )
        self.get_style = smoke.bind(
            user, "GetWindowLongW", wintypes.LONG, wintypes.HWND, ctypes.c_int
        )

    def launch(self):
        self.start(restore=False)
        (self.main,) = self.wait("one Astra frame", lambda: self.window_count(1))
        if self.isolated:
            self.isolated.window_thread(self.browser, self.main)
        self.blank_tab(self.main)

    def close(self):
        # Astra checks documents asynchronously. Finish each window close
        # before sending the next request.
        for hwnd in self.windows():
            if hwnd != self.main:
                self.browser.post(hwnd, smoke.WM_CLOSE)
                self.wait("floating window close", lambda: not self.browser.owns(hwnd))
        self.browser.post(self.main, smoke.WM_CLOSE)
        require(
            self.browser.process.wait(timeout=5) == 0, "Astra failed to close cleanly"
        )

    def windows(self):
        return self.browser.frames(extra_classes=(AUTOMATIC_CLASS,))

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

    def style(self, hwnd, index):
        self.browser.require_owned(hwnd)
        ctypes.set_last_error(0)
        flags = self.get_style(hwnd, index)
        if not flags and ctypes.get_last_error():
            raise smoke.win_error("GetWindowLongW")
        return flags

    def topmost(self, hwnd):
        return bool(self.style(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST)

    def companion_mouse_activation(self, hwnd):
        # Query the native activation policy without sending a mouse click.
        self.browser.require_owned(hwnd)
        result = ctypes.c_size_t()
        flags = smoke.SMTO_BLOCK | smoke.SMTO_ABORTIFHUNG | smoke.SMTO_ERRORONEXIT
        ctypes.set_last_error(0)
        if not self.browser.native.send_timeout(
            hwnd,
            WM_MOUSEACTIVATE,
            hwnd,
            HTCAPTION | (WM_NCLBUTTONDOWN << 16),
            flags,
            750,
            ctypes.byref(result),
        ):
            raise smoke.win_error("SendMessageTimeoutW")
        require(result.value == MA_NOACTIVATE, "Companion accepts mouse activation")
        return result.value

    def resize_companion(self, hwnd):
        user = ctypes.WinDLL("user32", use_last_error=True)
        get_window = smoke.bind(user, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        self.browser.require_owned(hwnd)
        require(get_window(hwnd, GW_OWNER) == self.main, "Companion has the wrong owner")
        require(self.style(hwnd, GWL_EXSTYLE) & WS_EX_NOACTIVATE, "Companion can activate")
        require(self.style(hwnd, GWL_STYLE) & WS_THICKFRAME, "Companion is not resizable")

        def bounds():
            self.browser.require_owned(hwnd)
            rect = wintypes.RECT()
            if not self.browser.native.window_rect(hwnd, ctypes.byref(rect)):
                raise smoke.win_error("GetWindowRect")
            return rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top

        before = bounds()
        left, top, width, height = before
        after = left, top, width * 7 // 8, height * 7 // 8
        set_window_pos = smoke.bind(
            user, "SetWindowPos", wintypes.BOOL, wintypes.HWND, wintypes.HWND,
            ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.UINT,
        )
        flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS
        self.browser.require_owned(hwnd)
        if not set_window_pos(hwnd, None, 0, 0, *after[2:], flags):
            raise smoke.win_error("SetWindowPos")
        self.wait("the video companion to resize", lambda: bounds() == after)
        return {"before": before, "after": after}

    def foreground(self, phase):
        self.browser.require_owned(self.main)
        if self.get_foreground() == self.main:
            return
        self.activate(self.main)
        if self.get_foreground() == self.main:
            return
        print(
            f"Select the disposable Astra window within 15 seconds ({phase}).",
            flush=True,
        )
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            self.browser.require_owned(self.main)
            if self.get_foreground() == self.main:
                return
            time.sleep(0.1)
        raise ForegroundUnavailable(f"Astra did not become foreground {phase}")

    def require_background(self):
        self.browser.require_owned(self.main)
        self.isolated.window_thread(self.browser, self.main)
        require(self.get_foreground() != self.main, "The isolated Astra frame became foreground")

    def exercise(self, case, result):
        enabled = CASES[case]
        opted_out = case == "opt-out"
        self.configure(enabled)
        self.launch()
        browser, main = self.browser, self.main
        base = f"http://127.0.0.1:{self.server.server_port}/{case}/"
        destination = ("Destination \u2014 Astra", base + "other")
        alternate = ("Alternate destination \u2014 Astra", base + "alternate")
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

        def video_policy():
            with self.server.lock:
                return self.server.ready[f"/{case}/pip-opt-out/{str(opted_out).lower()}"]

        # Prepare both destination tabs before starting playback.
        browser.navigate(main, base + "prepare")
        self.wait(
            "first tab",
            lambda: browser.state(main) == ("Setup \u2014 Astra", base + "prepare"),
        )
        browser.key(main, ord("T"), smoke.VK_CONTROL)
        self.blank_tab(main)
        browser.navigate(main, destination[1])
        self.wait("destination", lambda: browser.state(main) == destination)
        browser.key(main, ord("T"), smoke.VK_CONTROL)
        self.blank_tab(main)
        browser.navigate(main, alternate[1])
        self.wait("alternate destination", lambda: browser.state(main) == alternate)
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
            "muted playback with the expected PiP policy",
            lambda: browser.state(main) == playing
            and video_policy()
            and latest() >= 3
            and result["ready_state"] >= 2
            and result["quality_total_frames"] >= 3,
        )
        result["page_opted_out"] = opted_out
        require(
            self.windows() == [main] and not self.topmost(main),
            "Unexpected initial window",
        )
        if self.isolated:
            self.require_background()
        else:
            self.foreground("before switching away from the playing tab")
        result["frame_before_switch"] = latest()
        browser.key(main, 9, smoke.VK_CONTROL)  # Ctrl+Tab
        self.wait("Ctrl+Tab destination", lambda: browser.state(main) == destination)
        expect_float = enabled and not opted_out and self.isolated is None
        floating = None
        if expect_float:
            def companion():
                handles = self.windows()
                if len(handles) != 2 or main not in handles or browser.frames() != [main]:
                    return None
                return next(
                    (hwnd for hwnd in handles if hwnd != main and self.topmost(hwnd)), None
                )

            floating = self.wait("topmost video companion", companion)
            baseline = latest()
            decoded = result["quality_total_frames"]
            self.wait(
                "continued visible playback",
                lambda: latest() >= baseline + 3
                and result["quality_total_frames"] >= decoded + 3,
            )
            result["frame_after_float"] = latest()

            browser.key(main, ord("3"), smoke.VK_CONTROL)
            self.wait("the alternate tab to be selected", lambda: browser.state(main) == alternate)
            baseline = latest()
            decoded = result["quality_total_frames"]
            self.wait(
                "continued playback in the same companion with another source tab selected",
                lambda: set(self.windows()) == {main, floating}
                and self.topmost(floating)
                and latest() >= baseline + 3
                and result["quality_total_frames"] >= decoded + 3,
            )
            result["frame_after_additional_switch"] = latest()
            browser.key(main, ord("2"), smoke.VK_CONTROL)
            self.wait("the second tab to be selected", lambda: browser.state(main) == destination)

            result["mouse_activation_result"] = self.companion_mouse_activation(floating)
            result["resize_window_pixels"] = self.resize_companion(floating)
            baseline = latest()
            decoded = result["quality_total_frames"]
            self.wait(
                "continued visible playback after resizing",
                lambda: latest() >= baseline + 3
                and result["quality_total_frames"] >= decoded + 3,
            )
            result["frame_after_resize"] = latest()
            result["floating_topmost"] = self.topmost(floating)
            require(result["floating_topmost"], "Floating window lost topmost style")
            result["source_kept_focus"] = self.get_foreground() == main
            require(result["source_kept_focus"], "Automatic float changed foreground focus")
            browser.capture(floating, smoke.PW_RENDERFULLCONTENT).save(
                self.args.out / "floating.png"
            )
        else:
            reason = "the disabled setting"
            if opted_out:
                reason = "the page's PiP opt-out"
            elif self.isolated:
                reason = "the background guard"
            until = time.monotonic() + 2.05
            while time.monotonic() < until:
                require(
                    self.windows() == [main] and not self.topmost(main),
                    f"Astra floated the video despite {reason}",
                )
                time.sleep(0.05)
        require(
            browser.state(main) == destination and not self.topmost(main),
            "Destination window changed",
        )
        result["windows"] = len(self.windows())
        require(
            result["windows"] == (2 if expect_float else 1), "Unexpected window count after switch"
        )
        if self.isolated:
            self.require_background()
        else:
            require(self.get_foreground() == main, "The source window lost foreground focus")
        baseline = latest()
        decoded = result["quality_total_frames"]
        browser.key(main, ord("1"), smoke.VK_CONTROL)
        self.wait(
            "the original video document to resume rendering in the source window",
            lambda: browser.state(main) == playing
            and self.windows() == [main]
            and latest() >= baseline + 3
            and result["quality_total_frames"] >= decoded + 3,
        )
        result["frame_after_return"] = latest()
        if expect_float:
            require(not browser.owns(floating), "Selecting the original tab did not close PiP")
            require(self.get_foreground() == main, "Returning to the original tab changed foreground focus")
            browser.key(main, 9, smoke.VK_CONTROL)
            floating = self.wait("companion after switching away again", companion)
            browser.post(floating, smoke.WM_CLOSE)
            self.wait(
                "companion dismissal",
                lambda: self.windows() == [main] and not browser.owns(floating),
            )
            result["destination_preserved_after_dismissal"] = browser.state(main) == destination
            require(result["destination_preserved_after_dismissal"], "Dismissing PiP changed the selected tab")
            require(self.get_foreground() == main, "Dismissing PiP changed foreground focus")
            baseline = latest()
            decoded = result["quality_total_frames"]
            browser.key(main, ord("1"), smoke.VK_CONTROL)
            self.wait(
                "the dismissed companion's document to render in its original tab",
                lambda: browser.state(main) == playing
                and self.windows() == [main]
                and latest() >= baseline + 3
                and result["quality_total_frames"] >= decoded + 3,
            )
            result["frame_after_dismissal_return"] = latest()
            browser.key(main, 9, smoke.VK_CONTROL)
            self.wait("companion before its page navigates", companion)
            self.server.advance.set()
            self.wait("navigation retires the companion", lambda: self.windows() == [main])
            require(browser.state(main) == destination, "Video navigation changed the source selection")
            require(self.get_foreground() == main, "Video navigation changed foreground focus")
            browser.key(main, ord("1"), smoke.VK_CONTROL)
            self.wait(
                "navigated document remains on the original tab",
                lambda: browser.state(main) == ("Navigated video tab \u2014 Astra", base + "navigated"),
            )
            result["navigation_returned_to_original_tab"] = True
        if self.isolated:
            self.require_background()
        with self.server.lock:
            result["video_requests"] = self.server.ready[f"/{case}/video"]
        require(result["video_requests"] == 1, "Video page was requested again")
        self.close()
        description = (
            "background guard and resumed playback" if self.isolated else "foreground auto-float"
        )
        self.passed(
            f"{description}, case={case}, {result['windows']} window(s) after switch, one video request"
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
            server.advance = threading.Event()
            worker = threading.Thread(
                target=server.serve_forever, args=(0.05,), daemon=True
            )
            worker.start()
            test = AutoFloat(args, Path(temp) / "profile", server, isolated)
            try:
                test.launch()
                test.close()
                for case in ("on", "off") if isolated else CASES:
                    test.exercise(case, report.setdefault(case, {}))
                report["status"] = "passed"
            finally:
                if test.browser:
                    test.browser.cleanup()
                server.shutdown()
                worker.join()
    except ForegroundUnavailable as error:
        report.update(status="inconclusive", error=str(error))
        raise SystemExit(str(error)) from error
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
