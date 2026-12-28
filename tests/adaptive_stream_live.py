"""Check loopback adaptive streaming and native statistics in isolated Astra.

Run through tests/isolated_checks.py with case adaptive_stream_live. FFmpeg
with libx264 is required. The page selects each representation from measured
throughput, while the browser appends, decodes and presents the chosen media.
"""

import argparse
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import time
from xml.etree import ElementTree

from feed_render import FixtureHandler
from isolated_checks import check_desktop
from media_controls import MediaBrowser, verify_playback_state
from performance_settings import START_FRESH
from playback import ffmpeg_path
from smoke import SmokeFailure
from wizard import disposable_workspace


TITLE = "Astra adaptive stream fixture"
SEGMENT_SECONDS = 3
SEGMENT_RATES = (4_000_000, 4_000_000, 540_000, 4_000_000, 4_000_000)
LADDER = (("low", 320, 180, 150_000), ("high", 640, 360, 960_000))
SELECTION = ["high", "high", "low", "high", "high"]
SWITCH_TOLERANCE_SECONDS = 0.25
PROBE = bytes(48 * 1024)

PAGE = """<!doctype html><meta charset="utf-8"><title>Astra adaptive stream fixture</title>
<link rel="icon" href="data:,">
<style>video { display: block; width: min(100%, 640px); }</style>
<video muted playsinline></video>
<script>
const {variants, segmentSeconds, segmentCount} = __CONFIG__;
const video = document.querySelector('video');
const report = async data => {
    const response = await fetch('/progress', {method: 'POST',
        headers: {'Content-Type': 'application/json'}, body: JSON.stringify(data)});
    if (!response.ok) throw Error('Fixture report failed: ' + response.status);
};
const response = async name => {
    const result = await fetch(name, {cache: 'no-store'});
    if (!result.ok) throw Error(name + ' failed: ' + result.status);
    return result;
};
const bytes = async name => (await response(name)).arrayBuffer();
const once = (target, type) => new Promise(resolve =>
    target.addEventListener(type, resolve, {once: true}));

async function play() {
    const source = new MediaSource();
    const opened = once(source, 'sourceopen');
    const url = URL.createObjectURL(source);
    video.src = url;
    await opened;
    const buffer = source.addSourceBuffer(variants[0].mime);
    let appendFailed = false;
    for (const event of ['error', 'abort']) {
        buffer.addEventListener(event, () => { appendFailed = true; });
    }
    async function append(path) {
        const data = await bytes(path);
        const updated = once(buffer, 'updateend');
        buffer.appendBuffer(data);
        await updated;
        if (appendFailed) throw Error('Append failed: ' + path);
        return data.byteLength;
    }

    const choices = [];
    async function queueSegment(number) {
        const start = performance.now();
        const sample = await bytes('/link-' + number);
        const rate = Math.floor(sample.byteLength * 8000 / (performance.now() - start));
        const variant = variants.findLast(candidate => candidate.rate <= rate * 0.8);
        if (!variant) throw Error('No representation fits measured throughput: ' + rate);
        if (choices.at(-1)?.name !== variant.name) await append(variant.name + '-init.mp4');
        const mediaBytes = await append(`${variant.name}-${number}.m4s`);
        choices.push({name: variant.name, rate, mediaBytes});
        const expectedEnd = number * segmentSeconds;
        if (video.buffered.length !== 1 || video.buffered.start(0) > 0.05 ||
            Math.abs(video.buffered.end(0) - expectedEnd) > 0.05) {
            throw Error('MediaSource did not buffer a continuous timeline through ' + expectedEnd);
        }
    }

    await queueSegment(1);
    await queueSegment(2);
    const interruptions = [];
    for (const event of ['seeking', 'pause']) {
        video.addEventListener(event, () => interruptions.push(event));
    }
    const phases = {};
    const frameSwitches = [];
    let started, finished;
    const playing = new Promise(resolve => { started = resolve; });
    const adapted = new Promise(resolve => { finished = resolve; });
    let previous = null, longestGap = 0;
    function presented(now, metadata) {
        const {mediaTime, width, height} = metadata;
        const size = `${width}×${height}`;
        const phase = Math.floor(mediaTime / segmentSeconds);
        const offset = mediaTime % segmentSeconds;
        if (previous !== null) {
            if (mediaTime >= 2) longestGap = Math.max(longestGap, now - previous.now);
            // Two switches are expected. Keep a third to expose extra changes
            // without growing the progress beacon on every subsequent frame.
            if (size !== previous.size && frameSwitches.length < 3) {
                frameSwitches.push({from: previous.size, to: size,
                    before: previous.mediaTime, after: mediaTime});
            }
        }
        previous = {now, mediaTime, size};
        if (offset >= 0.25 && offset < segmentSeconds - 0.25) {
            const sample = phases[phase] ??= {first: mediaTime, count: 0, sizes: []};
            if (!sample.sizes.includes(size)) sample.sizes.push(size);
            sample.last = mediaTime;
            sample.count++;
            if (phase === 0) started();
            if (phase === 3 && offset >= 0.75) {
                finished();
                return;
            }
        }
        video.requestVideoFrameCallback(presented);
    }
    video.requestVideoFrameCallback(presented);
    await video.play();
    await playing;
    await report({event: 'ready', playing: !video.paused, width: video.videoWidth,
        height: video.videoHeight, visible: document.visibilityState === 'visible'});
    // Keep the initial representation playing while the native test arms statistics.
    await response('/advance');
    for (let number = 3; number <= segmentCount; ++number) await queueSegment(number);
    await adapted;
    await report({event: 'complete', choices, phases, frameSwitches, longestGap, interruptions,
        sameSource: video.currentSrc === url, playing: !video.paused && !video.ended && !video.error});
}

video.addEventListener('error', () => report({event: 'error', message: video.error?.message}));
play().catch(error => report({event: 'error', message: String(error)}));
</script>"""


def generate(directory, ffmpeg):
    variants = []
    resources = {}
    rates = {}
    for name, width, height, bitrate in LADDER:
        manifest = directory / f"{name}.mpd"
        frames = 24 * SEGMENT_SECONDS
        subprocess.run([
            str(ffmpeg), "-hide_banner", "-loglevel", "error", "-nostdin",
            "-f", "lavfi", "-i", f"testsrc2=s={width}x{height}:r=24:d={SEGMENT_SECONDS * len(SEGMENT_RATES)}",
            "-an", "-c:v", "libx264", "-preset", "ultrafast", "-profile:v", "baseline",
            "-level:v", "3.1", "-pix_fmt", "yuv420p", "-threads", "2",
            "-g", str(frames), "-sc_threshold", "0", "-bf", "0", "-x264-params", "nal-hrd=cbr",
            "-b:v", str(bitrate), "-minrate", str(bitrate), "-maxrate", str(bitrate),
            "-bufsize", str(2 * bitrate), "-f", "dash", "-seg_duration", str(SEGMENT_SECONDS),
            "-use_template", "1", "-use_timeline", "0", "-init_seg_name", f"{name}-init.mp4",
            "-media_seg_name", f"{name}-$Number$.m4s", manifest.name,
        ], cwd=directory, check=True, timeout=12)
        representation = ElementTree.parse(manifest).find(".//{*}Representation")
        codec = representation.get("codecs", "") if representation is not None else ""
        if not re.fullmatch(r"avc1\.[0-9a-fA-F]{6}", codec):
            raise SmokeFailure(f"Invalid H.264 representation in {manifest.name}")
        init = directory / f"{name}-init.mp4"
        resources[f"/{init.name}"] = "video/mp4", init.read_bytes()
        segment_bitrates = []
        for number, link_rate in enumerate(SEGMENT_RATES, start=1):
            segment = directory / f"{name}-{number}.m4s"
            data = segment.read_bytes()
            resources[f"/{segment.name}"] = "video/mp4", data
            rates[f"/{segment.name}"] = link_rate
            segment_bitrates.append(round(len(data) * 8 / SEGMENT_SECONDS))
        variants.append({"name": name, "mime": f'video/mp4; codecs="{codec}"',
                         "size": f"{width}×{height}", "rate": max(segment_bitrates),
                         "segment_bitrates": segment_bitrates})
    low, high = variants
    if (low["mime"] != high["mime"] or low["rate"] >= SEGMENT_RATES[2] * 0.65
            or min(high["segment_bitrates"]) <= SEGMENT_RATES[2]):
        raise SmokeFailure(f"The generated H.264 variants do not straddle the bottleneck: {variants!r}")
    for number, link_rate in enumerate(SEGMENT_RATES, start=1):
        path = f"/link-{number}"
        resources[path] = "application/octet-stream", PROBE
        rates[path] = link_rate
    return variants, resources, rates


class AdaptiveHandler(FixtureHandler):
    def do_GET(self):
        rate = self.server.rates.get(self.path)
        if rate is None:
            return super().do_GET()
        kind, body = self.server.resources[self.path]
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        started = time.monotonic()
        chunk_size = 16 * 1024
        try:
            for start in range(0, len(body), chunk_size):
                end = min(start + chunk_size, len(body))
                time.sleep(max(0, started + end * 8 / rate - time.monotonic()))
                self.wfile.write(body[start:end])
        except ConnectionError:
            pass  # Astra can close an outstanding transfer during cleanup.

    def do_POST(self):
        if self.headers.get("Origin") != f"http://127.0.0.1:{self.server.server_port}":
            return self.respond(403)
        return super().do_POST()


@contextmanager
def fixture(variants, resources, rates, timeout):
    config = {"variants": variants, "segmentSeconds": SEGMENT_SECONDS, "segmentCount": len(SEGMENT_RATES)}
    page = PAGE.replace("__CONFIG__", json.dumps(config)).encode("utf-8")
    with ThreadingHTTPServer(("127.0.0.1", 0), AdaptiveHandler) as server:
        server.rates = rates
        server.resources = {"/": ("text/html; charset=utf-8", page), **resources}
        server.advance = {"/advance": threading.Event()}
        server.events = []
        server.lock = threading.Lock()
        server.timeout = timeout
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.advance["/advance"].set()
            server.shutdown()
            worker.join()


def wait_event(browser, server, name):
    def read():
        with server.lock:
            for event in server.events:
                if event.get("event") == "error":
                    raise SmokeFailure(f"The page reported a playback error: {event!r}")
                if event.get("event") == name:
                    return event
        return None

    return browser.wait(f"the adaptive fixture to report {name}", read)


def verify_playback(event, variants):
    choices = event["choices"]
    if [choice["name"] for choice in choices] != SELECTION:
        raise SmokeFailure(f"Expected a downshift and recovery under the link profile: {choices!r}")
    ladder = {variant["name"]: variant for variant in variants}
    for index, choice in enumerate(choices):
        variant = ladder[choice["name"]]
        if round(choice["mediaBytes"] * 8 / SEGMENT_SECONDS) != variant["segment_bitrates"][index]:
            raise SmokeFailure(f"The page did not receive the full selected segment: {choice!r}")
    high_rate = variants[1]["rate"]
    if not 0 < choices[2]["rate"] * 0.8 < high_rate <= choices[3]["rate"] * 0.8:
        raise SmokeFailure(f"The measured link did not cross the high-variant threshold: {choices!r}")
    if (event["playing"] is not True or event["sameSource"] is not True or event["interruptions"]
            or event["longestGap"] > 900):
        raise SmokeFailure(f"Playback was interrupted across the adaptation: {event!r}")
    for index, choice in enumerate(SELECTION[:4]):
        expected = ladder[choice]["size"]
        phase = event["phases"].get(str(index))
        if not phase or phase["sizes"] != [expected] or phase["count"] < 3 or phase["last"] - phase["first"] < 0.2:
            raise SmokeFailure(f"Missing presented frames at {expected} in segment {index + 1}: {phase!r}")
    expected_switches = [
        (index * SEGMENT_SECONDS, ladder[prior]["size"], ladder[current]["size"])
        for index, (prior, current) in enumerate(zip(SELECTION, SELECTION[1:]), start=1)
        if prior != current
    ]
    switches = event["frameSwitches"]
    if len(switches) != len(expected_switches):
        raise SmokeFailure(f"Unexpected number of presented resolution changes: {switches!r}")
    for switch, (boundary, old_size, new_size) in zip(switches, expected_switches):
        before, after = switch["before"], switch["after"]
        if (switch["from"] != old_size or switch["to"] != new_size
                or not 0 < after - before <= SWITCH_TOLERANCE_SECONDS
                or not abs(after - boundary) <= SWITCH_TOLERANCE_SECONDS):
            raise SmokeFailure(f"Unexpected presented resolution change near {boundary} s: {switch!r}")


def run(args, ffmpeg, result):
    with disposable_workspace() as workspace:
        variants, resources, rates = generate(workspace, ffmpeg)
        result["variants"] = variants
        result["link_bits_per_second"] = SEGMENT_RATES
        with fixture(variants, resources, rates, args.timeout) as server:
            url = f"http://127.0.0.1:{server.server_port}/"
            browser = MediaBrowser(args.exe, workspace / "data", args.out, server.server_port, args.timeout)
            try:
                browser.click_task(browser.dialog("Astra setup"), START_FRESH)
                frame = browser.wait("the Astra frame with an address field", lambda: next(
                    (window for window in browser.frames() if browser.address(window)), None,
                ))
                browser.navigate(frame, url)
                browser.wait("the loopback page in Astra", lambda: browser.state(frame) == (f"{TITLE} — Astra", url))
                ready = result["ready"] = wait_event(browser, server, "ready")
                low, high = (variant["size"] for variant in variants)
                if (f'{ready["width"]}×{ready["height"]}' != high or ready["playing"] is not True
                        or ready["visible"] is not True):
                    raise SmokeFailure(f"The high representation did not start visibly: {ready!r}")
                initial = result["initial_statistics"] = browser.shortcut_statistics(frame)
                verify_playback_state(initial, "Playing")
                if "Keep playing in this tab and reopen statistics" not in initial:
                    raise SmokeFailure(f"Native statistics did not start an observation: {initial!r}")
                server.advance["/advance"].set()
                completed = result["playback"] = wait_event(browser, server, "complete")
                verify_playback(completed, variants)
                final = result["final_statistics"] = browser.shortcut_statistics(frame)
                verify_playback_state(final, "Playing")
                expected = f"Resolution changes 2 (1 up, 1 down, 0 same pixel count) · {high} → {high}"
                if expected not in final or not re.search(r"Dropped \d+/[1-9]\d* frames during observation", final):
                    raise SmokeFailure(f"Native statistics missed the adaptive playback window: {final!r}")
                timeline = re.search(
                    rf"Recent resolution changes\r?\n"
                    rf"{re.escape(high)} → {re.escape(low)} · \+([\d.]+) s · media 0:([\d.]+)\r?\n"
                    rf"{re.escape(low)} → {re.escape(high)} · \+([\d.]+) s · media 0:([\d.]+)(?:\r?\n|$)",
                    final,
                )
                if timeline is None:
                    raise SmokeFailure(f"Native statistics missed the measured transitions: {final!r}")
                down_elapsed, down_position, up_elapsed, up_position = map(float, timeline.groups())
                if not (0 < down_elapsed < up_elapsed and 0 < down_position < up_position):
                    raise SmokeFailure(f"Native statistics reported out-of-order transitions: {timeline.group()!r}")
                for position, change in zip((down_position, up_position), completed["frameSwitches"]):
                    if abs(position - change["after"]) > SWITCH_TOLERANCE_SECONDS:
                        raise SmokeFailure(f"Native statistics reported a change at {position} s, "
                                           f"compared with presented frames {change!r}")
            finally:
                browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--timeout", type=float, default=18)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Provide a Windows Astra executable and a finite positive timeout")
    if not os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP"):
        parser.error("Run adaptive_stream_live through tests/isolated_checks.py")
    check_desktop()
    ffmpeg = ffmpeg_path()
    if ffmpeg is None:
        parser.error("FFmpeg with libx264 is required")
    args.out.mkdir(parents=True, exist_ok=False)
    result = {}
    try:
        run(args, ffmpeg, result)
    except (OSError, RuntimeError, subprocess.SubprocessError, ElementTree.ParseError) as error:
        result.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    else:
        result["status"] = "passed"
        print("PASS  Astra played both bitrate transitions and reported one downshift and one upshift", flush=True)
    (args.out / "adaptation.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return int(result["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
