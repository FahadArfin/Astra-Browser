"""Check animated GIFs and appended image cards in an isolated Astra feed."""

import argparse
from base64 import b64decode
from collections import Counter
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import struct
import sys
import threading
import time
import zlib

from smoke import Browser as CaptureBrowser
from smoke import Native, PW_RENDERFULLCONTENT, SmokeFailure

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
from runner import (  # noqa: E402
    Browser,
    Job,
    Unsupported,
    Windows,
    browser_command,
    disposable_profile,
    hashlib_file,
    positive_seconds,
    remove_profile,
    verify_profile_policy,
    wait_for,
)


TITLE = "Astra image feed — Astra"
GIF_COLORS = ((241, 42, 28), (17, 191, 222))
MARKER_COLORS = (
    ((122, 38, 104), (246, 192, 39)),
    ((35, 164, 81), (65, 53, 162)),
    ((233, 112, 183), (34, 110, 182)),
)
# Two original 32×32 solid frames, 200 ms each, repeated indefinitely.
GIF = b64decode(
    "R0lGODlhIAAgAIEAAPEqHAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQAFAAAACwA"
    "AAAAIAAgAAAINQABCBxIsKDBgwgTKlzIsKHDhxAjSpxIsaLFixgzatzIsaPHjyBDihxJsqTJ"
    "kyhTqlzJUmRAACH5BAEUAAEALAAAAAAgACAAgRG/3gAAAAAAAAAAAAg1AAEIHEiwoMGDCBMq"
    "XMiwocOHECNKnEixosWLGDNq3Mixo8ePIEOKHEmypMmTKFOqXMlSZEAAOw=="
)
PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra image feed</title>
<link rel=icon href="data:,">
<style>
  html { overflow-anchor: none }
  body { margin: 0; background: #20272d }
  article { display: grid; grid-template-columns: 40% 60%; height: 100vh }
  img { display: block; width: 100%; height: 100vh; object-fit: fill }
  .gap { height: 60vh }
  #end { height: 2px }
</style>
<main><div id=end></div></main>
<script>
const rows = [];
const end = document.getElementById('end');
const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
const report = payload => fetch('progress', {
  method: 'POST', headers: {'Content-Type': 'application/json'},
  body: JSON.stringify(payload),
});
function append() {
  const index = rows.length;
  const row = document.createElement('article');
  const gap = document.createElement('div');
  gap.className = 'gap';
  row.innerHTML = `<img src="still/${index}.png" alt="Color swatches">
                   <img src="animation.gif?card=${index}" alt="Alternating colors">`;
  end.before(row, gap);
  rows.push(row);
}
async function scrollToEnd() {
  const from = scrollY;
  const target = document.scrollingElement.scrollHeight - innerHeight;
  const start = await frame();
  let position = from, steps = 0, stamp = start, maxGap = 0;
  scrollTo({top: target, behavior: 'smooth'});
  while (Math.abs(scrollY - target) > 2) {
    const now = await frame();
    maxGap = Math.max(maxGap, now - stamp);
    stamp = now;
    if (scrollY > position && scrollY < target - 2) ++steps;
    position = scrollY;
    if (now - start > 1500) throw Error('Smooth scroll did not reach the sentinel');
  }
  return {from, target, reached: scrollY, steps, elapsed_ms: stamp - start, max_gap_ms: maxGap};
}
async function run() {
  append();
  new IntersectionObserver(([entry]) => {
    if (entry.isIntersecting && rows.length < 3) append();
  }).observe(end);
  let progress = null;
  for (let stage = 0; stage < 3; ++stage) {
    const row = rows[stage];
    const images = Array.from(row.querySelectorAll('img'));
    await Promise.all(images.map(image => image.decode()));
    await frame();
    await frame();
    const bounds = row.getBoundingClientRect();
    await report({stage, row_count: rows.length, visibility: document.visibilityState,
      y: scrollY, top: bounds.top, height: bounds.height, viewport_height: innerHeight,
      dimensions: images.map(image => [image.naturalWidth, image.naturalHeight]),
      wall_ms: performance.now(), scroll: progress});
    if (stage === 2) break;
    if (!(await fetch(`advance/${stage}`, {cache: 'no-store'})).ok) return;
    progress = await scrollToEnd();
    const endWait = performance.now() + 500;
    while (!rows[stage + 1] && performance.now() < endWait) await frame();
    if (!rows[stage + 1]) throw Error('The visible sentinel did not append a card');
    scrollTo({top: rows[stage + 1].offsetTop, behavior: 'instant'});
  }
}
run().catch(error => report({error: error.message}));
</script>"""


def marker_png(colors):
    def chunk(kind, data):
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data))
        )

    row = b"\0" + b"".join(bytes(color) * 160 for color in colors)
    header = struct.pack(">IIBBBBB", 320, 320, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(row * 320))
        + chunk(b"IEND", b"")
    )


class FixtureHandler(BaseHTTPRequestHandler):
    def respond(self, status, kind=None, content=b""):
        self.send_response(status)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(content)))
        if kind:
            self.send_header("Content-Type", kind)
        self.end_headers()
        if content:
            self.wfile.write(content)

    def do_GET(self):
        if resource := self.server.resources.get(self.path):
            self.respond(200, *resource)
        elif advance := self.server.advance.get(self.path):
            self.respond(204 if advance.wait(self.server.timeout) else 408)
        else:
            self.respond(404)

    def do_POST(self):
        if self.path != "/progress":
            self.respond(404)
            return
        try:
            size = int(self.headers.get("Content-Length", 0))
            if not 0 < size <= 2048:
                raise ValueError("unexpected progress beacon length")
            event = json.loads(self.rfile.read(size))
            if not isinstance(event, dict):
                raise ValueError("unexpected progress beacon")
        except ValueError:
            self.respond(400)
            return
        with self.server.lock:
            self.server.events.append(event)
        self.respond(204)

    def log_message(self, *_):
        pass


@contextmanager
def fixture(timeout):
    with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as server:
        server.advance = {f"/advance/{index}": threading.Event() for index in range(2)}
        server.events = []
        server.lock = threading.Lock()
        server.resources = {"/": ("text/html; charset=utf-8", PAGE)}
        for index, colors in enumerate(MARKER_COLORS):
            server.resources[f"/still/{index}.png"] = "image/png", marker_png(colors)
            server.resources[f"/animation.gif?card={index}"] = "image/gif", GIF
        server.timeout = timeout
        worker = threading.Thread(
            target=server.serve_forever, args=(0.05,), daemon=True
        )
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class OwnedCapture(CaptureBrowser):
    def __init__(self, job):
        self.job = job
        self.native = Native()

    def owns(self, hwnd):
        pid = self.job.process.pid
        return self.native.pid(hwnd) == pid and pid in self.job.pids()


def check_beacon(event, stage, previous):
    if (
        event["stage"] != stage
        or event["row_count"] != stage + 1
        or event["visibility"] != "visible"
        or abs(event["top"]) > 2
        or abs(event["height"] - event["viewport_height"]) > 2
        or event["dimensions"] != [[320, 320], [32, 32]]
    ):
        raise SmokeFailure(
            f"Card {stage} did not report the expected visible images: {event}"
        )
    if previous is None:
        if event["y"] != 0 or event["scroll"] is not None:
            raise SmokeFailure(f"The initial feed was already scrolled: {event}")
        return
    scroll = event["scroll"]
    if (
        not scroll
        or scroll["from"] != previous["y"]
        or not scroll["from"] < scroll["reached"] < event["y"]
        or abs(scroll["reached"] - scroll["target"]) > 2
        or scroll["steps"] < 2
        or event["wall_ms"] <= previous["wall_ms"]
    ):
        raise SmokeFailure(f"Card {stage} did not follow a progressive scroll: {event}")


def matched_samples(samples, color):
    return sum(
        count
        for rgb, count in samples.items()
        if all(abs(actual - expected) <= 8 for actual, expected in zip(rgb, color))
    )


def capture_card(browser, hwnd, stage, out, timeout, observations):
    started = time.perf_counter()
    deadline = started + timeout
    expected_frames = 1 if stage == 1 else len(GIF_COLORS)
    flags = (PW_RENDERFULLCONTENT, 0)
    seen = set()
    last_error = None
    while time.perf_counter() < deadline:
        for flag in flags:
            try:
                image = browser.capture(hwnd, flag)
            except OSError as error:
                last_error = error
                continue
            samples = Counter(image.samples())
            minimum = max(1, samples.total() // 14)
            still = [matched_samples(samples, color) for color in MARKER_COLORS[stage]]
            animated = [matched_samples(samples, color) for color in GIF_COLORS]
            if min(still) < minimum or sum(count >= minimum for count in animated) != 1:
                continue
            # Stick to one capture mode once the card's rendered pixels are confirmed.
            flags = (flag,)
            index = animated.index(max(animated))
            if index not in seen:
                filename = f"card-{stage}-gif-frame-{index}.png"
                image.save(out / filename)
                observations.append(
                    {
                        "gif_rgb": GIF_COLORS[index],
                        "marker_samples": still,
                        "gif_samples": animated[index],
                        "capture": filename,
                        "width": image.width,
                        "height": image.height,
                        "print_window_flags": flag,
                        "elapsed_ms": round(1000 * (time.perf_counter() - started), 1),
                    }
                )
                seen.add(index)
            if len(seen) == expected_frames:
                return
            break
        time.sleep(0.035)
    detail = f" Last capture error: {last_error}." if last_error else ""
    raise SmokeFailure(
        f"Card {stage} showed {len(seen)} of {expected_frames} expected GIF states "
        f"with its PNG swatches in owned-window captures.{detail}"
    )


def exercise(job, server, out, timeout, report):
    def active_frame():
        hwnd = job.main_window("Astra")
        return hwnd if hwnd and job.owned_title(hwnd) == TITLE else None

    hwnd = wait_for(active_frame, timeout)
    if not hwnd:
        raise SmokeFailure("The owned Astra frame did not show the loopback feed")
    browser = OwnedCapture(job)
    previous = None
    for stage in range(len(MARKER_COLORS)):

        def progress():
            browser.require_owned(hwnd)
            with server.lock:
                events = list(server.events)
            for event in events:
                if "error" in event:
                    raise SmokeFailure(f"Feed fixture error: {event['error']}")
                if event.get("stage") == stage:
                    return event
            return None

        event = wait_for(progress, timeout)
        if event is None:
            raise SmokeFailure(f"Missing progress beacon for card {stage}")
        observations = []
        report["cards"].append({"progress": event, "captures": observations})
        check_beacon(event, stage, previous)
        capture_card(browser, hwnd, stage, out, timeout, observations)
        previous = event
        if permit := server.advance.get(f"/advance/{stage}"):
            permit.set()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=positive_seconds, default=5)
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as stream:
        digest = hashlib_file(stream)
    report = {"executable": str(exe), "sha256": digest, "cards": []}
    app = Browser("Astra", exe, digest)
    profile = None
    try:
        verify_profile_policy(app)
        profile = disposable_profile()
        with fixture(args.timeout) as server:
            origin = f"http://127.0.0.1:{server.server_port}"
            argv, env = browser_command(app, profile, [origin + "/"], "fresh")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server={origin}"
            )
            with Job(Windows(), argv, env) as job:
                exercise(job, server, out, args.timeout, report)
                report["exercise_seconds"] = round(time.perf_counter() - job.started, 3)
                report["graceful_exit"] = job.graceful_exit("Astra", seconds=3)
                if not report["graceful_exit"]:
                    raise SmokeFailure("Astra's isolated job did not exit gracefully")
        report["status"] = "passed"
    except Unsupported as error:
        report.update(status="unsupported", reason=str(error))
    except (OSError, RuntimeError, KeyError, TypeError, ValueError) as error:
        report.update(status="failed", reason=str(error))
    finally:
        if profile is not None:
            try:
                report["profile_removed"] = remove_profile(profile)
            except (OSError, RuntimeError) as error:
                report.update(profile_removed=False, cleanup_error=str(error))
            if not report["profile_removed"] and report["status"] == "passed":
                report.update(
                    status="failed",
                    reason="The disposable profile could not be removed",
                )
    (out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    if report["status"] == "passed":
        print(
            "PASS  Animated GIF colors and appended image cards appeared in the Astra feed."
        )
    else:
        print(f"{report['status'].upper()}  {report['reason']}", file=sys.stderr)
    return {"passed": 0, "failed": 1, "unsupported": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
