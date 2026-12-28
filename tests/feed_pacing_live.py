"""Measure frame callbacks and asynchronous pagination during native feed scrolling."""

import argparse
from contextlib import contextmanager
import ctypes
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import sys
import threading
import time

from feed_render import GIF, MARKER_COLORS, FixtureHandler, OwnedCapture, marker_png
from ram_delta import runner
from smoke import SmokeFailure, win_error
from wheel_live import IsolatedWheel, WEBVIEW_RENDER_CLASS, WM_MOUSEWHEEL


TITLE = "Astra feed pacing"
CARDS_PER_BATCH = 4
CARD_LIMIT = 256
SAMPLE_MS = 5500
WHEEL_POSTS = 48
WHEEL_INTERVAL_SECONDS = 0.1
WHEEL_DELTA = -240
FIRST_PAGE_DELAY_SECONDS = 0.25
LIMITS = {"p95_gap_ms": 80, "max_gap_ms": 500}

PAGE = b"""<!doctype html><meta charset="utf-8"><title>Astra feed pacing</title>
<link rel="icon" href="data:,">
<style>
  html { overflow-anchor: none }
  body { margin: 0; background: #20272d; color: white; font: 16px system-ui }
  article { box-sizing: border-box; height: clamp(190px, 34vh, 290px);
            display: flex; align-items: stretch; gap: 12px; padding: 8px 20px;
            border-bottom: 1px solid #546471 }
  article span { width: 90px }
  img { min-width: 0; flex: 3; object-fit: fill }
  img.animation { flex: 1 }
</style>
<main></main>
<script>
const {batchSize, cardLimit, sampleMs} = __CONFIG__;
const main = document.querySelector('main');
const gaps = [], movingGaps = [], seenNew = new Set();
let cards = 0, start = null, lastStamp = null, lastY = 0, lastWheel = 0;
let firstFrameDelay = null, firstMovement = null, lastMovement = null;
let ready = false, finished = false, hidden = false, wheelCount = 0, imageErrors = 0;
let loadingPage = false, loadedPages = 0, pageError = null;
let firstPageRequest = null, firstPageAppend = null, firstPageBottom = null;
let firstPageWheels = 0, wheelsDuringFirstPage = 0;
let resumedAfterAppend = null;
const report = (event, payload) => fetch('/progress', {
  method: 'POST', headers: {'Content-Type': 'application/json'},
  body: JSON.stringify({event, ...payload}),
});
const layout = () => ({y: scrollY, height: document.scrollingElement.scrollHeight,
  viewport: innerHeight, visibility: document.visibilityState, cards, title: document.title});

function appendBatch(indices) {
  const fragment = document.createDocumentFragment();
  const decoded = [];
  for (const index of indices) {
    const row = document.createElement('article');
    row.dataset.card = index;
    row.innerHTML = `<span>Card ${index + 1}</span>
      <img src="/still/${index}.png" alt="Color swatches" decoding="async">
      ${index % batchSize === 0 ? `<img src="/animation.gif?card=${index}"
        alt="Alternating colors" class="animation" decoding="async">` : ''}`;
    fragment.append(row);
    ++cards;
  }
  const rows = Array.from(fragment.children);
  main.append(fragment);
  for (const row of rows) {
    decoded.push(Promise.all(Array.from(row.querySelectorAll('img'), image => image.decode()))
      .then(() => row.dataset.decoded = 'true', () => { ++imageErrors; }));
  }
  if (cards > batchSize) {
    // Exercise native chrome callbacks from same-document URL and title changes as the feed grows.
    history.replaceState(null, '', `?cursor=${cards - 1}`);
    document.title = `Astra feed pacing ${cards}`;
    history.replaceState(null, '', `?cursor=${cards}`);
  }
  return Promise.all(decoded);
}

async function loadNextPage(bottom) {
  loadingPage = true;
  const firstPage = loadedPages === 0;
  if (firstPage) {
    firstPageRequest = performance.now();
    firstPageBottom = bottom;
    firstPageWheels = wheelCount;
  }
  try {
    const response = await fetch(`/page/${cards}`, {cache: 'no-store'});
    if (!response.ok) throw Error(`HTTP ${response.status}`);
    const indices = await response.json();
    if (finished) return;
    appendBatch(indices);
    ++loadedPages;
    if (firstPage) {
      firstPageAppend = performance.now();
      wheelsDuringFirstPage = wheelCount - firstPageWheels;
    }
  } catch (error) {
    pageError = String(error);
  } finally {
    loadingPage = false;
  }
}

function summary(samples) {
  const sorted = samples.slice().sort((a, b) => a - b);
  const percentile = fraction => sorted[Math.ceil(sorted.length * fraction) - 1] ?? null;
  return {count: sorted.length, p50_gap_ms: percentile(0.5), p95_gap_ms: percentile(0.95),
    p99_gap_ms: percentile(0.99), max_gap_ms: sorted.at(-1) ?? null,
    gaps_over_50_ms: sorted.filter(gap => gap > 50).length};
}

function sample(stamp) {
  const elapsed = performance.now() - start;
  const y = scrollY;
  if (lastStamp === null) {
    firstFrameDelay = elapsed;
  } else {
    const gap = stamp - lastStamp;
    gaps.push(gap);
    if (y > lastY) movingGaps.push(gap);
  }
  if (y > lastY) {
    firstMovement ??= elapsed;
    lastMovement = elapsed;
    if (firstPageAppend !== null && lastWheel > firstPageAppend && y > firstPageBottom + 2) {
      resumedAfterAppend ??= performance.now() - firstPageAppend;
    }
    const row = document.elementFromPoint(innerWidth / 2, innerHeight / 2)?.closest('article');
    if (row?.dataset.decoded === 'true' && Number(row.dataset.card) >= batchSize) {
      seenNew.add(Number(row.dataset.card));
    }
  }
  lastY = y;
  lastStamp = stamp;
  hidden ||= document.visibilityState !== 'visible';
  if (elapsed < sampleMs) {
    requestAnimationFrame(sample);
    return;
  }
  finished = true;
  report('done', {...layout(), elapsed_ms: elapsed, input_span_ms: lastWheel - start,
    first_frame_delay_ms: firstFrameDelay, scroll_span_ms: lastMovement - firstMovement,
    trusted_wheels: wheelCount, hidden_during_sample: hidden, image_errors: imageErrors,
    pagination: {loaded_pages: loadedPages, error: pageError, wheels_while_waiting: wheelsDuringFirstPage,
      first_wait_ms: firstPageAppend === null ? null : firstPageAppend - firstPageRequest,
      resume_after_append_ms: resumedAfterAppend},
    visible_appended_cards: seenNew.size, all_frames: summary(gaps), moving_frames: summary(movingGaps)});
}

addEventListener('wheel', event => {
  if (!ready || finished || !event.isTrusted || event.deltaY <= 0) return;
  ++wheelCount;
  lastWheel = performance.now();
  if (start === null) {
    start = lastWheel;
    requestAnimationFrame(sample);
  }
}, {passive: true});

addEventListener('scroll', () => {
  if (start === null || finished || loadingPage || pageError || scrollY <= 0 || cards >= cardLimit) return;
  const bottom = document.scrollingElement.scrollHeight - innerHeight;
  // Hold the first load until the wheel reaches the current end. Later pages can prefetch.
  const threshold = loadedPages === 0 ? 2 : innerHeight * 0.65;
  if (bottom - scrollY <= threshold) loadNextPage(bottom);
}, {passive: true});

document.addEventListener('visibilitychange', () => {
  if (start !== null && !finished && document.visibilityState !== 'visible') hidden = true;
});

appendBatch(Array.from({length: batchSize}, (_, index) => index)).then(() => requestAnimationFrame(() => {
  ready = true;
  report('ready', {...layout(), initial_image_errors: imageErrors, top_level: window === window.top});
}));
</script>""".replace(b"__CONFIG__", json.dumps({
    "batchSize": CARDS_PER_BATCH, "cardLimit": CARD_LIMIT, "sampleMs": SAMPLE_MS,
}).encode("ascii"))


class PagingHandler(FixtureHandler):
    def do_GET(self):
        if self.path == f"/page/{CARDS_PER_BATCH}":
            time.sleep(FIRST_PAGE_DELAY_SECONDS)
        super().do_GET()


@contextmanager
def fixture():
    markers = [marker_png(colors) for colors in MARKER_COLORS]
    with ThreadingHTTPServer(("127.0.0.1", 0), PagingHandler) as server:
        server.events = []
        server.lock = threading.Lock()
        server.advance = {}
        server.resources = {"/": ("text/html; charset=utf-8", PAGE)}
        for card in range(CARD_LIMIT):
            server.resources[f"/still/{card}.png"] = "image/png", markers[card % len(markers)]
        for card in range(0, CARD_LIMIT, CARDS_PER_BATCH):
            server.resources[f"/animation.gif?card={card}"] = "image/gif", GIF
        for offset in range(CARDS_PER_BATCH, CARD_LIMIT, CARDS_PER_BATCH):
            cards = list(range(offset, offset + CARDS_PER_BATCH))
            server.resources[f"/page/{offset}"] = "application/json", json.dumps(cards).encode("ascii")
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def wait_for_event(job, server, kind, seconds):
    def find_event():
        if job.process.pid not in job.pids():
            raise SmokeFailure(f"Astra exited before the feed reported {kind}")
        with server.lock:
            return next((event for event in server.events if event.get("event") == kind), None)

    event = runner.wait_for(find_event, seconds)
    if event is None:
        raise SmokeFailure(f"Timed out waiting for the feed to report {kind}")
    return event


def check_sample(initial, result):
    if result["visibility"] != "visible" or result["hidden_during_sample"]:
        raise SmokeFailure("The measured page did not stay visible in WebView2")
    if (result["trusted_wheels"] < WHEEL_POSTS // 2 or result["input_span_ms"] < 3500
            or result["scroll_span_ms"] < 3000
            or result["y"] < 2 * initial["viewport"]):
        raise SmokeFailure("The trusted wheel stream did not advance the feed for several seconds")
    pagination = result["pagination"]
    if pagination["error"] is not None or pagination["loaded_pages"] < 2:
        raise SmokeFailure(f"The feed did not finish repeated asynchronous page loads ({pagination})")
    if (pagination["first_wait_ms"] is None
            or pagination["first_wait_ms"] < FIRST_PAGE_DELAY_SECONDS * 1000
            or pagination["wheels_while_waiting"] < 1
            or pagination["resume_after_append_ms"] is None
            or pagination["resume_after_append_ms"] > LIMITS["max_gap_ms"]):
        raise SmokeFailure(f"Trusted wheel scrolling did not resume past the delayed page ({pagination})")
    if (result["cards"] < 3 * CARDS_PER_BATCH or result["height"] <= initial["height"]
            or result["visible_appended_cards"] < 2 or result["image_errors"]):
        raise SmokeFailure("Scrolling did not bring newly appended, decoded cards into view")
    if result["elapsed_ms"] < SAMPLE_MS or result["moving_frames"]["count"] < WHEEL_POSTS // 2:
        raise SmokeFailure("The sample did not contain enough observed scroll movement for pacing")
    if result["first_frame_delay_ms"] > LIMITS["max_gap_ms"]:
        raise SmokeFailure("The first frame callback after trusted wheel delivery exceeded 500 ms")
    for scope in ("all_frames", "moving_frames"):
        for metric, limit in LIMITS.items():
            if result[scope][metric] is None or result[scope][metric] > limit:
                raise SmokeFailure(f"{scope} {metric} exceeded the {limit} ms coarse limit")


def exercise(job, server, wheel, report):
    def feed_frame():
        hwnd = job.main_window("Astra")
        return hwnd if hwnd and job.owned_title(hwnd) == f"{TITLE} — Astra" else None

    frame = runner.wait_for(feed_frame, 5)
    if not frame:
        raise SmokeFailure("The owned Astra frame did not select the loopback feed")
    browser = OwnedCapture(job)
    wheel.window_thread(browser, frame)
    initial = report["ready"] = wait_for_event(job, server, "ready", 3)
    if (initial["visibility"] != "visible" or not initial["top_level"] or initial["y"] != 0
            or initial["cards"] != CARDS_PER_BATCH or initial["initial_image_errors"]
            or initial["viewport"] <= 0 or initial["height"] <= initial["viewport"]):
        raise SmokeFailure("The initial visible feed was not ready with its first decoded cards")
    point_target = runner.wait_for(lambda: wheel.target(browser, frame), 2)
    if point_target is None:
        raise SmokeFailure("The visible owned WebView2 render widget did not cover the pane center")
    target, point = point_target
    if not all(-32768 <= value <= 32767 for value in (point.x, point.y)):
        raise SmokeFailure("The test point exceeds WM_MOUSEWHEEL's signed coordinates")
    coordinates = ctypes.c_int32(((point.y & 0xFFFF) << 16) | (point.x & 0xFFFF)).value
    delta = (WHEEL_DELTA & 0xFFFF) << 16
    report["wheel_target_window_class"] = WEBVIEW_RENDER_CLASS
    report["wheel_posts"] = 0
    begin = time.perf_counter()
    for index in range(WHEEL_POSTS):
        time.sleep(max(0, begin + index * WHEEL_INTERVAL_SECONDS - time.perf_counter()))
        browser.require_owned(frame)
        if not browser.native.visible(target):
            raise SmokeFailure("The owned WebView2 render widget stopped being visible")
        if not job.post_owned(target, WM_MOUSEWHEEL, delta, coordinates):
            raise win_error("PostMessageW(WM_MOUSEWHEEL) to the owned render widget")
        report["wheel_posts"] += 1
    report["wheel_post_span_ms"] = round((time.perf_counter() - begin) * 1000, 1)

    result = report["sample"] = wait_for_event(job, server, "done", 3)
    check_sample(initial, result)
    expected_title = f"{TITLE} {result['cards']} — Astra"
    expected_address = f"http://127.0.0.1:{server.server_port}/?cursor={result['cards']}"
    if not runner.wait_for(lambda: browser.state(frame) == (expected_title, expected_address), 1):
        raise SmokeFailure("Astra's selected window did not show the final feed title and address")
    report["final_window_title"] = expected_title
    report["final_window_address"] = expected_address


def run(exe, report):
    wheel = IsolatedWheel()
    with exe.open("rb") as stream:
        report["sha256"] = runner.hashlib_file(stream)
    app = runner.Browser("Astra", exe, report["sha256"])
    runner.verify_profile_policy(app)
    profile = runner.disposable_profile()
    try:
        with fixture() as server:
            origin = f"http://127.0.0.1:{server.server_port}"
            argv, env = runner.browser_command(app, profile, [origin + "/"], "fresh")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server={origin}"
            )
            with runner.Job(runner.Windows(), argv, env, desktop=wheel.desktop) as job:
                exercise(job, server, wheel, report)
                report["graceful_exit"] = job.graceful_exit("Astra", seconds=3)
                if not report["graceful_exit"]:
                    raise SmokeFailure("The disposable Astra job did not exit gracefully")
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=3)
    if not report["profile_removed"]:
        raise SmokeFailure("The disposable profile could not be removed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or not exe.is_file():
        parser.error("Use the isolated Windows desktop runner with an Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "exe": str(exe),
        "scope": "requestAnimationFrame timing in a selected, visible WebView2 tab on an isolated desktop",
        "input": "posted WM_MOUSEWHEEL to the owned render widget",
        "limits": LIMITS,
        "requested_sample_ms": SAMPLE_MS,
        "first_page_delay_ms": round(FIRST_PAGE_DELAY_SECONDS * 1000),
    }
    started = time.perf_counter()
    try:
        run(exe, report)
        report["status"] = "passed"
    except runner.Unsupported as error:
        report.update(status="unsupported", reason=str(error))
    except (OSError, RuntimeError, KeyError, TypeError, ValueError) as error:
        report.update(status="failed", reason=str(error))
    report["seconds"] = round(time.perf_counter() - started, 3)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if report["status"] == "passed":
        sample = report["sample"]
        print(f"PASS  {sample['cards']} feed cards, {sample['y']:.0f} CSS pixels of scroll, "
              f"{sample['all_frames']['p95_gap_ms']:.1f} ms p95 rAF gap")
    else:
        print(f"{report['status'].upper()}  {report['reason']}", file=sys.stderr)
    return {"passed": 0, "failed": 1, "unsupported": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
