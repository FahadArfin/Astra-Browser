"""Measure one public YouTube or Twitch page in a disposable Astra job.

Run once per executable with the same --url and a new --out directory.
Only native playback and GPU dialogs are photographed. --play requests
playback through the native player command in a muted tab. Prompts are untouched.
An inconclusive result still includes the costs of the page that opened.
"""

import argparse
from contextlib import nullcontext
import json
import os
from pathlib import Path
import re
import secrets
from statistics import median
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
            "requested_page": page_id(address) == page_id(args.url),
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


def measure(job, frame, seconds, check_split=None):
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


def observe(job, args, report, fixtures, companion_url):
    frame, startup, sized = runner.configure_view(job, "Astra", 10)
    browser = OwnedBrowser(job, frame)
    report.update(startup_ms=startup, size_verified=sized, bounds=job.api.bounds(frame))
    time.sleep(SETTLE)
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
        initial = report["before_play"] = browser.diagnostics(args, "before-play")
        if not initial["requested_page"] or "Tab muted" not in initial.get(
            "dialog", ""
        ).split(" · "):
            raise RuntimeError("Mute and page ownership unconfirmed")
        if initial.get("state") == "Paused or ended":
            if not job.post_owned(frame, 0x0319, frame, 46 << 16):
                raise RuntimeError("Media Play command was not delivered")
            time.sleep(1)
    report["before"] = browser.diagnostics(args, "before")
    report["active"] = measure(job, frame, args.seconds)
    report["after"] = browser.diagnostics(args, "after")
    report["playback"] = progress(report["before"], report["after"])
    if args.inspect_gpu:
        report["active_gpu"] = browser.diagnostics(args, "gpu", gpu=True)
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


def run(args, report):
    browser = runner.Browser("Astra", args.exe, runner.browser_version(args.exe))
    with args.exe.open("rb") as stream:
        report.update(
            executable=str(args.exe),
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
            command, env = runner.browser_command(browser, profile, urls, "fresh")
            if args.lean:
                command.append("--lean-streaming")
            report["lean_streaming"] = args.lean
            with runner.Job(api, command, env) as job:
                try:
                    observe(job, args, report, fixtures, companion_url)
                    if args.extra_tabs:
                        report["extra_tabs_loaded"] = len(fixtures.matching(urls, job.started))
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra", 4)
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
    parser.add_argument("--lean", action="store_true", help="Enable Astra Lean streaming in this disposable profile")
    parser.add_argument("--extra-tabs", type=int, default=0, choices=range(0, 16),
                        help="Add loopback feed tabs at startup and count confirmed loads")
    args = parser.parse_args()
    args.split = args.split or args.scroll_split
    if args.split and args.extra_tabs:
        parser.error("--extra-tabs is a separate startup workload from split view")
    args.exe = args.exe.resolve()
    if (
        sys.platform != "win32"
        or not args.exe.is_file()
        or args.exe.suffix.lower() != ".exe"
    ):
        parser.error("use a built Astra executable on Windows")
    if not 1 <= args.seconds <= 60:
        parser.error("--seconds must be between 1 and 60")
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "started_utc": runner.timestamp(),
        "url": args.url,
        "seconds": args.seconds,
        "settle_seconds": SETTLE,
        "logical_cpus": os.cpu_count(),
        "background": args.background,
        "status": "incomplete",
        "scope": "Whole Astra job. Playback endpoints cannot distinguish ads, previews or uninterrupted playback.",
    }
    try:
        run(args, report)
        if report["profile_removed"]:
            report["status"] = "collected"
    except (OSError, RuntimeError) as error:
        report["error"] = str(error)
    path = args.out / "report.json"
    path.write_text(
        json.dumps(report, indent=2, ensure_ascii=True) + "\n", encoding="utf-8"
    )
    print(
        path, report["status"], report.get("playback", {}).get("status", "inconclusive")
    )
    if args.split:
        print(
            "split playback",
            report.get("split_playback", {}).get("status", "inconclusive"),
        )
    return int(report["status"] != "collected")


if __name__ == "__main__":
    sys.exit(main())
