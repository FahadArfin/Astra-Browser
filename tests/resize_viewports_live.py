"""Check viewport updates in two loopback pages from the owned frame fixture."""

import ctypes
from ctypes import wintypes
import math
import time
from urllib.parse import urlsplit

from appearance_live import WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE
from msaa_live import ROLE_PUSH_BUTTON, client_for
from smoke import FixtureHandler, SmokeFailure, VK_CONTROL, win_error
from wheel_live import WEBVIEW_HOST_CLASS


PAGES = ("two", "one")  # Active tab on the left, companion on the right.
VIEWPORT_PREFIX = "/resize-viewport/"
SWP_NOMOVE = 0x0002
VIEWPORT_SCRIPT = b"""
<script>
(() => {
  const page = location.pathname.split('/').pop();
  if (page !== 'one' && page !== 'two') return;
  let previous, sequence = 0;
  function report() {
    const state = [innerWidth, innerHeight, devicePixelRatio, Number(!document.hidden)].join('/');
    if (state === previous) return;
    previous = state;
    const sample = ++sequence;
    const url = `/resize-viewport/${page}/${sample}/${state}/${performance.now()}`;
    const send = () => fetch(url, {cache: 'no-store', keepalive: true}).then(response => {
      if (!response.ok) throw new Error('viewport report failed');
    });
    // An unchanged viewport will never trigger another report. Retry a failed
    // beacon once if it still describes the latest state, using the same sample ID.
    send().catch(() => {
      if (sample === sequence) return send();
    }).catch(() => {});
  }
  function watchScale() {
    matchMedia(`(resolution: ${devicePixelRatio}dppx)`).addEventListener('change', () => {
      watchScale();
      report();
    }, {once: true});
  }
  watchScale();
  addEventListener('pageshow', report);
  addEventListener('resize', report);
  document.addEventListener('visibilitychange', report);
})();
</script>
"""


class ViewportHandler(FixtureHandler):
    def do_GET(self):
        path = urlsplit(self.path).path
        if not path.startswith(VIEWPORT_PREFIX):
            return super().do_GET()
        try:
            page, sequence, width, height, scale, visible, page_ms = (
                path.removeprefix(VIEWPORT_PREFIX).split("/")
            )
            sequence, width, height, visible = map(int, (sequence, width, height, visible))
            scale, page_ms = float(scale), float(page_ms)
        except ValueError:
            return self.send_error(400)
        if (page not in PAGES or not 0 < sequence <= 512 or not 0 <= width <= 32768
                or not 0 <= height <= 32768 or not 0.25 <= scale <= 8
                or visible not in (0, 1) or not math.isfinite(page_ms) or page_ms < 0):
            return self.send_error(400)
        with self.server.lock:
            samples = self.server.viewport_samples[page]
            if sequence not in samples:
                samples[sequence] = {
                    "received": time.perf_counter(), "page_ms": page_ms, "sequence": sequence,
                    "size": [width, height], "scale": scale, "visible": bool(visible),
                }
        self.send_response(204)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()


def install_viewport_probe(server):
    server.viewport_samples = {page: {} for page in PAGES}
    server.html = server.html.replace(b"</body>", VIEWPORT_SCRIPT + b"</body>")
    server.RequestHandlerClass = ViewportHandler


def webview_hosts(probe):
    browser, frame = probe.browser, probe.frame
    browser.require_owned(frame)
    child = None
    while child := browser.native.find_child(frame, child, WEBVIEW_HOST_CLASS, None):
        if browser.owns(child):
            yield child, bool(browser.native.visible(child))


def pane_sizes(probe):
    boxes = [probe.title.bounds(child) for child, visible in webview_hosts(probe) if visible]
    if len(boxes) != 2:
        return None
    left, right = sorted(boxes)
    client = wintypes.RECT()
    if not probe.title.client_rect(probe.frame, ctypes.byref(client)):
        raise win_error("GetClientRect for split resize")
    x, y = probe.title.screen_point(0, 0)
    bottom = y + client.bottom
    if (left[2] > right[0] or abs(left[1] - right[1]) > 2 or abs(left[0] - x) > 2
            or abs(right[2] - x - client.right) > 2
            or max(abs(box[3] - bottom) for box in boxes) > 2):
        return None
    sizes = [(r - l, b - t) for l, t, r, b in (left, right)]
    return sizes if all(min(size) > 100 for size in sizes) else None


def latest_viewports(probe, *, after=0):
    sizes = pane_sizes(probe)
    if not sizes:
        return None
    server = probe.smoke.server
    with server.lock:
        samples = [server.viewport_samples[page] for page in PAGES]
        if not all(samples):
            return None
        newest = [entries[max(entries)] for entries in samples]
    for sample, size in zip(newest, sizes):
        if not sample["visible"] or sample["received"] < after or any(
            abs(css * sample["scale"] - physical) > 4 for css, physical in zip(sample["size"], size)
        ):
            return None
    return {"native_sizes": dict(zip(PAGES, sizes)), "viewports": dict(zip(PAGES, newest))}


def check_resize_viewports(probe):
    smoke, browser, frame = probe.smoke, probe.browser, probe.frame
    px = probe.title.px
    start = (1000, 650)
    result = probe.report["split_resize"] = {
        "status": "started", "phases": [],
        "scope": "Viewport resize events and native WebView bounds on a non-input desktop. "
                 "Physical drag and compositor presentation cadence are unverified.",
    }

    def place(size):
        probe.position(width=px(size[0]), height=px(size[1]), flags=SWP_NOMOVE)

    place(start)
    smoke.navigate(frame, "one")
    browser.key(frame, ord("T"), VK_CONTROL)
    smoke.blank_tab(frame)
    smoke.navigate(frame, "two")
    with client_for(smoke, frame) as client:
        split = client.find(client.children(), "Split view", ROLE_PUSH_BUTTON)
        client.invoke(split)
    try:
        baseline = result["baseline"] = smoke.wait(
            "two visible loopback WebView panes", lambda: latest_viewports(probe),
        )
    except SmokeFailure:
        with smoke.server.lock:
            result["baseline_samples"] = {
                page: [samples[sequence] for sequence in sorted(samples)]
                for page, samples in smoke.server.viewport_samples.items()
            }
        try:
            result["baseline_hosts"] = [
                {"visible": visible, "bounds": probe.title.bounds(child)}
                for child, visible in webview_hosts(probe)
            ]
        except (OSError, SmokeFailure) as error:
            result["baseline_hosts_error"] = str(error)
        raise

    def sweep(initial, target, axis, before):
        began = time.perf_counter()
        requests = []
        row = {"axis": axis, "requests": requests, "events": {}}
        result["phases"].append(row)
        for step in range(1, 13):
            size = tuple(a + (b - a) * step // 12 for a, b in zip(initial, target))
            request_at = time.perf_counter()
            requests.append({"at_ms": round((request_at - began) * 1000, 2), "size_dip": size})
            place(size)
            if step != 12:
                time.sleep(0.045)
        row["endpoint"] = smoke.wait(f"both viewports at sizing endpoint {target}",
                                     lambda: latest_viewports(probe, after=request_at))
        stalled_pages = []
        midpoint = (began + request_at) / 2
        with smoke.server.lock:
            for page in PAGES:
                events = [event for event in smoke.server.viewport_samples[page].values()
                          if event["visible"] and began <= event["received"] < request_at]
                events.sort(key=lambda event: event["sequence"])
                row["events"][page] = [
                    {"sequence": event["sequence"], "size": event["size"], "page_ms": event["page_ms"],
                     "received_ms": round((event["received"] - began) * 1000, 2)}
                    for event in events
                ]
                # Allow event coalescing while requiring progress across the drag.
                expected = row["endpoint"]["viewports"][page]["size"]
                prior = before["viewports"][page]["size"]
                intermediate = [event for event in events if all(
                    min(a, b) <= value <= max(a, b) for a, b, value in zip(prior, expected, event["size"])
                ) and event["size"] not in (prior, expected)]
                distinct = {tuple(event["size"]) for event in intermediate}
                times = [event["received"] for event in intermediate]
                if len(distinct) < 4 or not min(times) < midpoint < max(times):
                    stalled_pages.append(page)
        if stalled_pages:
            raise SmokeFailure(f"Missing continuous {axis} viewport progress in {', '.join(stalled_pages)}")
        return row["endpoint"]

    probe.command(WM_ENTERSIZEMOVE)
    try:
        shortened = sweep(start, (1000, 470), "height", baseline)
        sweep((1000, 470), (820, 580), "width_and_height", shortened)
        last_request = time.perf_counter()
        place(start)
    finally:
        probe.command(WM_EXITSIZEMOVE)
    restored = result["restored"] = smoke.wait("both WebView panes restored after drag",
                                               lambda: latest_viewports(probe, after=last_request))
    if restored["native_sizes"] != baseline["native_sizes"] or any(
        restored["viewports"][page]["size"] != baseline["viewports"][page]["size"] for page in PAGES
    ):
        raise SmokeFailure("Split view did not return to its starting viewport dimensions")
    result["status"] = "verified"
