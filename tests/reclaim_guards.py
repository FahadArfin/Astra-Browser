"""Verify the manual memory reclaim shortcut in a disposable Astra instance.

python -B tests/reclaim_guards.py --exe target/release/astra.exe

Pass --muted-clip with a local MP4 test clip long enough to play throughout the
check to compare playing and paused pages with the same finite video source.
"""

import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import json
from pathlib import Path
import sys
from threading import Lock, Thread
import time

from quick_sleep import TaskRows
from tab_memory import cells

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import runner  # noqa: E402


FOREGROUND = "/foreground"
ARTICLE = "/article"
DYNAMIC = "/dynamic"
DRAFT = "/draft"
MEDIA = "/media"
REMOVED = "/removed"
PAUSED_MEDIA = "/paused-media"
CLIP = "/muted-fixture.mp4"
MAX_CLIP_BYTES = 16 * 1024 * 1024
PAGES = (FOREGROUND, ARTICLE, DYNAMIC, DRAFT, MEDIA, REMOVED)
PROTECTED = (DYNAMIC, DRAFT, MEDIA, REMOVED)

# The script-only page keeps its script element. The form and media pages remove
# the setup element so their controls supply separate reasons to stay awake.
DRAFT_HTML = """<form><textarea></textarea></form><script>
const editor = document.querySelector('textarea');
editor.value = 'Unsaved fixture text';
editor.dispatchEvent(new Event('input', {bubbles: true}));
function state() { return editor.value === 'Unsaved fixture text'; }
document.currentScript.remove();
"""
MEDIA_HTML = """<video muted autoplay playsinline></video><script>
const video = document.querySelector('video');
const canvas = document.createElement('canvas');
const ctx = canvas.getContext('2d');
let frame = 0;
function draw() {
  ctx.fillStyle = frame++ % 2 ? '#4060bf' : '#5070bf';
  ctx.fillRect(0, 0, canvas.width, canvas.height);
}
draw();
video.srcObject = canvas.captureStream(5);
video.play().catch(() => {});
setInterval(draw, 150);
function state() { return video.muted && !video.paused ? video.currentTime : 0; }
document.currentScript.remove();
"""
FINITE_MEDIA_HTML = """<video muted playsinline preload="auto"></video><script>
const video = document.querySelector('video');
const pausedFixture = location.pathname === '/paused-media';
fetch('/muted-fixture.mp4').then(response => {
  if (!response.ok) throw new Error('No fixture clip');
  return response.blob();
}).then(blob => {
  video.src = URL.createObjectURL(blob);
  if (!pausedFixture) return video.play();
}).catch(error => console.error(error));
function state() {
  if (!video.muted || video.srcObject !== null || video.mediaKeys || video.seeking
      || !Number.isFinite(video.duration) || video.duration <= 0 || video.ended
      || video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return null;
  return pausedFixture ? video.paused : (video.paused ? null : video.currentTime);
}
"""
SIGNAL = """
let tick = 0;
function signal() {
  navigator.sendBeacon(location.pathname + '/signal', JSON.stringify({
    visit: VISIT, tick: ++tick, visibility: document.visibilityState, state: state()
  }));
}
setInterval(signal, 250);
document.addEventListener('visibilitychange', signal);
</script>
"""


def caption(path, visit):
    return f"Reclaim {path} visit {visit}"


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def respond(self, data, content_type="text/html; charset=utf-8"):
        self.send_response(200 if data else 204)
        self.send_header("Content-Type", content_type)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if data:
            self.wfile.write(data)

    def do_GET(self):
        if self.path == CLIP and self.server.muted_clip:
            return self.respond(self.server.muted_clip, "video/mp4")
        if self.path not in self.server.pages:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.hits[self.path] += 1
            visit = self.server.hits[self.path]
        heading = caption(self.path, visit)
        body = f"<!doctype html><title>{heading}</title><h1>{heading}</h1>"
        script = {
            DYNAMIC: "<script>function state() { return true; }",
            REMOVED: "<script>const draft='draft'; function state() {return draft==='draft';} document.currentScript.remove();",
            DRAFT: DRAFT_HTML,
            MEDIA: MEDIA_HTML,
        }.get(self.path)
        if self.server.muted_clip and self.path in (MEDIA, PAUSED_MEDIA):
            script = FINITE_MEDIA_HTML
        if script:
            body += script + SIGNAL.replace("VISIT", str(visit))
        self.respond(body.encode())

    def do_POST(self):
        page = self.path.removesuffix("/signal")
        size = self.headers.get("Content-Length", "")
        protected = getattr(self.server, "protected", PROTECTED)
        if self.path != page + "/signal" or page not in protected:
            self.send_error(404)
            return
        if not size.isdecimal() or not 1 <= int(size) <= 256:
            self.send_error(400)
            return
        data = json.loads(self.rfile.read(int(size)))
        with self.server.lock:
            data["received_seconds"] = round(
                time.perf_counter() - self.server.started, 4
            )
            signals = self.server.signals[data["visibility"]]
            previous = signals.get(page, {"visit": 0, "tick": 0})
            if (data["visit"], data["tick"]) > (previous["visit"], previous["tick"]):
                signals[page] = data
        self.respond(b"")


def snapshot(server):
    with server.lock:
        return {
            "requests": dict(server.hits),
            **{key: dict(signals) for key, signals in server.signals.items()},
        }


def advanced(path, signal, before, since=0):
    if (
        not signal
        or signal["visit"] != 1
        or signal["tick"] <= before["tick"]
        or signal["received_seconds"] < since
    ):
        return False
    if path == MEDIA:
        current = signal["state"]
        previous = before["state"]
        return type(current) in (int, float) and current > (
            previous if type(previous) in (int, float) else 0
        )
    return signal["state"] is True


def progressed(signals, previous, since=0, *, protected=PROTECTED):
    return all(
        advanced(
            path, signals.get(path), previous.get(path, {"tick": 0, "state": 0}), since
        )
        for path in protected
    )


def task_rows(job, frame, reader, expect):
    api = job.api
    pid = job.process.pid

    def manager():
        matches = []

        @api.callback
        def visit(hwnd, _):
            if (
                api.pid(hwnd) == pid
                and api.get_window(hwnd, 4) == frame  # GW_OWNER
                and api.visible(hwnd)
                and api.title(hwnd) == "Browser Task Manager"
            ):
                matches.append(hwnd)
            return True

        api.enum_windows(visit, 0)
        return matches[0] if len(matches) == 1 else None

    job.key(frame, 0x1B, (0x10,))  # Shift+Escape
    dialog = expect("owned Browser Task Manager", manager)
    try:
        return reader.read(dialog, pid)
    finally:
        if not job.post_owned(dialog, 0x10):  # WM_CLOSE
            raise RuntimeError("Could not close the owned Task Manager")
        expect("Task Manager to close", lambda: not manager())
        # The modal dialog can consume the synthetic Shift release.
        job.key(frame, 0x10)


def check(job, server, reader, report):
    deadline = job.started + (16 if server.muted_clip else 6.5)
    pages = server.pages
    protected = server.protected
    normal = {**dict.fromkeys(pages, "Background"), FOREGROUND: "Foreground"}

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.025)
        if not result:
            raise RuntimeError(
                f"Expected {description}. Fixture state: {snapshot(server)}"
            )
        return result

    frame = expect("an owned Astra window", lambda: job.main_window("Astra"))

    def on_page(path, visit):
        return job.owned_title(frame) == caption(path, visit) + " \u2014 Astra"

    def select(path, visit=1):
        job.key(frame, ord("1") + pages.index(path), (0x11,))  # Ctrl+number
        expect(caption(path, visit), lambda: on_page(path, visit))

    task_manager = report["task_manager"] = {}

    def inspect(phase, expected, article_visit=1):
        rows = task_rows(job, frame, reader, expect)
        task_manager[phase] = rows
        titles = {
            caption(path, article_visit if path == ARTICLE else 1): path
            for path in pages
        }
        if len(rows) != len(titles) or {row["name"] for row in rows} != titles.keys():
            raise RuntimeError(f"Unexpected Task Manager titles at {phase}: {rows!r}")
        activity = {}
        for row in rows:
            path = titles[row["name"]]
            tab = cells(row)
            if tab.get("Address") != f"http://127.0.0.1:{server.server_port}{path}":
                raise RuntimeError(
                    f"Unexpected Task Manager address for {row['name']!r}"
                )
            activity[path] = tab.get("Activity")
        if activity != expected:
            raise RuntimeError(
                f"Expected Task Manager activity {expected!r} at {phase}, got {activity!r}"
            )

    expect("the initial foreground page", lambda: on_page(FOREGROUND, 1))
    for path in pages[1:]:
        select(path)
        if server.muted_clip and path in (MEDIA, PAUSED_MEDIA):
            expect(
                f"{path} ready while visible",
                lambda: advanced(
                    path, snapshot(server)["visible"].get(path), {"tick": 0, "state": 0}
                ),
            )
    select(FOREGROUND)

    initial_requests = dict.fromkeys(pages, 1)

    def initial():
        data = snapshot(server)
        if data["requests"] == initial_requests and progressed(
            data["hidden"], {}, protected=protected
        ):
            return data

    expect("one navigation per fixture and live hidden fixtures", initial)
    inspect("before", normal)
    before = expect("live hidden fixtures before reclaim", initial)
    report["before"] = before
    job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8
    posted = time.perf_counter() - server.started
    report["shortcut_posted_seconds"] = round(posted, 4)

    def after_reclaim():
        data = snapshot(server)
        # Allow the asynchronous reclaim probe to run before selecting a tab.
        if progressed(
            data["hidden"], before["hidden"], since=posted + 0.45, protected=protected
        ):
            if on_page(FOREGROUND, 1):
                return data

    after = expect(
        "hidden scripts, draft and playback to advance after reclaim", after_reclaim
    )
    report["after_shortcut"] = after
    if after["requests"] != initial_requests:
        raise RuntimeError("A fixture navigated before reselection")
    limited = {REMOVED: "Low memory"}
    if server.muted_clip:
        # Same script and finite source. Only the paused player may accept a hint.
        limited[PAUSED_MEDIA] = "Low memory"
    inspect(
        "after_reclaim",
        {**normal, **limited, ARTICLE: "Unloaded", DYNAMIC: "Low memory"},
    )

    select(ARTICLE, 2)
    report["first_article_selection"] = snapshot(server)["requests"]
    expected_requests = {**initial_requests, ARTICLE: 2}
    if report["first_article_selection"] != expected_requests:
        raise RuntimeError("Unexpected navigation during first article restoration")

    hidden_script = snapshot(server)["hidden"][DYNAMIC]
    waking = time.perf_counter() - server.started
    select(DYNAMIC)

    def visible_script():
        signal = snapshot(server)["visible"].get(DYNAMIC)
        if advanced(DYNAMIC, signal, hidden_script, since=waking):
            return signal

    report["script_after_wake"] = expect(
        "the original script running again in view", visible_script
    )

    for path in (DRAFT, MEDIA):
        select(path)
    select(FOREGROUND)
    select(ARTICLE, 2)
    select(FOREGROUND)
    # A foreground row alone would conceal a stale low-memory flag.
    inspect("after_wake_and_hide", {**normal, **limited}, article_visit=2)
    report["final"] = snapshot(server)
    if report["final"]["requests"] != expected_requests:
        raise RuntimeError(
            "Article restored more than once or a protected page reloaded"
        )


def run(exe, report, muted_clip=None):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
            server.muted_clip = muted_clip
            server.pages = (*PAGES, PAUSED_MEDIA) if muted_clip else PAGES
            server.protected = (*PROTECTED, PAUSED_MEDIA) if muted_clip else PROTECTED
            server.lock = Lock()
            server.hits = Counter()
            server.signals = {"visible": {}, "hidden": {}}
            server.started = time.perf_counter()
            urls = [
                f"http://127.0.0.1:{server.server_port}{page}" for page in server.pages
            ]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            try:
                # The Job terminates only this disposable instance and its children.
                # Closing through the frame would prompt about the live draft.
                with (
                    TaskRows() as reader,
                    runner.Job(runner.Windows(), argv, env) as job,
                ):
                    check(job, server, reader, report)
            finally:
                server.shutdown()
                thread.join()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    started = time.perf_counter()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/reclaim-guards"))
    parser.add_argument(
        "--muted-clip", type=Path, help="local MP4 fixture, at most 16 MiB"
    )
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "action": "Ctrl+Shift+F8"}
    try:
        muted_clip = None
        if args.muted_clip:
            with args.muted_clip.open("rb") as stream:
                muted_clip = stream.read(MAX_CLIP_BYTES + 1)
            if not muted_clip or len(muted_clip) > MAX_CLIP_BYTES:
                raise ValueError("The MP4 fixture must be between 1 byte and 16 MiB")
            report["muted_clip"] = {
                "bytes": len(muted_clip),
                "sha256": hashlib.sha256(muted_clip).hexdigest(),
            }
        run(exe, report, muted_clip)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    print(f"Manual reclaim guards passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
