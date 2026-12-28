"""Check a local WebRTC video and data channel across native manual reclaim.

python -B tests/webrtc_local.py --exe target/release/astra.exe --out out/webrtc-local
Add --pause-when-hidden to keep the remote track attached while playback is paused.
"""

import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import secrets
import sys
from threading import Lock, Thread
import time

from reclaim_guards import TaskRows, cells, runner, task_rows


PAGE = """<!doctype html><meta charset=utf-8><title>Astra RTC peers</title>
<video autoplay muted playsinline width=160 height=90></video>
<script>
const pauseWhenHidden = PAUSE_WHEN_HIDDEN;
// A mounted canvas independently vetoes reclaim. Keep the source detached.
const canvas = document.createElement('canvas');
canvas.width = 160;
canvas.height = 90;
const ctx = canvas.getContext('2d');
const video = document.querySelector('video');
let stage = 'setup', failed = false, visibilityChanges = 0;
document.addEventListener('visibilitychange', () => {
    visibilityChanges++;
    if (!pauseWhenHidden) return;
    if (document.hidden) video.pause();
    else video.play().catch(() => { failed = true; });
});

async function report(data) {
    const response = await fetch('sample', {method:'POST', body:JSON.stringify(data)});
    if (!response.ok) throw Error();
}

// Descriptions stay in this page. Neither SDP nor candidate identifiers are reported.
async function signal(sender, receiver, description) {
    const gathered = new Promise(resolve => {
        sender.onicecandidate = event => { if (event.candidate === null) resolve(); };
    });
    await sender.setLocalDescription(description);
    if (sender.iceGatheringState !== 'complete') await gathered;
    await receiver.setRemoteDescription(sender.localDescription);
}

async function run() {
    const a = new RTCPeerConnection({iceServers:[]});
    const b = new RTCPeerConnection({iceServers:[]});
    const stream = canvas.captureStream(10);
    const track = stream.getVideoTracks()[0];
    try {
        a.addTrack(track, stream);
        b.ontrack = event => {
            video.srcObject = new MediaStream([event.track]);
            video.play().catch(() => { failed = true; });
        };
        const channel = a.createDataChannel('astra-local');
        let sent = 0, replies = 0, painted = 0;
        b.ondatachannel = event => {
            const peer = event.channel;
            peer.onmessage = ping => peer.send(ping.data + ':pong');
        };
        channel.onmessage = event => {
            if (event.data === `${sent}:ping:pong` && sent === replies + 1) replies++;
        };

        stage = 'offer';
        await signal(a, b, await a.createOffer());
        stage = 'answer';
        await signal(b, a, await b.createAnswer());
        stage = 'playback';
        const iceServers = a.getConfiguration().iceServers.length + b.getConfiguration().iceServers.length;
        while (!failed) {
            ctx.fillStyle = painted++ % 2 ? '#24aa6c' : '#9c43ba';
            ctx.fillRect(0, 0, canvas.width, canvas.height);
            if (channel.readyState === 'open' && sent === replies) channel.send(`${++sent}:ping`);
            const reportStats = await b.getStats();
            let framesDecoded = 0;
            for (const stats of reportStats.values()) {
                if (stats.type === 'inbound-rtp' && stats.kind === 'video') {
                    framesDecoded += stats.framesDecoded || 0;
                }
            }
            // Loopback responses pace fresh frames and echo checks in a hidden tab.
            const remoteTrackLive = video.srcObject?.getVideoTracks()
                .some(track => track.readyState === 'live') ?? false;
            await report({framesDecoded, replies, iceServers, visibilityChanges,
                hidden:document.hidden, paused:video.paused, remoteTrackLive,
                playing:!video.paused && video.readyState >= 2,
                connected:a.connectionState === 'connected' && b.connectionState === 'connected'});
        }
        throw Error();
    } finally {
        track.stop();
        a.close();
        b.close();
    }
}
run().catch(() => report({error:stage}));
</script>
""".encode()

RTC, CONTROL, FRONT = "rtc", "control", "front"
TITLES = {
    RTC: "Astra RTC peers",
    CONTROL: "Reclaim control",
    FRONT: "Reclaim foreground",
}
COUNTS = ("framesDecoded", "replies", "iceServers", "visibilityChanges")
FLAGS = ("hidden", "paused", "playing", "remoteTrackLive", "connected")


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        page = self.path.removeprefix(self.server.prefix)
        if self.path != self.server.prefix + page or page not in TITLES:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.visits[page] += 1
            visit = self.server.visits[page]
        title = f"{TITLES[page]} {visit}"
        body = (
            self.server.peer_page
            if page == RTC
            else f"<!doctype html><title>{title}</title><h1>{title}</h1>".encode()
        )
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Permissions-Policy", "camera=(), microphone=()")
        self.send_header(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'unsafe-inline'; connect-src 'self'",
        )
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if (
            self.path != self.server.prefix + "sample"
            or self.headers.get("Origin") != self.server.origin
        ):
            self.send_error(403)
            return
        length = self.headers.get("Content-Length", "")
        if not length.isdecimal() or not 1 <= int(length) <= 512:
            self.send_error(400)
            return
        try:
            data = json.loads(self.rfile.read(int(length)))
        except ValueError:
            self.send_error(400)
            return
        with self.server.lock:
            if isinstance(data, dict) and data.get("error") in (
                "setup",
                "offer",
                "answer",
                "playback",
            ):
                self.server.sample = {"error": data["error"]}
            elif (
                isinstance(data, dict)
                and set(data) == set(COUNTS + FLAGS)
                and all(type(data[key]) is int and data[key] >= 0 for key in COUNTS)
                and all(type(data[key]) is bool for key in FLAGS)
            ):
                self.server.sample = {
                    **data,
                    "seconds": round(time.perf_counter() - self.server.started, 4),
                }
            else:
                self.send_error(400)
                return
        time.sleep(0.09)
        try:
            self.send_response(204)
            self.end_headers()
        except (BrokenPipeError, ConnectionResetError):
            # The owned browser can close after it sends the final report.
            pass


def exercise(job, server, reader, report, pause_when_hidden):
    deadline = job.started + 6.5

    def expect(description, predicate):
        result = runner.wait_for(predicate, deadline - time.perf_counter(), 0.025)
        if not result:
            raise RuntimeError(f"Timed out waiting for {description}")
        return result

    frame = expect("the isolated Astra window", lambda: job.main_window("Astra"))

    def title(page, visit=1):
        caption = TITLES[page] if page == RTC else f"{TITLES[page]} {visit}"
        return job.owned_title(frame) == caption + " \u2014 Astra"

    def select(page, visit=1):
        job.key(frame, ord("1") + (RTC, CONTROL, FRONT).index(page), (0x11,))
        expect(TITLES[page], lambda: title(page, visit))

    def progress(previous, visibility_changes, since=0):
        with server.lock:
            sample, visits = server.sample, dict(server.visits)
        report.update(last_sample=sample, visits=visits)
        if "error" in sample:
            raise RuntimeError(f"WebRTC fixture failed during {sample['error']}")
        if visits.get(RTC, 0) > 1:
            raise RuntimeError("The peer document reloaded")
        hidden = visibility_changes % 2 == 1
        paused = hidden and pause_when_hidden
        if (
            sample
            and sample["hidden"] == hidden
            and sample["visibilityChanges"] == visibility_changes
            and sample["paused"] == paused
            and sample["playing"] == (not paused)
            and sample["remoteTrackLive"]
            and sample["connected"]
            and sample["iceServers"] == 0
            and sample["seconds"] >= since
            and sample["replies"] >= previous.get("replies", 0) + 2
            and (
                paused
                or sample["framesDecoded"] >= previous.get("framesDecoded", 0) + 2
            )
        ):
            return sample

    expect("the peer tab in view", lambda: title(RTC))
    report["foreground"] = expect(
        "decoded video and echo replies in view", lambda: progress({}, 0)
    )
    select(CONTROL)
    select(FRONT)
    before = report["before_reclaim"] = expect(
        "a live remote track and echo replies from the hidden peers",
        lambda: title(FRONT) and progress(report["foreground"], 1),
    )
    job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8, job-owned window only.
    posted = report["shortcut_seconds"] = round(time.perf_counter() - server.started, 4)
    after = report["after_reclaim"] = expect(
        "continued peer traffic while the peer tab stays hidden",
        lambda: title(FRONT) and progress(before, 1, posted + 0.45),
    )
    if report["visits"] != {RTC: 1, CONTROL: 1, FRONT: 1}:
        raise RuntimeError("A fixture reloaded before the control tab was selected")
    # A peer can still exchange messages after a low-memory hint. Read native
    # state before restoring either tab to verify reclaim actually vetoed it.
    rows = task_rows(job, frame, reader, expect)
    prefix = server.origin + server.prefix
    expected = {RTC: "Background", CONTROL: "Unloaded", FRONT: "Foreground"}
    details = [cells(row) for row in rows]
    by_address = {row.get("Address"): row.get("Activity") for row in details}
    activity = {page: by_address.get(prefix + page) for page in expected}
    report["activity_after_reclaim"] = activity
    if len(rows) != len(expected) or activity != expected:
        raise RuntimeError(f"Unexpected Task Manager activity: {activity!r}")

    select(CONTROL, visit=2)
    with server.lock:
        report["visits"] = dict(server.visits)
    if report["visits"] != {RTC: 1, CONTROL: 2, FRONT: 1}:
        raise RuntimeError(
            "Unexpected document visits after restoring the quiet control"
        )
    if pause_when_hidden:
        select(RTC)
        report["resumed"] = expect(
            "decoded video and echo replies from the original peers after restore",
            lambda: progress(after, 2),
        )


def run(exe, report, pause_when_hidden):
    with exe.open("rb") as stream:
        report["sha256"] = runner.hashlib_file(stream)
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
            server.origin = f"http://127.0.0.1:{server.server_port}"
            server.prefix = f"/{secrets.token_hex(16)}/"
            server.peer_page = PAGE.replace(
                b"PAUSE_WHEN_HIDDEN", b"true" if pause_when_hidden else b"false"
            )
            server.lock, server.visits, server.sample = Lock(), Counter(), {}
            server.started = time.perf_counter()
            urls = [
                server.origin + server.prefix + page for page in (RTC, CONTROL, FRONT)
            ]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            try:
                with TaskRows() as reader, runner.Job(runner.Windows(), argv, env) as job:
                    exercise(job, server, reader, report, pause_when_hidden)
            finally:
                server.shutdown()
                thread.join()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError("Could not remove the disposable profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/webrtc-local"))
    parser.add_argument("--pause-when-hidden", action="store_true")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    start = time.perf_counter()
    report = {
        "status": "failed",
        "action": "Ctrl+Shift+F8",
        "pause_when_hidden": args.pause_when_hidden,
    }
    try:
        run(args.exe.resolve(strict=True), report, args.pause_when_hidden)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        print(error, file=sys.stderr)
    finally:
        report["seconds"] = round(time.perf_counter() - start, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
