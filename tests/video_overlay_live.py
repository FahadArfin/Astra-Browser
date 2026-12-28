"""Check DXGI presentation mode for a single synthetic video in Astra WebView2."""

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

import playback
from compositing_live import browser_endpoint, owned_gpu_and_renderers, session
from decoder import DiagnosticError, require_owned, target, update_player
from isolated_desktop import run_on_desktop
import runner


CATEGORY = "disabled-by-default-gpu.service"
SWAP_CHAIN_FORMATS = ("BGRA", "NV12", "P010", "RGB10A2", "YUY2")
DXGI_MODES = {-1: "query_failed", 0: "composed", 1: "overlay", 2: "none", 3: "composition_failure"}
DECODER = {"kVideoDecoderName": "D3D11VideoDecoder", "kIsPlatformVideoDecoder": True}
PLAYBACK_SECONDS = 3.0
FULLSCREEN_LAYOUTS = {"native_fullscreen", "html5_fullscreen"}

PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra video overlay fixture</title>
<link rel="icon" href="data:,">
<style>body {margin:0;background:#000} video {display:block;width:100vw;height:100vh}</style>
<video muted playsinline preload="none"></video>
<script>
const video = document.querySelector('video');
let frames = 0;
const fullscreenEntry = {state: 'waiting', trusted: false, activated: false};
video.requestVideoFrameCallback(function presented() {
    ++frames;
    video.requestVideoFrameCallback(presented);
});
async function playFixture() {
    video.src = 'clip.mp4';
    await video.play();
    return !video.paused;
}
function fullscreenClickPoint() {
    const rect = video.getBoundingClientRect();
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    return document.elementFromPoint(x, y) === video ? [x, y] : null;
}
video.addEventListener('click', async event => {
    if (fullscreenEntry.state !== 'waiting') return;
    fullscreenEntry.trusted = event.isTrusted;
    fullscreenEntry.activated = navigator.userActivation.isActive;
    if (!fullscreenEntry.trusted || !fullscreenEntry.activated) {
        fullscreenEntry.state = 'missing_activation';
        return;
    }
    fullscreenEntry.state = 'requested';
    try {
        await video.requestFullscreen();
        fullscreenEntry.state = document.fullscreenElement === video ? 'entered' : 'wrong_element';
    } catch (error) {
        fullscreenEntry.state = 'rejected';
        fullscreenEntry.error = ['TypeError', 'NotAllowedError', 'SecurityError'].includes(error.name)
            ? error.name : 'other';
        const reason = String(error.message).toLowerCase();
        fullscreenEntry.reason = [
            ['not granted', 'browser_denied'], ['permissions check failed', 'activation_permission'],
            ['user gesture', 'activation_permission'], ['permissions policy', 'permissions_policy'],
            ['not supported', 'unsupported'], ['not connected', 'disconnected'],
            ['incorrect document', 'document_changed'], ['not active', 'inactive_document'],
        ].find(([text]) => reason.includes(text))?.[1] ?? 'other';
    }
});
function fullscreenEntryState() {
    return {...fullscreenEntry, focused: document.hasFocus(), enabled: document.fullscreenEnabled};
}
async function exitVideoFullscreen() {
    await document.exitFullscreen();
    return document.fullscreenElement === null;
}
function sampleFixture() {
    const rect = video.getBoundingClientRect();
    return {
        visible: !document.hidden,
        playing: !video.paused && !video.ended && !video.error && video.readyState >= 2,
        size: [video.videoWidth, video.videoHeight],
        videoPixels: [rect.width * devicePixelRatio, rect.height * devicePixelRatio],
        videoFullscreen: document.fullscreenElement === video,
        frames,
        seconds: video.currentTime,
        dropped: video.getVideoPlaybackQuality().droppedVideoFrames,
    };
}
</script>"""


class PresentationTrace:
    """Pair allowlisted events emitted together by Chromium's SwapChainPresenter."""

    def __init__(self, gpu_pid):
        self.gpu_pid = gpu_pid
        self.pending = {}
        self.present_calls = 0
        self.unpaired_statistics = 0
        self.modes_by_format = defaultdict(Counter)
        self.data_loss = None

    def observe(self, message):
        if message.get("method") == "Tracing.tracingComplete":
            self.data_loss = message.get("params", {}).get("dataLossOccurred") is not False
        elif message.get("method") == "Tracing.dataCollected":
            for event in message["params"]["value"]:
                self.record(event)

    def record(self, event):
        if (event.get("pid") != self.gpu_pid or event.get("cat") != CATEGORY
                or event.get("ph") not in ("I", "i")):
            return
        name = event.get("name")
        thread, timestamp = event.get("tid"), event.get("ts")
        if type(thread) is not int or type(timestamp) not in (int, float):
            return
        fields = event.get("args", {})
        if name == "SwapChain::Present":
            self.present_calls += 1
            self.pending.pop(thread, None)
            pixel_format = fields.get("PixelFormat")
            if pixel_format in SWAP_CHAIN_FORMATS:
                self.pending[thread] = (timestamp, pixel_format)
        elif name == "GetFrameStatisticsMedia":
            present = self.pending.pop(thread, None)
            mode = fields.get("CompositionMode")
            if (present is None or not 0 <= timestamp - present[0] <= 100_000
                    or type(mode) is not int or mode not in DXGI_MODES):
                self.unpaired_statistics += 1
            else:
                self.modes_by_format[present[1]][DXGI_MODES[mode]] += 1

    def summary(self):
        return {
            "trace_data_loss": self.data_loss,
            "swap_chain_present_events": self.present_calls,
            "unpaired_statistics": self.unpaired_statistics,
            "statistics_by_swap_chain_format": dict(self.modes_by_format),
        }


def trace_interval(browser, pid, sample_interval):
    trace = PresentationTrace(pid)
    browser.call("Tracing.start", {
        "categories": f"-*,{CATEGORY}", "tracingBackend": "chrome", "transferMode": "ReportEvents",
    })
    try:
        sample = sample_interval()
    finally:
        browser.call("Tracing.end", observe=trace.observe)
        deadline = time.monotonic() + 7
        while trace.data_loss is None:
            trace.observe(browser.receive(deadline))
    return trace.summary(), sample


def observe_playback(job, hwnd, page, report, observe_media, fills_monitor):
    def snapshot():
        result = page.call("Runtime.evaluate", {
            "expression": "sampleFixture()", "returnByValue": True,
        }, observe=observe_media)
        return result["result"]["value"]

    visible_display = report["desktop"] == "visible_display"
    size = report["fixture_size_px"]

    foreground = not visible_display or job.api.foreground() == hwnd
    monitor_covered = fills_monitor() if fills_monitor is not None else None
    start = snapshot()
    deadline = time.monotonic() + PLAYBACK_SECONDS
    while (remaining := deadline - time.monotonic()) > 0:
        if visible_display and job.api.foreground() != hwnd:
            foreground = False
        if monitor_covered and not fills_monitor():
            monitor_covered = False
        time.sleep(min(0.1, remaining))
    end = snapshot()
    return {
        "visible_playing_fixture": all(s["visible"] and s["playing"] and s["size"] == size
                                       for s in (start, end)),
        "native_window_fills_monitor": monitor_covered and fills_monitor(),
        "video_surface_px": [start["videoPixels"], end["videoPixels"]],
        "html5_video_fullscreen": [start["videoFullscreen"], end["videoFullscreen"]],
        "native_window_in_foreground": foreground and job.api.foreground() == hwnd if visible_display else None,
        "frames_advanced": end["frames"] - start["frames"],
        "media_seconds_advanced": end["seconds"] - start["seconds"],
        "dropped_frames": end["dropped"] - start["dropped"],
    }


def request_video_fullscreen(page, report, observe):
    result = page.call("Runtime.evaluate", {
        "expression": "fullscreenClickPoint()", "returnByValue": True,
    }, observe=observe)
    point = result.get("result", {}).get("value")
    if not isinstance(point, list) or len(point) != 2:
        raise DiagnosticError("The fixture video did not expose a pointer activation target")
    # Address the owned page directly. This generates a trusted renderer click
    # without moving the system pointer or switching the active desktop.
    for kind, buttons in (("mousePressed", 1), ("mouseReleased", 0)):
        page.call("Input.dispatchMouseEvent", {
            "type": kind, "x": point[0], "y": point[1], "button": "left", "buttons": buttons, "clickCount": 1,
        }, observe=observe)

    def completed():
        result = page.call("Runtime.evaluate", {
            "expression": "fullscreenEntryState()", "returnByValue": True,
        }, observe=observe)
        state = result["result"]["value"]
        report["html5_entry"] = state
        return state if state["state"] not in ("waiting", "requested") else None

    state = runner.wait_for(completed, 4)
    if state and state.get("reason") == "browser_denied":
        raise DiagnosticError("WebView2 denied HTML5 fullscreen after trusted renderer input")
    if not state or state["state"] != "entered" or not (state["trusted"] and state["activated"]):
        raise DiagnosticError("The synthetic video did not enter HTML5 fullscreen after renderer input")


def exercise(job, port, url, report, *, trace_startup):
    if not runner.wait_for(lambda: job.api.loopback_listener_owned(port, job.pids()), 10):
        raise DiagnosticError("No job-owned IPv4 loopback debugging listener appeared")
    endpoint = runner.wait_for(lambda: target(job, port, url), 5)
    hwnd = job.main_window("Astra")
    if not endpoint or not hwnd:
        raise DiagnosticError("The disposable fixture page or its Astra window was unavailable")
    visible_display = report["desktop"] == "visible_display"
    if visible_display and not runner.wait_for(lambda: job.api.foreground() == hwnd, 5):
        raise DiagnosticError("The disposable Astra fixture did not reach the foreground")

    with session(job, port, browser_endpoint(job, port)) as browser, session(job, port, endpoint) as page:
        version = browser.call("Browser.getVersion").get("product", "")
        report["browser_product"] = version if re.fullmatch(r"[a-zA-Z0-9 /._-]{1,80}", version) else None
        gpu_pid, _ = owned_gpu_and_renderers(browser, job)
        if not runner.wait_for(lambda: page.evaluate("typeof playFixture === 'function'"), 3):
            raise DiagnosticError("The local single-video fixture did not initialize")

        html5_fullscreen = report["layout"] == "html5_fullscreen"

        def switch_fullscreen(enter, *, observe=None):
            if html5_fullscreen:
                if enter:
                    request_video_fullscreen(page, report, observe)
                else:
                    result = page.call("Runtime.evaluate", {
                        "expression": "exitVideoFullscreen()", "awaitPromise": True, "returnByValue": True,
                    }, observe=observe)
                    if result.get("result", {}).get("value") is not True:
                        raise DiagnosticError("The synthetic video did not exit HTML5 fullscreen")
            else:
                job.key(hwnd, 0x7A)  # F11, posted only to the job-owned Astra frame.

        def fills_original_monitor():
            return (job.api.monitor_from_window(hwnd, 0) == monitor
                    and job.api.bounds(hwnd) == monitor_bounds
                    and job.api.monitor_bounds(hwnd) == monitor_bounds)

        def enter_fullscreen(*, observe=None):
            switch_fullscreen(True, observe=observe)
            if not runner.wait_for(fills_original_monitor, 4):
                raise DiagnosticError("The disposable Astra frame did not fill its monitor")
            # The fullscreen origin notice is visible for four seconds. Wait
            # before sampling the video with no host notification covering it.
            time.sleep(4.5)

        windowed_bounds = None
        if report["layout"] in FULLSCREEN_LAYOUTS:
            windowed_bounds = job.api.bounds(hwnd)
            monitor = job.api.monitor_from_window(hwnd, 0)  # MONITOR_DEFAULTTONULL
            monitor_bounds = job.api.monitor_bounds(hwnd)
            if not windowed_bounds or not monitor or not monitor_bounds or windowed_bounds == monitor_bounds:
                raise DiagnosticError("The disposable fixture must start in a window smaller than its monitor")
            if list(monitor_bounds[2:]) != report["fixture_size_px"]:
                raise DiagnosticError("The fixture size does not match its monitor")
            if not html5_fullscreen:
                enter_fullscreen()

        # HTML5 fullscreen is requested on the playing video after the blank control.
        report["blank_layout"] = "windowed" if html5_fullscreen else report["layout"]
        report["blank"], _ = trace_interval(browser, gpu_pid, lambda: time.sleep(0.5))
        players = {}

        def observe_media(message):
            update_player(players, message)

        page.call("Media.enable", observe=observe_media)

        def start_playback():
            started = page.call("Runtime.evaluate", {
                "expression": "playFixture()", "awaitPromise": True, "returnByValue": True,
            }, observe=observe_media)
            if started.get("result", {}).get("value") is not True:
                raise DiagnosticError("The synthetic video did not start")
            if html5_fullscreen:
                def video_has_frame():
                    result = page.call("Runtime.evaluate", {
                        "expression": "frames > 0 && sampleFixture().playing",
                        "returnByValue": True,
                    }, observe=observe_media)
                    return result.get("result", {}).get("value") is True

                if not runner.wait_for(video_has_frame, 3):
                    raise DiagnosticError("The synthetic video did not present a frame before fullscreen")
                enter_fullscreen(observe=observe_media)
            time.sleep(0.6)

        # Keep initial format changes and the HTML5 transition in the optional
        # startup trace, separate from the steady playback measurement.
        if trace_startup:
            report["video_startup"], _ = trace_interval(browser, gpu_pid, start_playback)
        else:
            start_playback()
        report["video"], report["playback"] = trace_interval(
            browser, gpu_pid,
            lambda: observe_playback(
                job, hwnd, page, report, observe_media,
                fills_original_monitor if windowed_bounds is not None else None,
            ),
        )
        if windowed_bounds is not None:
            switch_fullscreen(False, observe=observe_media)
            if not runner.wait_for(lambda: job.api.bounds(hwnd) == windowed_bounds, 4):
                raise DiagnosticError("The disposable Astra frame did not return to its original bounds")
            report["fullscreen_exit_restored"] = True
        page.call("Media.disable", observe=observe_media)
        report["stable_d3d11_platform_decoder"] = list(players.values()) == [DECODER]
        require_owned(job, port)
        if owned_gpu_and_renderers(browser, job)[0] != gpu_pid:
            raise DiagnosticError("The WebView2 GPU process changed during the trace")


def run(exe, clip, desktop, report, *, trace_startup):
    browser = runner.Browser("Astra", exe, report["exe_sha256"])
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with playback.fixture(clip, "autoplay", document=PAGE) as (url, _):
            port = runner.debug_port()
            command, env = runner.browser_command(browser, profile, [url], "fresh", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            if playback.digest(exe) != browser.version:
                raise DiagnosticError("The Astra executable changed before launch")
            with runner.Job(runner.Windows(), command, env, desktop=desktop) as job:
                try:
                    exercise(job, port, url, report, trace_startup=trace_startup)
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra")
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=3)


def assess(report):
    blank, video, playback = (report[key] for key in ("blank", "video", "playback"))
    if not (report["graceful_exit"] and report["profile_removed"]):
        return "incomplete"
    if (blank["trace_data_loss"] or video["trace_data_loss"] or blank["swap_chain_present_events"]
            or blank["unpaired_statistics"] or not report["stable_d3d11_platform_decoder"]
            or not playback["visible_playing_fixture"] or playback["frames_advanced"] < 2
            or playback["media_seconds_advanced"] < 2.5):
        return "inconclusive"
    if report["desktop"] != "visible_display" or playback["native_window_in_foreground"] is not True:
        return "inconclusive"
    if report["layout"] in FULLSCREEN_LAYOUTS:
        if report.get("fullscreen_exit_restored") is not True:
            return "incomplete"
        html5 = report["layout"] == "html5_fullscreen"
        if html5:
            entry = report.get("html5_entry", {})
            if (entry.get("state") != "entered" or entry.get("trusted") is not True
                    or entry.get("activated") is not True):
                return "inconclusive"
        if playback["html5_video_fullscreen"] != [html5, html5]:
            return "inconclusive"
        if not playback["native_window_fills_monitor"] or not all(
            all(abs(pixel - target) < 1 for pixel, target in zip(size, report["fixture_size_px"]))
            for size in playback["video_surface_px"]
        ):
            return "inconclusive"
    modes = Counter()
    for counts in video["statistics_by_swap_chain_format"].values():
        modes.update(counts)
    # A recognized mode can only account for a present if the trace paired
    # its statistics with that event. Preserve failed queries in the counts.
    if video["unpaired_statistics"] or sum(modes.values()) != video["swap_chain_present_events"]:
        return "inconclusive"
    if modes["overlay"] >= 2:
        return "overlay_observed"
    if modes["composed"] >= 2 and not modes["overlay"]:
        return "composed_samples_observed"
    return "inconclusive"


def verify_bt709_limited(ffprobe, clip, width, height):
    expected = {
        "codec_name": "h264", "width": width, "height": height, "pix_fmt": "yuv420p",
        "color_primaries": "bt709", "color_transfer": "bt709", "color_space": "bt709",
        "color_range": "tv", "chroma_location": "left",
    }
    reply = subprocess.run(
        [ffprobe, "-v", "error", "-select_streams", "v",
         "-show_entries", f"stream={','.join(expected)}", "-of", "json", clip],
        capture_output=True, check=True, timeout=10,
    )
    streams = json.loads(reply.stdout).get("streams")
    if streams != [expected]:
        raise DiagnosticError("The clip did not match its H.264 BT.709 limited-range fixture settings")
    return streams[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--ffmpeg", default=playback.ffmpeg_path(), type=Path)
    parser.add_argument("--bt709-limited", action="store_true",
                        help="Use a verified H.264 BT.709 limited-range fixture")
    parser.add_argument("--ffprobe", type=Path, help="Verify --bt709-limited clip metadata")
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--visible-display", action="store_true",
                        help="Run the fixture in the foreground on a dedicated test display/session")
    fullscreen = parser.add_mutually_exclusive_group()
    fullscreen.add_argument("--native-fullscreen", dest="layout", action="store_const",
                            const="native_fullscreen",
                            help="Use Astra's native F11 fullscreen with a display-sized clip")
    fullscreen.add_argument("--html5-fullscreen", dest="layout", action="store_const",
                            const="html5_fullscreen",
                            help="Put the video element in HTML5 fullscreen with a display-sized clip")
    parser.set_defaults(layout="windowed")
    parser.add_argument("--trace-startup", action="store_true",
                        help="Capture a separate trace from before playback through its initial warmup")
    parser.add_argument("--size", nargs=2, type=int, metavar=("WIDTH", "HEIGHT"),
                        help="Override the fullscreen clip's physical size")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.casefold() != "astra.exe":
        parser.error("Use an existing Windows Astra.exe")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Supply --ffmpeg pointing to FFmpeg with libx264")
    if args.bt709_limited:
        if args.ffprobe is None:
            sibling = args.ffmpeg.with_name("ffprobe.exe")
            args.ffprobe = sibling if sibling.is_file() else shutil.which("ffprobe")
        if not args.ffprobe or not Path(args.ffprobe).is_file():
            parser.error("Supply --ffprobe for the BT.709 limited-range fixture")
    elif args.ffprobe:
        parser.error("--ffprobe requires --bt709-limited")
    if args.size and args.layout not in FULLSCREEN_LAYOUTS:
        parser.error("--size requires --native-fullscreen or --html5-fullscreen")
    size = [1920, 1080]
    if args.layout in FULLSCREEN_LAYOUTS:
        api = runner.Windows()
        size = args.size or [api.screen_metric(0), api.screen_metric(1)]
        if any(value < 2 or value % 2 for value in size):
            parser.error("The H.264 fixture requires positive even dimensions")
    args.out.mkdir(parents=True, exist_ok=True)
    exe = args.exe.resolve()
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": playback.digest(exe),
              "desktop": "visible_display" if args.visible_display else "private_desktop",
              "layout": args.layout,
              "fixture_size_px": size, "status": "incomplete"}
    try:
        with tempfile.TemporaryDirectory(prefix="astra-overlay-media-") as folder:
            width, height = size
            clip, report["fixture"] = playback.generate(
                args.ffmpeg, height, Path(folder), "autoplay", width=width, bt709_limited=args.bt709_limited,
            )
            if args.bt709_limited:
                report["fixture"]["stream"] = verify_bt709_limited(args.ffprobe, clip, width, height)
            if args.visible_display:
                run(exe, clip, None, report, trace_startup=args.trace_startup)
            else:
                run_on_desktop(lambda desktop: run(
                    exe, clip, desktop, report, trace_startup=args.trace_startup,
                ))
        report["status"] = assess(report)
    except DiagnosticError as error:
        report["error"] = str(error)
    except Exception as error:
        # Protocol and transport errors can include private endpoints.
        report["error"] = type(error).__name__
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return {"overlay_observed": 0, "incomplete": 1}.get(report["status"], 2)


if __name__ == "__main__":
    sys.exit(main())
