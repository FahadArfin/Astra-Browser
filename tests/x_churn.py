"""Compare X media handling in a headless Chromium renderer with no network media.

Run from a development checkout with `websockets>=15,<17` installed:
    python tests/x_churn.py --baseline 06e62a1
"""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
import time

from websockets.exceptions import ConnectionClosed
from websockets.sync.client import connect


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = "crates/engine/src/lightweight_x.js"
ROWS = 48

FIXTURE = """
(() => {
    const feed = document.body.appendChild(document.createElement('main'));
    const detached = {rows: [], photos: [], videos: []};
    const marker = new MessageChannel();
    let resume;
    let serial = 0;
    marker.port1.onmessage = () => resume();
    const nextTask = () => new Promise(resolve => {
        resume = resolve;
        marker.port2.postMessage(null);
    });

    function element(tag, testid, parent) {
        const node = document.createElement(tag);
        if (testid) node.dataset.testid = testid;
        if (parent) parent.append(node);
        return node;
    }

    function post(withVideo) {
        const row = element('article', 'tweet');
        element('p', 'tweetText', row).textContent = 'Synthetic timeline post ' + ++serial;
        element('img', null, element('div', 'tweetPhoto', row));
        if (withVideo) {
            const player = element('div', 'videoPlayer', row);
            player.innerHTML = '<button data-testid="playButton">Play</button>' +
                '<video muted preload="auto" autoplay></video>';
        }
        return row;
    }

    function recordDepartures() {
        for (const index of [0, 24, 46]) {
            const row = feed.children[index];
            if (!row) continue;
            detached.rows.push(new WeakRef(row));
            detached.photos.push(new WeakRef(row.querySelector('img')));
            detached.videos.push(new WeakRef(row.querySelector('video')));
        }
    }

    async function churn(turns, rows, record) {
        const start = performance.now();
        for (let turn = 0; turn < turns; turn++) {
            if (record) recordDepartures();
            const batch = document.createDocumentFragment();
            for (let index = 0; index < rows; index++) batch.append(post(index % 2 === 0));
            feed.replaceChildren(batch);
            await nextTask();
        }
        return Math.round(performance.now() - start);
    }

    function coverage() {
        const videos = [...feed.querySelectorAll('video')];
        return {
            rows: feed.childElementCount,
            videos: videos.length,
            unloadedVideos: videos.filter(video => !video.currentSrc &&
                video.readyState === HTMLMediaElement.HAVE_NOTHING).length,
            managedVideos: videos.filter(video => video.preload === 'none' && !video.autoplay).length,
            lazyPhotos: feed.querySelectorAll('img[loading="lazy"]').length,
        };
    }

    async function drain() {
        recordDepartures();
        feed.replaceChildren();
        await nextTask();
    }

    function retention() {
        return Object.fromEntries(Object.entries(detached).map(([kind, refs]) => [
            kind, {sampled: refs.length, retained: refs.filter(ref => ref.deref()?.isConnected === false).length},
        ]));
    }

    async function denseBurst() {
        const unrelated = document.createElement('aside');
        for (let index = 0; index < 4300; index++) unrelated.append(document.createElement('i'));
        document.body.prepend(unrelated);
        await nextTask();
        for (let index = 0; index < 72; index++) feed.append(post(true));
        // The mutation observer runs before the next task's media events.
        await Promise.resolve();
        return coverage();
    }

    window.xChurn = {churn, coverage, drain, retention, denseBurst, nextTask};
})()
"""


def browser_path(explicit):
    if explicit:
        return explicit
    for command in ("msedge", "chromium", "google-chrome"):
        executable = shutil.which(command)
        if executable:
            return executable
    for variable in ("ProgramFiles(x86)", "ProgramFiles"):
        if directory := os.environ.get(variable):
            executable = Path(directory) / "Microsoft/Edge/Application/msedge.exe"
            if executable.is_file():
                return str(executable)
    raise SystemExit("Set --browser to the Edge or Chromium executable.")


class CDP:
    def __init__(self, wire):
        self.wire = wire
        self.sequence = 0

    def call(self, method, params=None, session=None):
        self.sequence += 1
        request = {"id": self.sequence, "method": method, "params": params or {}}
        if session:
            request["sessionId"] = session
        self.wire.send(json.dumps(request))
        deadline = time.monotonic() + 20
        while True:
            reply = json.loads(self.wire.recv(timeout=max(0, deadline - time.monotonic())))
            if reply.get("id") != self.sequence:
                continue
            if "error" in reply:
                raise RuntimeError(f"{method}: {reply['error']}")
            return reply["result"]

    def evaluate(self, session, expression):
        reply = self.call("Runtime.evaluate", {
            "expression": expression, "returnByValue": True, "awaitPromise": True,
        }, session)
        if "exceptionDetails" in reply:
            raise RuntimeError(reply["result"].get("description", reply["exceptionDetails"]["text"]))
        return reply["result"].get("value")


def endpoint(profile, process):
    port_file = profile / "DevToolsActivePort"
    deadline = time.monotonic() + 12
    while process.poll() is None and time.monotonic() < deadline:
        try:
            lines = port_file.read_text(encoding="ascii").splitlines()
        except FileNotFoundError:
            lines = []
        if len(lines) == 2 and lines[0].isdigit() and re.fullmatch(r"/devtools/browser/[a-f0-9-]+", lines[1]):
            return f"ws://127.0.0.1:{lines[0]}{lines[1]}"
        time.sleep(0.05)
    raise RuntimeError("The disposable headless browser did not open a DevTools endpoint.")


@contextmanager
def headless(executable, *, js_flags=None):
    with TemporaryDirectory(prefix="astra-x-churn-") as directory:
        profile = Path(directory) / "profile"
        command = [
            executable, "--headless=new", "--remote-debugging-port=0",
            f"--user-data-dir={profile}", "--no-first-run", "--no-default-browser-check",
            "--disable-background-networking", "--disable-sync", "--disable-extensions",
            "--no-proxy-server", "about:blank",
        ]
        if js_flags:
            command.insert(1, "--js-flags=" + js_flags)
        with subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as process:
            try:
                with connect(endpoint(profile, process), proxy=None, open_timeout=3, close_timeout=1) as wire:
                    cdp = CDP(wire)
                    try:
                        yield cdp
                    finally:
                        try:
                            cdp.call("Browser.close")
                        except ConnectionClosed:
                            pass
            finally:
                try:
                    process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    process.wait(timeout=4)


def snapshot(cdp, session):
    for _ in range(3):
        cdp.evaluate(session, "xChurn.nextTask()")
        cdp.call("HeapProfiler.collectGarbage", session=session)
    heap = cdp.call("Runtime.getHeapUsage", session=session)
    return {
        "jsHeapBytes": int(heap["usedSize"]),
        "embedderHeapBytes": int(heap["embedderHeapUsedSize"]),
        "dom": cdp.call("Memory.getDOMCounters", session=session),
    }


def measure(executable, script, turns):
    with headless(executable) as cdp:
        version = cdp.call("Browser.getVersion")["product"]
        targets = cdp.call("Target.getTargets")["targetInfos"]
        page = next(target for target in targets if target["url"] == "about:blank" and target["type"] == "page")
        session = cdp.call("Target.attachToTarget", {"targetId": page["targetId"], "flatten": True})["sessionId"]
        def evaluate(expression):
            return cdp.evaluate(session, expression)

        evaluate(FIXTURE)
        if script:
            evaluate(script)
        evaluate(f"xChurn.churn(12, {ROWS}, false)")
        live_start = snapshot(cdp, session)
        churn_ms = evaluate(f"xChurn.churn({turns}, {ROWS}, true)")
        live_end = snapshot(cdp, session)
        coverage = evaluate("xChurn.coverage()")
        evaluate("xChurn.drain()")
        emptied = snapshot(cdp, session)
        retained = evaluate("xChurn.retention()")
        detached_trees = cdp.call("DOM.getDetachedDomNodes", session=session)["detachedNodes"]
        burst = evaluate("xChurn.denseBurst()")
        return {
            "browser": version, "churnMs": churn_ms, "liveStart": live_start,
            "liveEnd": live_end, "liveGrowth": {
                "jsHeapBytes": live_end["jsHeapBytes"] - live_start["jsHeapBytes"],
                "domNodes": live_end["dom"]["nodes"] - live_start["dom"]["nodes"],
            },
            "liveCoverage": coverage, "drained": emptied, "detachedProbe": retained,
            "detachedDomTrees": len(detached_trees), "denseBurstCoverage": burst,
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", help="Path to a Chromium or Edge executable")
    parser.add_argument("--baseline", default="06e62a1", help="Git revision for the baseline script")
    parser.add_argument("--turns", default=96, type=int, help="Number of 48-row timeline replacements")
    options = parser.parse_args()
    if options.turns < 1:
        parser.error("--turns must be at least 1")
    executable = browser_path(options.browser)
    revision = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", f"{options.baseline}^{{commit}}"],
        cwd=ROOT, encoding="utf-8",
    ).strip()
    baseline = subprocess.check_output(
        ["git", "show", f"{revision}:{SCRIPT}"], cwd=ROOT, encoding="utf-8",
    )
    report = {"turns": options.turns, "rowsPerTurn": ROWS, "baseline": revision, "runs": {}}
    for label, script in (("control", None), ("baseline", baseline),
                          ("current", (ROOT / SCRIPT).read_text(encoding="utf-8"))):
        report["runs"][label] = measure(executable, script, options.turns)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
