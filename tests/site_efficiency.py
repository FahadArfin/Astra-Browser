"""Measure one public YouTube or Twitch page in a disposable Astra job.

Run once per executable with the same --url and a new --out directory.
Only native playback and GPU dialogs are photographed. --play requests
playback after confirming the tab is muted. Site prompts are untouched.
An inconclusive result still includes the costs of the page that opened.
--webrust2-player measures the WebRust2 media dispatch and reports the
observed WebView2 process inventory and stream decoder separately.
For a public YouTube video, --expect-60fps 1920x1080 requires a native
observation at that size with near-60 non-dropped frames per second.
"""

import argparse
from contextlib import nullcontext
import json
import os
from pathlib import Path
import re
import secrets
from statistics import median
import subprocess
import sys
import time
from urllib.parse import parse_qs, urlsplit

import smoke
import websites

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import runner  # noqa: E402
from counters import WindowsMetrics  # noqa: E402


CTRL_SHIFT = (smoke.VK_CONTROL, smoke.VK_SHIFT)
NEW_TAB = "New tab — Astra"
SETTLE = 6
MIN_QUALITY_SECONDS = 5
NEAR_60_FPS = (55, 65)
EXPERIMENTS = {
    "default": "",
    "vulkan": "--use-angle=vulkan",
    "compact-js": "--js-flags=--optimize-for-size",
    "small-buffer": "--mse-video-buffer-size-limit-mb=24",
}
COMPANION_PAGE = b"""<!doctype html><meta charset="utf-8"><title>Split companion</title>
<h1>Split companion</h1><script>
function reportViewport() {
    navigator.sendBeacon(location.pathname + '/event', JSON.stringify({
        type: 'frame', visible: !document.hidden, width: innerWidth,
        height: innerHeight, scale: devicePixelRatio,
    }));
}
addEventListener('load', reportViewport);
addEventListener('resize', reportViewport);
document.addEventListener('visibilitychange', reportViewport);
</script>"""
SCROLL_COMPANION = b"""<style>article{padding:32px;border-bottom:1px solid #ddd;
font:18px system-ui}article:nth-child(odd){background:#eef2f6}</style>
<script>
for(let i=1; i<=500; i++){
    const item = document.createElement("article");
    item.textContent = "Reading alongside video. Article " + i;
    document.body.append(item);
}
let last = 0, sample = 0, frames = 0;
function move(now) {
    if (!document.hidden) {
        if (last) scrollBy(0, Math.max(1, Math.round(Math.min(100, now - last) * .36)));
        frames++;
        if (now - sample >= 250) {
            sample = now;
            navigator.sendBeacon(location.pathname + "/event", JSON.stringify({
                type:"scroll", y:scrollY, frames, visible:true
            }));
        }
    }
    last = now;
    requestAnimationFrame(move);
}
requestAnimationFrame(move);
</script>"""
METRICS = (
    "private_ws_bytes",
    "private_commit_bytes",
    "process_count",
    "cpu_percent",
    "dedicated_vram_bytes",
    "dedicated_vram_lower_bound_bytes",
    "shared_gpu_memory_bytes",
    "shared_gpu_memory_lower_bound_bytes",
    "gpu_percent",
    "video_decode_percent",
    "video_codec_percent",
)


def public_url(value):
    # Keep authorization, tracking and share tokens out of reports and command lines.
    if not re.fullmatch(
        r"https://(?:(?:(?:www|m)\.)?youtube\.com/(?:watch\?v=[\w-]{11}"
        r"|(?:shorts|live|embed)/[\w-]{11}|@[\w.-]+(?:/live)?|results\?search_query=[\w+-]+|)"
        r"|youtu\.be/[\w-]{11}|(?:www\.)?twitch\.tv/(?:[\w-]+(?:/clip/[\w-]+)?"
        r"|videos/\d+|directory/category/[\w-]+|)/?)",
        value,
        re.ASCII,
    ):
        raise argparse.ArgumentTypeError(
            "use a direct public YouTube or Twitch HTTPS link without extra parameters"
        )
    return value


def page_id(address):
    """Match the public destination without saving a redirected URL."""
    try:
        parts = urlsplit(address)
        host = (parts.hostname or "").removeprefix("www.").removeprefix("m.")
        path = parts.path.rstrip("/")
        if parts.scheme != "https":
            return None
        if host == "io.github.fahadarfin.astrabrowser" and not parts.query:
            kind, _, value = path[1:].partition("/")
            if kind == "youtube":
                return "video", value
            if kind in ("twitch", "vod"):
                return "twitch.tv", ("/videos/" if kind == "vod" else "/") + value.lower()
        if host == "twitch.tv":
            return host, path.lower()
        if host == "youtu.be":
            return "video", path[1:]
        if host == "youtube.com":
            query = parse_qs(parts.query)
            if path == "/watch":
                return "video", query.get("v", [None])[0]
            if path.startswith(("/embed/", "/shorts/", "/live/")):
                return "video", path.split("/")[-1]
            return host, path, query.get("search_query")
    except ValueError:
        pass
    return None


def parse_statistics(text):
    # canPlayType lists capabilities, never the current stream's codec.
    summary, *details = text.splitlines()
    fields = summary.split(" · ")
    data = {"state": fields[0], "stream": "Stream" in fields}
    for item in fields[1:]:
        if match := re.fullmatch(r"(\d+)[×x](\d+)", item):
            data["width"], data["height"] = map(int, match.groups())
        elif match := re.fullmatch(r"(\d+)/(\d+) frames dropped", item):
            data["dropped"], data["total"] = map(int, match.groups())
        elif match := re.fullmatch(r"(\d+) s buffered ahead", item):
            data["buffered_ahead_seconds"] = int(match[1])
        elif item.startswith("Keep playing in this tab and reopen statistics within 2 minutes"):
            data["observation_started"] = True
        elif match := re.fullmatch(r"(\d+\.\d) s observed", item):
            data["observation_seconds"] = float(match[1])
        elif match := re.fullmatch(r"Resolution changes (\d+)(?: \(.*\))?", item):
            data["resolution_changes"] = int(match[1])
        elif match := re.fullmatch(r"Rebuffers (\d+) \((\d+) ms total, (\d+) ms longest\)", item):
            data["rebuffering"] = [int(value) for value in match.groups()]
        elif match := re.fullmatch(r"Dropped (\d+)/(\d+) frames during observation", item):
            data["observation_frame_counts"] = [int(value) for value in match.groups()]
        elif item in ("Live", "Live edge"):
            data["live_marker"] = item
        elif match := re.fullmatch(
            r"(\d+(?::\d\d){1,2})( behind live edge| / .+)?", item
        ):
            seconds = 0
            for part in match[1].split(":"):
                seconds = seconds * 60 + int(part)
            key = (
                "behind_live_seconds"
                if match[2] == " behind live edge"
                else "position_seconds"
            )
            data[key] = seconds
    group = None
    for line in details:
        label, _, value = line.partition("    ")
        if match := re.fullmatch(r"(Play reported|Playback state unknown) \((\d+)\)", label):
            group = {"group": match[1], "players": int(match[2]), "decoders": value}
            data.setdefault("page_totals", []).append(group)
        elif label == "D3D texture reports" and group is not None:
            group["textures"] = value
        if (
            label
            in {
                "Decode path",
                "Video decoder",
                "Platform decoder",
                "Video track codecs",
                "Decoder texture path",
                "Decoder output",
            }
            and value
        ):
            data[label.lower().replace(" ", "_")] = value
    return data


def progress(first, last):
    result = {"status": "inconclusive"}
    for item in (first, last):
        if not item["requested_page"]:
            return {**result, "reason": "requested page unconfirmed"}
        if item.get("state") != "Playing":
            return {**result, "reason": item.get("state", "diagnostics unavailable")}
        if (
            not item.get("width")
            or not item.get("height")
            or "total" not in item
            or "position_seconds" not in item
        ):
            return {**result, "reason": "incomplete video counters"}
    frames = last["total"] - first["total"]
    dropped = last["dropped"] - first["dropped"]
    elapsed = last["position_seconds"] - first["position_seconds"]
    if elapsed <= 0 or not 0 <= dropped < frames:
        return {**result, "reason": "no confirmed advance or counters reset"}
    interval = last["at_seconds"] - first["at_seconds"]
    if interval <= 0:
        return {**result, "reason": "invalid observation interval"}
    return {
        "status": "video_progress_observed",
        "interval_seconds": round(interval, 3),
        "position_delta_seconds": elapsed,
        "total_delta": frames,
        "dropped_delta": dropped,
        "approx_presented_fps": round((frames - dropped) / interval, 2),
        "same_dimensions_at_endpoints": (first["width"], first["height"])
        == (last["width"], last["height"]),
    }


def quality_window(first, last, playback, expected_size):
    """Check bounded renderer observations for a YouTube video quality target."""
    sizes = [(point.get("width"), point.get("height")) for point in (first, last)]
    result = {
        "status": "unconfirmed",
        "expected_size": expected_size,
        "endpoint_sizes": sizes,
        "expected_non_dropped_fps_range": NEAR_60_FPS,
        "observation_seconds": last.get("observation_seconds"),
        "frame_counts": last.get("observation_frame_counts"),
        "resolution_changes": last.get("resolution_changes"),
        "rebuffering": last.get("rebuffering"),
        "scope": (
            "Intrinsic dimensions and non-dropped frame counters. Source content, nominal "
            "source fps, playback rate and physical display cadence are unverified."
        ),
    }
    if playback["status"] != "video_progress_observed":
        return {**result, "reason": "playback progression unconfirmed"}
    if any(size != expected_size for size in sizes):
        return {**result, "reason": "intrinsic endpoint dimensions differ from the target"}
    if not first.get("observation_started") or not result["observation_seconds"]:
        return {**result, "reason": "matching renderer observation unavailable"}
    seconds = result["observation_seconds"]
    # The native dialog rounds renderer wall time to tenths and media time to seconds.
    if seconds < MIN_QUALITY_SECONDS or abs(seconds - playback["interval_seconds"]) > 1:
        return {**result, "reason": "renderer observation does not cover the sample interval"}
    if abs(seconds - playback["position_delta_seconds"]) > 1.1:
        return {**result, "reason": "media time did not advance near wall-clock time"}
    if result["resolution_changes"] != 0 or result["rebuffering"] != [0, 0, 0]:
        return {**result, "reason": "resolution changed, playback rebuffered or event coverage is missing"}
    dropped, total = playback["dropped_delta"], playback["total_delta"]
    if result["frame_counts"] != [dropped, total]:
        return {**result, "reason": "renderer frame counters missing or inconsistent with the endpoints"}
    rate = (total - dropped) / seconds
    result["non_dropped_fps"] = round(rate, 2)
    if not NEAR_60_FPS[0] <= rate <= NEAR_60_FPS[1]:
        return {**result, "reason": "non-dropped frame rate outside the target range"}
    return {**result, "status": "target_observed"}


class OwnedBrowser(smoke.Browser):
    """Reuse the bounded PrintWindow helper on an already launched job."""

    def __init__(self, job, frame):
        self.job, self.frame = job, frame
        self.native = smoke.Native()
        self.ui = websites.WindowAPI()

    def owns(self, hwnd):
        return (
            self.native.pid(hwnd) == self.job.process.pid
            and self.job.process.pid in self.job.pids()
        )

    def diagnostics(self, args, name, gpu=False):
        self.require_owned(self.frame)
        title, address = self.state(self.frame)
        item = {
            "title": title,
            "requested_page": address == args.url if args.url.startswith("http://127.0.0.1:") else (
                page_id(args.url) is not None and page_id(address) == page_id(args.url)
                and address.startswith("https://io.github.fahadarfin.astrabrowser/") == args.player
            ),
            "at_seconds": round(time.perf_counter() - self.job.started, 4),
        }
        self.job.key(self.frame, ord("G" if gpu else "U"), CTRL_SHIFT)
        pid = self.job.process.pid

        def find_dialog():
            return next(
                (
                    hwnd
                    for hwnd in self.ui.windows(pid, websites.DIALOG_CLASS)
                    if self.ui.get_window(hwnd, websites.GW_OWNER) == self.frame
                    and self.job.owned_title(hwnd)
                    == ("GPU and memory" if gpu else "Playback statistics")
                ),
                None,
            )

        dialog = runner.wait_for(find_dialog, 5)
        if not dialog:
            return {**item, "error": "dialog timeout"}
        try:
            edit = self.ui.get_dialog_item(dialog, 100)
            if (
                not self.ui.owned(edit, pid, "Edit")
                or self.ui.get_parent(edit) != dialog
            ):
                raise RuntimeError("Playback statistics control unavailable")
            text = self.ui.control_text(edit).replace("\r\n", "\n")
            if not text:
                raise RuntimeError("Empty playback statistics")
            image = self.capture(dialog, smoke.PW_RENDERFULLCONTENT)
            image.save(args.out / f"{name}.png")
            return {
                **item,
                "dialog": text,
                "screenshot": f"{name}.png",
                **({} if gpu else parse_statistics(text)),
            }
        finally:
            if not self.job.post_owned(dialog, smoke.WM_CLOSE) or not runner.wait_for(
                lambda: not find_dialog(), 3
            ):
                raise RuntimeError("Playback statistics did not close")


def player_runtime(images, process_count, host):
    """Identify the one Astra host and its WebView2 runtime by image name."""
    return (
        host != "msedgewebview2.exe"
        and set(images) == {host, "msedgewebview2.exe"}
        and images[host] == 1
        and sum(images.values()) == process_count
    )


def measure(job, frame, seconds, check_split=None, *, player_host=None):
    rows = []
    cpus = os.cpu_count() or 1
    with WindowsMetrics() as counters:
        counters.sample(
            job.pids()
        )  # Establish a fresh GPU rate baseline for each interval.
        initial = previous_cpu = job.cpu_seconds()
        start = previous = time.perf_counter()
        for _ in range(seconds):
            time.sleep(max(0, previous + 1 - time.perf_counter()))
            pids = job.pids()
            if job.process.pid not in pids or job.api.pid(frame) != job.process.pid:
                raise RuntimeError("Owned Astra window exited during sampling")
            if check_split is not None:
                check_split()
            now = time.perf_counter()
            cpu = job.cpu_seconds()
            values = counters.sample(pids)
            images = job.api.image_names(pids)
            stable = (
                pids == job.pids()
                and sum(images.values()) == len(pids)
                and "msedgewebview2.exe" in images
                and (player_host is None or player_runtime(images, len(pids), player_host))
            )
            rows.append(
                {
                    "elapsed_seconds": round(now - start, 4),
                    "pids": pids,
                    "images": images,
                    "tree_verified": stable,
                    "window_focused": job.api.foreground() == frame,
                    "cpu_percent": 100 * (cpu - previous_cpu) / (now - previous) / cpus,
                    **values,
                }
            )
            previous, previous_cpu = now, cpu

    # Exclude partial, changing trees from process-based totals. Job CPU includes exited children.
    readings = {
        key: [
            r[key]
            for r in rows
            if r[key] is not None and (r["tree_verified"] or key == "cpu_percent")
        ]
        for key in METRICS
    }
    return {
        "samples": rows,
        "elapsed_seconds": round(now - start, 4),
        "cpu_time_seconds": cpu - initial,
        "mean_cpu_percent": 100 * (cpu - initial) / (now - start) / cpus,
        "valid_samples": {key: len(values) for key, values in readings.items()},
        "median": {
            key: median(values) if values else None for key, values in readings.items()
        },
        "sampled_peak": {
            key: max(values) if values else None for key, values in readings.items()
        },
    }


def webrust2_video_path(report):
    """Require native stream diagnostics at both playback endpoints."""
    keys = (
        "decode_path", "video_decoder", "platform_decoder", "video_track_codecs",
        "decoder_texture_path", "decoder_output",
    )
    endpoints = {
        phase: {key: report[phase][key] for key in keys if key in report[phase]}
        for phase in ("before", "after")
    }
    result = {"status": "inconclusive", "endpoints": endpoints}
    if not report["runtime"]["verified"]:
        return {**result, "reason": "WebView2 process inventory unconfirmed"}
    if report["playback"]["status"] != "video_progress_observed":
        return {**result, "reason": "Video progress unconfirmed"}
    d3d11 = all(
        sample.get("decode_path") == "D3D11 hardware decoding"
        and sample.get("video_decoder") == "D3D11VideoDecoder"
        and sample.get("platform_decoder") == "Yes"
        for sample in endpoints.values()
    )
    return {
        **result,
        "status": "d3d11_observed_at_both_endpoints" if d3d11 else "d3d11_unconfirmed",
    }


def observe_split(job, browser, args, report, fixtures, companion_url):
    from multitask import open_split, split_bounds

    frame = browser.frame
    if not report["after"]["requested_page"]:
        raise RuntimeError("Requested video page unconfirmed before opening split view")
    opened_at = time.perf_counter()
    open_split(job, frame)

    def layout():
        panes = split_bounds(job, frame)
        events = fixtures.matching([companion_url], opened_at, event="frame")
        if not panes or not events:
            return None
        _, page = next(iter(events.values()))
        width, height, scale = page.get("width"), page.get("height"), page.get("scale")
        if (
            page.get("visible") is True
            and type(width) is int
            and type(height) is int
            and type(scale) in (int, float)
            and 0.25 <= scale <= 8
            and width > 100
            and height > 100
            and abs(width * scale - panes[1][2]) <= 4
            and abs(height * scale - panes[1][3]) <= 4
        ):
            return {"native_panes": panes, "companion_viewport": page}
        return None

    split = runner.wait_for(layout, 5)
    if not split:
        raise RuntimeError(
            "Two visible panes and the companion viewport were unconfirmed"
        )
    report["split_layout"] = split

    def check_split():
        if layout() != split:
            raise RuntimeError("Visible split view changed during sampling")

    report["split_before"] = browser.diagnostics(args, "split-before")
    if not report["split_before"]["requested_page"]:
        raise RuntimeError("Requested video page unconfirmed in split view")
    scroll_start = time.perf_counter()
    report["split_active"] = measure(job, frame, args.seconds, check_split)
    check_split()
    if args.scroll_split:
        with fixtures.lock:
            samples = [
                {**data, "at_seconds": round(at - scroll_start, 3)}
                for at, path, data in fixtures.events
                if at >= scroll_start
                and path == urlsplit(companion_url).path
                and data["type"] == "scroll"
            ]
        report["split_scroll"] = samples
        if (
            len(samples) < 2
            or not all(
                b["y"] > a["y"] and b["frames"] > a["frames"]
                for a, b in zip(samples, samples[1:])
            )
            or samples[-1]["at_seconds"] - samples[0]["at_seconds"] < args.seconds - 0.8
        ):
            raise RuntimeError("Continuous companion page scroll not confirmed")
    report["split_after"] = browser.diagnostics(args, "split-after")
    report["split_playback"] = progress(report["split_before"], report["split_after"])
    if args.inspect_gpu:
        report["split_gpu"] = browser.diagnostics(args, "split-gpu", gpu=True)
    if args.background:
        open_split(job, frame)
        if not runner.wait_for(lambda: split_bounds(job, frame) is None, 3):
            raise RuntimeError("Split view did not close before background measurement")


def start_test_talk(job, frame, initial):
    """Activate only the center of the known paused JSConf test embed."""
    if (not initial["requested_page"] or initial.get("state") != "Paused or ended"
            or "Tab muted" not in initial["dialog"].split(" · ")
            or "Philip Roberts" not in initial["dialog"]
            or not initial.get("width") or initial.get("position_seconds") != 0):
        raise RuntimeError("Expected muted test talk at the first frame")
    click_owned_video(job, frame)


def click_owned_video(job, frame):
    """Post a center click to the one render widget within the owned window."""
    import ctypes
    from ctypes import wintypes

    if job.api.pid(frame) != job.process.pid:
        raise RuntimeError("Player window owner changed")
    enum = runner.define(ctypes.WinDLL("user32"), "EnumChildWindows",
                         [wintypes.HWND, job.api.callback, wintypes.LPARAM])
    widgets = []

    @job.api.callback
    def visit(hwnd, _):
        if (job.api.visible(hwnd) and job.api.class_name(hwnd) == "Chrome_RenderWidgetHostHWND"
                and job.api.pid(hwnd) in job.pids()):
            widgets.append(hwnd)
        return True

    enum(frame, visit, 0)
    if len(widgets) != 1:
        raise RuntimeError("No unique owned video surface")
    target = widgets[0]
    _, _, width, height = job.api.bounds(target)
    if not (900 <= width <= 1440 and 500 <= height <= 900):
        raise RuntimeError("Unexpected video surface bounds")
    point = ((height // 2) << 16) | (width // 2)
    for msg in (0x200, 0x201, 0x202):
        if not job.post_owned(target, msg, int(msg == 0x201), point):
            raise RuntimeError("Video surface closed")


def youtube_play_button(job, frame, args, port):
    """Click Play only for the requested paused video inside our isolated job."""
    from playwright.sync_api import sync_playwright

    if not port or job.api.pid(frame) != job.process.pid:
        raise RuntimeError("Missing owned video frame")
    with sync_playwright() as pw:
        browser = pw.chromium.connect_over_cdp(f"http://127.0.0.1:{port}", timeout=3000)
        pages = [p for c in browser.contexts for p in c.pages if page_id(p.url) == page_id(args.url)]
        if len(pages) != 1:
            raise RuntimeError("Expected one requested player document")
        page = pages[0]
        root = page.frame_locator('iframe[name="astra-player"]') if args.player else page
        video = root.locator("video.html5-main-video:visible").first
        video.wait_for(state="visible", timeout=2500)
        if video.evaluate("v => v.paused"):
            video.press("k", timeout=2000)
            page.wait_for_timeout(450)
            if video.evaluate("v => v.paused"):
                player = root.locator("#movie_player").first
                point = player.evaluate("""el => {
                    const r = el.getBoundingClientRect();
                    const x = r.x + r.width / 2, y = r.y + r.height / 2;
                    return el.contains(document.elementFromPoint(x,y)) ? [x,y] : null;
                }""")
                if not point:
                    raise RuntimeError("YouTube player is not visible")
                page.mouse.click(*point)


def inspect_decoder(args):
    """Inspect only the selected iframe after sampling. Never save raw media events."""
    from playwright.sync_api import sync_playwright

    with sync_playwright() as pw:
        browser = pw.chromium.connect_over_cdp(f"http://127.0.0.1:{args.player_port}", timeout=3000)
        pages = [p for c in browser.contexts for p in c.pages
                 if p.url.startswith("https://io.github.fahadarfin.astrabrowser/")
                 and page_id(p.url) == page_id(args.url)]
        if len(pages) != 1:
            raise RuntimeError("Expected one local player")
        page = pages[0]
        # Out-of-process targets attach asynchronously on a fresh connection.
        element = page.wait_for_selector('iframe[name="astra-player"]', timeout=2500)
        frame = element.content_frame() if element else None
        for _ in range(15):
            if frame is not None and frame.name == "astra-player" and frame.url:
                break
            page.wait_for_timeout(100)
            frame = element.content_frame() if element else None
        if frame is None or frame.parent_frame != page.main_frame or frame.name != "astra-player":
            raise RuntimeError("No direct player frame")
        session = page.context.new_cdp_session(frame)
        players = {}

        def properties(event):
            data = players.setdefault(event["playerId"], {})
            for item in event.get("properties", []):
                if item["name"] == "kVideoDecoderName" and re.fullmatch(r"[A-Za-z0-9_]+", item["value"]):
                    data["decoder"] = item["value"]
                if item["name"] == "kVideoTracks":
                    for codec in ("av1", "h264", "vp9", "hevc"):
                        if codec in item["value"].lower():
                            data["codec"] = codec

        def messages(event):
            data = players.setdefault(event["playerId"], {})
            for item in event.get("messages", []):
                text = item.get("message", "")
                if "D3DVideoDecoder is binding textures" in text:
                    data["direct_binding"] = True
                if "D3DVideoDecoder is copying textures" in text:
                    data["texture_copy"] = True
                if "D3DVideoDecoder: Selected NV12" in text:
                    data["nv12"] = True

        try:
            session.on("Media.playerPropertiesChanged", properties)
            session.on("Media.playerMessagesLogged", messages)
            session.send("Media.enable")
            page.wait_for_timeout(600)
            return [data for data in players.values() if data]
        finally:
            session.detach()


def toggle_player(browser, url, lightweight):
    """Accept only the owned Astra mode-switch confirmation."""
    frame, job = browser.frame, browser.job
    job.key(frame, ord("K"), CTRL_SHIFT)
    pid = job.process.pid

    def confirmation():
        return next((hwnd for hwnd in browser.ui.windows(pid, websites.DIALOG_CLASS)
                     if browser.ui.get_window(hwnd, websites.GW_OWNER) == frame
                     and job.owned_title(hwnd) == "Lightweight player"), None)

    dlg = runner.wait_for(confirmation, 3)
    if not dlg:
        raise RuntimeError("Player switch confirmation missing")
    edit = browser.ui.get_dialog_item(dlg, 100)
    button = browser.ui.get_dialog_item(dlg, 1)
    prefix = "Close the full page" if lightweight else "Close the lightweight player"
    if (not browser.ui.owned(edit, pid, "Edit")
            or not browser.ui.owned(button, pid, "Button")
            or not browser.ui.control_text(edit).startswith(prefix)
            or not job.post_owned(button, 0x00F5)):
        raise RuntimeError("Unexpected player switch dialog")

    def done():
        if confirmation():
            return False
        _, address = browser.state(frame)
        return (page_id(url) == page_id(address) and
                address.startswith("https://io.github.fahadarfin.astrabrowser/") == lightweight)

    if not runner.wait_for(done, 5):
        raise RuntimeError("Player switch did not reach the matching address")


def observe(job, args, report, fixtures, companion_url, *, player_host=None):
    frame, startup, sized = runner.configure_view(job, "Astra", 10)
    browser = OwnedBrowser(job, frame)
    report.update(startup_ms=startup, size_verified=sized, bounds=job.api.bounds(frame))
    time.sleep(report["settle_seconds"])
    if args.switch:
        toggle_player(browser, args.url, True)
        report["entered_player"] = True
        time.sleep(report["settle_seconds"])
    if args.play:
        from mute_actions import MuteRun
        from tabflows import WM_CONTEXTMENU, WM_CHAR
        from types import SimpleNamespace

        point = MuteRun.tab_anchor(SimpleNamespace(browser=browser, frame=frame))
        if not job.post_owned(frame, WM_CONTEXTMENU, frame, point):
            raise RuntimeError("Unable to open the owned tab menu")

        def popup():
            return next(iter(browser.ui.windows(job.process.pid, "#32768")), None)

        menu = runner.wait_for(popup, 2)
        if (
            not menu
            or not job.post_owned(menu, WM_CHAR, ord("m"), 1)
            or not runner.wait_for(lambda: not popup(), 2)
        ):
            raise RuntimeError("Unable to mute the owned page")
        # The popup can disappear before Windows has restored focus to
        # the frame. Avoid losing the first diagnostics shortcut.
        if args.isolated_desktop:
            time.sleep(0.5)
        initial = report["before_play"] = browser.diagnostics(args, "before-play")
        if args.isolated_desktop and initial.get("error") == "dialog timeout":
            report["pre_play_timeout"] = initial
            initial = report["before_play"] = browser.diagnostics(args, "before-play-retry")
        if not initial["requested_page"] or "Tab muted" not in initial.get(
            "dialog", ""
        ).split(" · "):
            raise RuntimeError("Mute and page ownership unconfirmed")
        if initial.get("state") == "Paused or ended":
            if args.test_talk:
                start_test_talk(job, frame, initial)
            elif args.click_play and page_id(args.url)[0] == "video":
                youtube_play_button(job, frame, args, args.player_port)
            else:
                job.key(frame, 0x20, CTRL_SHIFT)
            time.sleep(1)
            report["requested_play"] = True
    report["before"] = browser.diagnostics(args, "before")
    if args.isolated_desktop and report["before"].get("error") == "dialog timeout":
        report["initial_timeout"] = report["before"]
        report["before"] = browser.diagnostics(args, "before-retry")
    if args.expect_60fps and "observation_seconds" in report["before"]:
        # An earlier diagnostics read can have started the one-shot observer.
        # The read that consumed it must be followed by a fresh baseline.
        report["prior_quality_observation"] = report["before"]
        report["before"] = browser.diagnostics(args, "quality-baseline")
    report["active"] = measure(job, frame, args.seconds, player_host=player_host)
    report["after"] = browser.diagnostics(args, "after")
    report["playback"] = progress(report["before"], report["after"])
    if args.expect_60fps:
        report["playback_quality"] = quality_window(
            report["before"], report["after"], report["playback"], args.expect_60fps
        )
    if args.inspect_gpu:
        report["active_gpu"] = browser.diagnostics(args, "gpu", gpu=True)
    if args.frame_decoder:
        report["frame_decoder"] = inspect_decoder(args)
    if player_host is not None:
        pids = job.pids()
        images = job.api.image_names(pids)
        verified = (
            job.process.pid in pids
            and pids == job.pids()
            and player_runtime(images, len(pids), player_host)
            and all(sample["tree_verified"] for sample in report["active"]["samples"])
        )
        report["runtime"] = {"images_after_diagnostics": images, "verified": verified}
        if verified:
            report["runtime"]["engine"] = "WebView2"
        report["video_path"] = webrust2_video_path(report)
        if not verified:
            raise RuntimeError("Expected one Astra host and WebView2 throughout the player measurement")
    if args.switch:
        toggle_player(browser, args.url, False)
        report["returned_to_website"] = True
    if companion_url:
        observe_split(job, browser, args, report, fixtures, companion_url)
    if args.background:
        job.key(frame, ord("T"), (smoke.VK_CONTROL,))
        if not runner.wait_for(lambda: job.owned_title(frame) == NEW_TAB, 4):
            raise RuntimeError("New tab unconfirmed")
        job.key(
            frame, 0x77, CTRL_SHIFT
        )  # Ctrl+Shift+F8, no assumption that the site was unloaded.
        report["background_after_shortcut"] = measure(job, frame, args.seconds)
        if job.owned_title(frame) != NEW_TAB:
            raise RuntimeError("New tab no longer selected")
        if args.inspect_gpu:
            report["hidden_gpu"] = browser.diagnostics(args, "hidden-gpu", gpu=True)
        # Split runs launched with a second tab. Ctrl+1 always returns to the video.
        job.key(frame, ord("1") if companion_url else 0x09, (smoke.VK_CONTROL,))
        if not runner.wait_for(lambda: job.owned_title(frame) not in ("", NEW_TAB), 5):
            raise RuntimeError("Return to first tab unconfirmed")
        time.sleep(1)
        report["returned"] = browser.diagnostics(args, "returned")
        report["across_switch"] = progress(report["after"], report["returned"])


def compact_renderers(job):
    """Count switches in this disposable job only. Never export command lines."""
    pids = set(job.pids())
    predicate = " OR ".join(f"ProcessId={int(pid)}" for pid in pids)
    if not predicate or job.process.pid not in pids:
        return None
    cmd = (
        "$ErrorActionPreference='Stop'; "
        f"$r=@(Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe' AND ({predicate})\" "
        "-Property ProcessId,CommandLine | Where-Object { $_.CommandLine -match '--type=renderer\\b' }); "
        "foreach ($row in $r) { Write-Output ($row.ProcessId.ToString() + ' ' + "
        "[int]$row.CommandLine.Contains('--optimize-for-size') + ' ' + "
        "[int]$row.CommandLine.Contains('--memory-saver-mode')) }"
    )
    try:
        result = subprocess.run(
            [str(Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"),
             "-NoProfile", "-NonInteractive", "-Command", cmd],
            capture_output=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW, check=True,
        )
        # A utility process can exit during the query. Require renderer
        # membership before and after, without relying on unrelated helpers.
        found = {pid: (size, saver) for pid, size, saver in (map(int, row.split()) for row in result.stdout.splitlines())}
        stable = found.keys() & pids.intersection(job.pids())
        if stable:
            return {
                "readable": len(stable),
                "with_size_switch": sum(found[pid][0] for pid in stable),
                "with_saver_switch": sum(found[pid][1] for pid in stable),
            }
    except (OSError, subprocess.SubprocessError, ValueError):
        pass
    return None


def run(args, report, desktop=None):
    webrust2_player = getattr(args, "webrust2_player", False)
    browser = runner.Browser("Astra", args.exe, runner.browser_version(args.exe))
    with args.exe.open("rb") as stream:
        report.update(
            executable=args.exe.name if webrust2_player else str(args.exe),
            version=browser.version,
            sha256=runner.hashlib_file(stream),
        )
    runner.verify_profile_policy(browser)
    api = runner.Windows()
    profile = runner.disposable_profile()
    try:
        with runner.Fixtures() if args.split or args.extra_tabs else nullcontext() as fixtures:
            urls, companion_url = [args.url], None
            if args.extra_tabs:
                key = secrets.token_hex(16)
                urls.extend(fixtures.add(key, i, "feed") for i in range(args.extra_tabs))
                report["extra_startup_tabs"] = args.extra_tabs
            if args.split:
                route = f"/split-{secrets.token_hex(16)}"
                with fixtures.lock:
                    fixtures.routes[route] = COMPANION_PAGE + (
                        SCROLL_COMPANION if args.scroll_split else b""
                    )
                companion_url = f"http://127.0.0.1:{fixtures.http.server_port}{route}"
                urls.append(companion_url)
                report["split_requested"] = True
            args.player_port = runner.debug_port() if args.click_play or args.frame_decoder else None
            command, env = runner.browser_command(
                browser, profile, [] if webrust2_player else urls, "fresh", args.player_port
            )
            report["native_play_button"] = args.click_play
            if webrust2_player:
                command[1:1] = ["--webrust2-player", args.url]
                report["launch_mode"] = "webrust2-player"
                report["memory_saver"] = args.memory_saver
                if args.memory_saver:
                    command.append("--memory-saver")
            elif args.player and not args.switch:
                command.append("--lightweight-player")
            report["lightweight_player"] = args.player
            if args.compact_js:
                command.append("--compact-js")
            report["compact_js"] = args.compact_js
            if args.lean:
                command.append("--lean-streaming")
            report["lean_streaming"] = args.lean
            if args.experiment != "default":
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = EXPERIMENTS[args.experiment]
            with runner.Job(api, command, env, desktop=desktop) as job:
                try:
                    observe(
                        job, args, report, fixtures, companion_url,
                        player_host=args.exe.name.lower() if webrust2_player else None,
                    )
                    if args.inspect_gpu:
                        report["renderer_switches"] = compact_renderers(job)
                    if args.extra_tabs:
                        report["extra_tabs_loaded"] = len(fixtures.matching(urls, job.started))
                finally:
                    # Private WebView2 profiles may release file handles after the
                    # visible window closes. Keep shutdown outside the sample.
                    closing = time.monotonic()
                    report["graceful_exit"] = job.graceful_exit("Astra", 12 if webrust2_player else 4)
                    report["shutdown_seconds"] = round(time.monotonic() - closing, 3)
                    if not report["graceful_exit"] and webrust2_player:
                        pids = job.pids()
                        report["remaining_images"] = job.api.image_names(pids)
                        report["remaining_windows"] = [
                            job.api.class_name(hwnd) for hwnd in job.api.windows(pids)
                        ]
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--url", type=public_url, required=True)
    parser.add_argument(
        "--out", type=Path, required=True, help="new evidence directory"
    )
    parser.add_argument(
        "--seconds", type=int, default=5, help="seconds per sample window (1-60)"
    )
    parser.add_argument(
        "--expect-60fps", metavar="WIDTHxHEIGHT", type=runner.dimensions,
        help="require matching intrinsic dimensions and near-60 fps on a public YouTube video",
    )
    parser.add_argument(
        "--play",
        action="store_true",
        help="mute this tab and request playback via the owned window",
    )
    parser.add_argument(
        "--inspect-gpu",
        action="store_true",
        help="record GPU diagnostics outside each measurement window",
    )
    parser.add_argument(
        "--background",
        action="store_true",
        help="also switch to a new tab, request Free memory now and return",
    )
    parser.add_argument(
        "--split",
        action="store_true",
        help="also sample video and job costs beside a visible loopback page",
    )
    parser.add_argument(
        "--scroll-split",
        action="store_true",
        help="scroll a loopback feed continuously in the visible second pane, implies --split",
    )
    parser.add_argument("--frame-decoder", action="store_true", help="Inspect a disposable embedded player via loopback after the measurement")
    parser.add_argument("--click-play", action="store_true", help="Use the visible YouTube Play button via a disposable loopback inspection session")
    parser.add_argument("--switch", action="store_true", help="Confirm the owned native player switch both ways")
    parser.add_argument("--player", action="store_true", help="Launch the lightweight embedded player")
    parser.add_argument("--webrust2-player", action="store_true",
                        help="Launch the WebView2 media player through WebRust2 on an isolated desktop")
    parser.add_argument("--memory-saver", action="store_true", help="WebRust2 V8 memory saver experiment")
    parser.add_argument("--compact-js", action="store_true", help="Use Astra's built-in V8 memory option")
    parser.add_argument("--lean", action="store_true", help="Enable Astra Lean streaming in this disposable profile")
    parser.add_argument("--settle", default=SETTLE, type=int, help="Initial load time in seconds (1-60)")
    parser.add_argument("--isolated-desktop", action="store_true",
                        help="Run the real native app on a temporary non-input Windows desktop")
    parser.add_argument("--experiment", choices=EXPERIMENTS, default="default",
                        help="Request a test-only runtime setting in the temporary child process")
    parser.add_argument("--test-talk", action="store_true",
                        help="Start the fixed JSConf YouTube player using only the isolated tab's render widget")
    parser.add_argument("--extra-tabs", type=int, default=0, choices=range(0, 16),
                        help="Add loopback feed tabs at startup and count confirmed loads")
    args = parser.parse_args()
    if args.memory_saver:
        if not args.webrust2_player:
            parser.error("--memory-saver requires --webrust2-player")
        args.compact_js = True
    if args.webrust2_player:
        if args.switch or args.extra_tabs:
            parser.error("--webrust2-player measures a single player launched directly")
        args.player = args.isolated_desktop = True
    if args.test_talk:
        if (args.url != "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
                or args.switch or args.extra_tabs or args.click_play or args.frame_decoder):
            parser.error("--test-talk requires the single JSConf fixture URL without debugger options")
        args.isolated_desktop = args.play = args.player = True
    if args.compact_js and args.experiment != "default":
        parser.error("measure built-in compact JavaScript separately from inherited switches")
    if args.experiment != "default" and (args.click_play or args.frame_decoder):
        parser.error("keep browser switch experiments separate from debugger profiles")
    args.play = args.play or args.click_play
    args.player = args.player or args.switch or args.frame_decoder
    args.split = args.split or args.scroll_split
    if args.player and (args.split or args.background):
        parser.error("use the player comparison on a single visible tab")
    if args.split and args.extra_tabs:
        parser.error("--extra-tabs is a separate startup workload from split view")
    args.exe = args.exe.resolve()
    if (
        sys.platform != "win32"
        or not args.exe.is_file()
        or args.exe.suffix.lower() != ".exe"
    ):
        parser.error("use a built Astra executable on Windows")
    if not 1 <= args.settle <= 60:
        parser.error("--settle must be between 1 and 60")
    if not 1 <= args.seconds <= 60:
        parser.error("--seconds must be between 1 and 60")
    if args.expect_60fps and (
        page_id(args.url)[0] != "video" or args.seconds < MIN_QUALITY_SECONDS
    ):
        parser.error(
            f"--expect-60fps requires a YouTube video URL and at least {MIN_QUALITY_SECONDS} sample seconds"
        )
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "started_utc": runner.timestamp(),
        "url": args.url,
        "seconds": args.seconds,
        "settle_seconds": args.settle,
        "isolated_desktop": args.isolated_desktop,
        "requested_experiment": args.experiment,
        "test_talk": args.test_talk,
        "logical_cpus": os.cpu_count(),
        "background": args.background,
        "status": "incomplete",
        "scope": "Whole Astra job. Playback endpoints cannot distinguish ads, previews or uninterrupted playback.",
    }
    try:
        if args.isolated_desktop:
            from isolated_desktop import run_on_desktop
            run_on_desktop(lambda desktop: run(args, report, desktop))
        else:
            run(args, report)
        if report["profile_removed"]:
            report["status"] = "collected"
    except Exception as error:
        report["error"] = str(error)[:500]
    path = args.out / "report.json"
    path.write_text(
        json.dumps(report, indent=2, ensure_ascii=True) + "\n", encoding="utf-8"
    )
    print(
        path, report["status"], report.get("playback", {}).get("status", "inconclusive")
    )
    if args.webrust2_player:
        print("decoder", report.get("video_path", {}).get("status", "inconclusive"))
    if args.split:
        print(
            "split playback",
            report.get("split_playback", {}).get("status", "inconclusive"),
        )
    quality = report.get("playback_quality", {})
    if args.expect_60fps:
        print("playback quality", quality.get("status", "unconfirmed"), quality.get("reason", ""))
    return int(report["status"] != "collected" or (
        args.expect_60fps is not None and quality.get("status") != "target_observed"
    ))


if __name__ == "__main__":
    sys.exit(main())
