"""Observe hardware overlay presents during synthetic Astra playback on Windows.

    python -B tests/overlay_presentation.py --exe target/release/astra.exe \
        --presentmon C:/tools/PresentMon.exe --out out/overlay-presentation

Use a PresentMon 2.x console executable and an account that can collect ETW.
Only aggregate observations from the disposable WebView2 GPU process are retained.
Use --require-playback-correlated-overlay to require the same reported swap-chain
address in two playback captures and no displayed presents at that address during the paused control.
"""

import argparse
from collections import Counter
import csv
from itertools import pairwise
import json
from pathlib import Path
from queue import Empty
import re
import subprocess
import sys
import time
from urllib.parse import urlsplit
from uuid import uuid4

from media_controls import DIALOG_TEXT, VK_SPACE, MediaBrowser
import playback
from performance_settings import START_FRESH
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT
from wizard import disposable_workspace


OVERLAY_MODE = "Hardware Composed: Independent Flip"
PRESENT_TRACE_SECONDS = 3
MIN_CORRELATED_PRESENTS = 15
MAX_SAMPLE_GAP_MS = 750
SWAP_CHAIN_ADDRESS = re.compile(r"0x[0-9a-f]{1,16}", re.I)
PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra overlay playback</title>
<style>
body {margin:0;background:#111;overflow:hidden}
video {display:block;width:100vw;height:100vh;object-fit:contain}
</style>
<video muted autoplay playsinline preload=auto src="clip.mp4"></video>
<script>
const video = document.querySelector("video");
let presentedFrames = 0;
let frameMediaTime = null;
let sequence = 0;
function present(now, frame) {
    presentedFrames = frame.presentedFrames;
    frameMediaTime = frame.mediaTime;
    video.requestVideoFrameCallback(present);
}
video.requestVideoFrameCallback(present);
function sample(event) {
    fetch("report", {method: "POST", keepalive: true,
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify({event, visibility: document.visibilityState,
            sequence: ++sequence,
            recordedMs: performance.timeOrigin + performance.now(),
            domFullscreen: document.fullscreenElement === video ? "video"
                : document.fullscreenElement ? "other" : "none",
            viewport: [innerWidth, innerHeight],
            paused: video.paused, position: video.currentTime,
            width: video.videoWidth, height: video.videoHeight,
            rendered: presentedFrames, frameMediaTime})
    });
}
video.addEventListener("error", () => sample("error"));
document.addEventListener("visibilitychange", () => sample("visibilitychange"));
document.addEventListener("fullscreenchange", () => sample("fullscreenchange"));
addEventListener("resize", () => sample("resize"));
setInterval(() => sample("state"), 200);
</script>"""


def gpu_pid(browser, frame):
    browser.key(frame, ord("G"), VK_CONTROL, VK_SHIFT)
    dialog = browser.dialog("GPU and memory")
    try:
        snapshot = browser.edit_text(browser.control(dialog, DIALOG_TEXT))
        pids = re.findall(r"^WebView2 GPU \(PID ([1-9]\d*)\)\s", snapshot, re.M)
        if len(pids) != 1:
            raise SmokeFailure("Expected one GPU process for the disposable WebView2 profile")
        return pids[0]
    finally:
        browser.close_statistics(dialog)


def playback_samples(events):
    observed = []
    while True:
        try:
            event = events.get_nowait()
        except Empty:
            return sorted(observed, key=lambda sample: sample["sequence"])
        if event["event"] == "error":
            raise SmokeFailure("The synthetic H.264 fixture reported a playback error")
        observed.append(event)


def read_presents(stream, pid, *, require_identified_chains=False):
    modes = Counter()
    chains = {}
    unidentified = False
    rows = csv.DictReader(stream)
    required = {"Application", "ProcessID", "PresentMode", "SwapChainAddress"}
    if not required.issubset(rows.fieldnames or ()):
        raise SmokeFailure("PresentMon CSV did not contain process, presentation mode and swap chain")
    for row in rows:
        application = row["Application"] or ""
        if row["ProcessID"] != pid or application.casefold() != "msedgewebview2.exe":
            raise SmokeFailure("PresentMon returned a row outside the selected WebView2 process")
        mode = row["PresentMode"]
        if not mode:
            raise SmokeFailure("PresentMon returned a row without a presentation mode")
        modes[mode] += 1
        address = row["SwapChainAddress"] or ""
        if SWAP_CHAIN_ADDRESS.fullmatch(address) and (chain := int(address, 16)):
            chains.setdefault(chain, Counter())[mode] += 1
        else:
            unidentified = True
    if require_identified_chains and unidentified:
        return modes, None
    return modes, chains


def capture_presents(presentmon, workspace, pid, phase):
    output = workspace / f"webview2-presents-{phase}.csv"
    session = [presentmon, "--session_name", f"Astra-Overlay-{uuid4().hex}"]
    try:
        capture = subprocess.run(
            [
                *session,
                "--process_id", pid,
                "--timed", str(PRESENT_TRACE_SECONDS),
                "--terminate_after_timed", "--exclude_dropped",
                "--no_track_input", "--no_track_gpu", "--no_console_stats",
                "--output_file", output,
            ],
            capture_output=True, text=True, errors="replace", timeout=12,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    except subprocess.TimeoutExpired:
        subprocess.run(
            [*session, "--terminate_existing_session"],
            capture_output=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        raise SmokeFailure("PresentMon did not finish its timed recording") from None
    if capture.returncode != 0:
        raise SmokeFailure(f"PresentMon exited with code {capture.returncode}. {capture.stderr.strip()}")

    if not output.is_file():
        return Counter(), None
    with output.open(encoding="utf-8-sig", newline="") as stream:
        return read_presents(stream, pid, require_identified_chains=phase == "paused")


def clip_state(sample, paused):
    return (
        sample["visibility"] == "visible" and sample["paused"] is paused
        and (sample["width"], sample["height"]) == (1920, 1080)
        and sample["frameMediaTime"] is not None
    )


def assess_phase_samples(samples, capture_start_ms, capture_end_ms, name, paused):
    before, after = samples[0], samples[-1]
    if capture_end_ms - capture_start_ms < (PRESENT_TRACE_SECONDS - 0.5) * 1000:
        raise SmokeFailure(f"The timed capture ended early in {name}")
    if not (
        0 <= capture_start_ms - before["recordedMs"] <= MAX_SAMPLE_GAP_MS
        and 0 <= after["recordedMs"] - capture_end_ms <= MAX_SAMPLE_GAP_MS
    ):
        raise SmokeFailure(f"The renderer samples did not bracket the capture in {name}")
    for previous, current in pairwise(samples):
        if (current["sequence"] != previous["sequence"] + 1
                or not 0 <= current["recordedMs"] - previous["recordedMs"] <= MAX_SAMPLE_GAP_MS):
            raise SmokeFailure(f"The renderer samples had a gap during {name}")
    if not all(
        clip_state(sample, paused)
        and sample["domFullscreen"] == before["domFullscreen"]
        and sample["viewport"] == before["viewport"]
        for sample in samples
    ):
        raise SmokeFailure(f"The synthetic video state or layout changed during {name}")

    advanced = after["rendered"] - before["rendered"]
    position_delta = after["position"] - before["position"]
    frame_delta = after["frameMediaTime"] - before["frameMediaTime"]
    if paused:
        if advanced != 0 or abs(position_delta) > 0.01 or frame_delta != 0:
            raise SmokeFailure("The paused control advanced during its trace")
    elif min(position_delta, frame_delta) < PRESENT_TRACE_SECONDS - 0.5 or advanced < 30:
        raise SmokeFailure(f"The synthetic video did not advance visibly during {name}")
    return {
        "rendered_frames_advanced": advanced,
        "presented_media_seconds_advanced": round(frame_delta, 3),
        "renderer_samples": len(samples),
        "renderer_observation_ms": round(after["recordedMs"] - before["recordedMs"]),
        "dom_fullscreen": before["domFullscreen"],
        "viewport_css_px": before["viewport"],
    }


def trace_phase(browser, events, presentmon, workspace, pid, name, paused):
    def observe_transition():
        return next(
            (sample for sample in reversed(playback_samples(events)) if clip_state(sample, paused)),
            None,
        )

    transitioned = browser.wait(f"visible synthetic video in {name}", observe_transition)
    # Ignore transition samples before the trace starts.
    def samples_after(sequence):
        return [sample for sample in playback_samples(events) if sample["sequence"] > sequence]

    before = browser.wait(
        f"stable synthetic video before {name}",
        lambda: samples_after(transitioned["sequence"]),
    )[-1]
    capture_start_ms = time.time() * 1000
    modes, chains = capture_presents(presentmon, workspace, pid, name)
    capture_end_ms = time.time() * 1000
    samples = [before]

    def observe_capture_end():
        samples.extend(samples_after(before["sequence"]))
        return any(sample["recordedMs"] >= capture_end_ms for sample in samples[1:])

    browser.wait(f"synthetic video after {name}", observe_capture_end)
    samples.sort(key=lambda sample: sample["sequence"])
    after_index = next(
        index for index, sample in enumerate(samples[1:], start=1)
        if sample["recordedMs"] >= capture_end_ms
    )
    phase = assess_phase_samples(samples[:after_index + 1], capture_start_ms, capture_end_ms, name, paused)
    phase["displayed_present_modes"] = dict(modes)
    return phase, modes, chains


def playback_correlated_chains(first, paused, second):
    # Compare reported addresses within one GPU process. An address
    # can be reused, and PresentMon does not identify the video's surface.
    if first is None or paused is None or second is None:
        return 0
    return sum(
        first[chain][OVERLAY_MODE] >= MIN_CORRELATED_PRESENTS
        and second[chain][OVERLAY_MODE] >= MIN_CORRELATED_PRESENTS
        and chain not in paused
        for chain in first.keys() & second.keys()
    )


def run(args, ffmpeg, report):
    with disposable_workspace() as workspace:
        clip, report["fixture"] = playback.generate(ffmpeg, 1080, workspace, "autoplay")
        with playback.fixture(clip, "autoplay", document=PAGE) as (url, events):
            browser = MediaBrowser(
                args.exe, workspace / "data", args.out, urlsplit(url).port, 12,
            )
            try:
                browser.click_task(browser.dialog("Astra setup"), START_FRESH)
                frame = browser.wait(
                    "the Astra frame with a native address edit",
                    lambda: next((window for window in browser.frames() if browser.address(window)), None),
                )
                browser.navigate(frame, url)
                browser.wait("loopback overlay playback", lambda: playback_samples(events))
                pid = gpu_pid(browser, frame)
                # Discard samples taken while the capability dialog covered the clip.
                playback_samples(events)
                report["phases"] = {}
                modes = Counter()
                advanced = 0
                chains = []
                for name, paused in [("playback", False), ("paused", True), ("resumed", False)]:
                    if name != "playback":
                        browser.key(frame, VK_SPACE, VK_CONTROL, VK_SHIFT)
                    phase, counts, observed = trace_phase(
                        browser, events, args.presentmon, workspace, pid, name, paused,
                    )
                    report["phases"][name] = phase
                    if not paused:
                        modes.update(counts)
                        advanced += phase["rendered_frames_advanced"]
                    chains.append(observed)
                layouts = {
                    (phase["dom_fullscreen"], tuple(phase["viewport_css_px"]))
                    for phase in report["phases"].values()
                }
                if len(layouts) != 1:
                    raise SmokeFailure("The fixture layout changed between capture phases")
                if gpu_pid(browser, frame) != pid:
                    raise SmokeFailure("The WebView2 GPU process changed during the trace")
            finally:
                browser.cleanup()

    overlay_count = modes[OVERLAY_MODE]
    correlated = playback_correlated_chains(*chains)
    if correlated:
        status = "playback_correlated_overlay_observed"
    elif overlay_count:
        status = "process_overlay_observed"
    else:
        status = "process_overlay_not_observed" if modes else "no_displayed_presents_captured"
    report.update(
        status=status,
        presentmon_seconds=PRESENT_TRACE_SECONDS * len(report["phases"]),
        presentmon_seconds_per_phase=PRESENT_TRACE_SECONDS,
        webview2_gpu_pid=int(pid),
        displayed_present_modes=dict(modes),
        hardware_overlay_presents=overlay_count,
        playback_correlated_swap_chains=correlated,
        paused_swap_chain_observation_usable=chains[1] is not None,
        fixture_rendered_frames_advanced=advanced,
        scope=(
            "Present modes apply to reported swap-chain addresses in the disposable WebView2 GPU process. "
            "Sampled renderer state brackets each timed capture. The timestamps bound the phase, "
            "and the content-owned swap chain is unidentified."
        ),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--presentmon", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--require-playback-correlated-overlay", action="store_true")
    args = parser.parse_args()
    args.exe, args.presentmon, args.out = (path.resolve() for path in (args.exe, args.presentmon, args.out))
    if sys.platform != "win32" or not args.exe.is_file() or not args.presentmon.is_file():
        parser.error("Run on Windows with existing Astra and PresentMon console executables")
    ffmpeg = playback.ffmpeg_path()
    if ffmpeg is None:
        parser.error("FFmpeg with libx264 is required for the loopback fixture")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "executable": str(args.exe),
        "sha256": playback.digest(args.exe),
        "presentmon_sha256": playback.digest(args.presentmon),
    }
    try:
        run(args, ffmpeg, report)
    except (OSError, RuntimeError, UnicodeError, csv.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
    result = json.dumps(report, indent=2)
    (args.out / "overlay-presentation.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(
        report["status"] in {"failed", "no_displayed_presents_captured"}
        or (
            args.require_playback_correlated_overlay
            and report["status"] != "playback_correlated_overlay_observed"
        )
    )


if __name__ == "__main__":
    sys.exit(main())
