"""Measure one synthetic X clip during active scrolling in disposable headless Edge.

Run `python -B tests/x_active.py` with FFmpeg and websockets installed. The clip
is a generated silent MP4 served through CDP. Memory readings are observational.
"""

import argparse
from contextlib import nullcontext
import json
import os

from x_churn import ROOT, SCRIPT, WindowsMetrics, browser_path, document_renderer, headless
from x_seek import FIXTURE, MEDIA_URL, MediaRoute, click, silent_mp4


SCROLL_FIXTURE = """
(() => {
    const article = xSeek.player.closest('article');
    article.style.paddingTop = '0';
    for (const edge of ['beforebegin', 'afterend']) {
        for (let i = 0; i < 24; i++) {
            const row = document.createElement('article');
            row.dataset.testid = 'tweet';
            row.style.minHeight = '136px';
            const text = row.appendChild(document.createElement('p'));
            text.dataset.testid = 'tweetText';
            text.textContent = 'Synthetic timeline post ' + (i + 1);
            article.insertAdjacentElement(edge, row);
        }
    }
    xSeek.video.scrollIntoView({block: 'center'});
    const center = scrollY;
    let events = 0;
    let step = 0;
    let timer;
    addEventListener('scroll', () => ++events, {passive: true});

    function snapshot() {
        const rect = xSeek.video.getBoundingClientRect();
        const quality = xSeek.video.getVideoPlaybackQuality();
        return {...xSeek.snapshot(), clockMs: performance.now(), scrollY, events,
            visible: rect.top >= 0 && rect.bottom <= innerHeight,
            totalFrames: quality.totalVideoFrames, droppedFrames: quality.droppedVideoFrames,
            astraFrames: document[Symbol.for('astra.lightweightX')].frameStats};
    }

    window.xActive = {
        snapshot,
        scroll(region) {
            clearInterval(timer);
            const origin = region === 'visible' ? center : 0;
            timer = setInterval(() => scrollTo(0, origin + 25 * (++step % 5)), 60);
        },
        stop() {
            clearInterval(timer);
            scrollTo(0, center);
        },
    };
})()
"""


def memory(cdp, metrics, renderer_pid):
    processes = cdp.call("SystemInfo.getProcessInfo")["processInfo"]
    if not any(item["id"] == renderer_pid and item["type"] == "renderer" for item in processes):
        raise RuntimeError(f"Document renderer {renderer_pid} disappeared")
    readings = []
    for process in processes:
        pid = process["id"]
        working_set, commit = metrics._process_memory(pid, None) if metrics else (None, None)
        readings.append({
            "pid": pid, "type": process["type"],
            "privateWorkingSetBytes": working_set, "privateCommitBytes": commit,
        })
    if metrics:
        renderer = next(row for row in readings if row["pid"] == renderer_pid)
        if not renderer["privateWorkingSetBytes"] or not renderer["privateCommitBytes"]:
            raise RuntimeError(f"Document renderer memory unavailable: {renderer}")
    totals = {}
    for key in ("privateWorkingSetBytes", "privateCommitBytes"):
        values = [row[key] for row in readings]
        totals[key] = sum(values) if all(value is not None for value in values) else None
    return {"cdpProcessTotals": totals, "cdpProcesses": readings}


def check_playing_scroll(previous, current):
    state = current["video"]
    before = previous["video"]
    if (not state["visible"] or state["offscreen"] or state["paused"] or
            state["seeking"] or state.get("error") or state["currentSrc"] != MEDIA_URL or
            state["seekable"] < 11.9 or state["events"] - before["events"] < 5 or
            state["time"] - before["time"] < 0.4 or state["totalFrames"] <= before["totalFrames"]):
        raise AssertionError(f"Playback did not advance while scrolling: {before} -> {state}")


def verify(executable, media, *, compact_trials):
    counter_context = WindowsMetrics() if os.name == "nt" else nullcontext()
    with counter_context as metrics, headless(executable, compact_trials=compact_trials) as cdp:
        route = MediaRoute(cdp.wire, media)
        cdp.wire = route
        version = cdp.call("Browser.getVersion")["product"]
        targets = cdp.call("Target.getTargets")["targetInfos"]
        page = next(target for target in targets if target["url"] == "about:blank" and target["type"] == "page")
        session = cdp.call("Target.attachToTarget", {"targetId": page["targetId"], "flatten": True})["sessionId"]
        cdp.call("Fetch.enable", {"patterns": [{"urlPattern": "*"}]}, session)

        def evaluate(expression):
            return cdp.evaluate(session, expression)

        def sample(expression="xActive.snapshot()"):
            return {"video": evaluate(expression), **memory(cdp, metrics, renderer_pid)}

        def scroll_sample(region):
            evaluate(f"xActive.scroll({json.dumps(region)})")
            return sample("new Promise(resolve => setTimeout(() => resolve(xActive.snapshot()), 1100))")

        evaluate(f"{FIXTURE}({json.dumps(MEDIA_URL)})")
        script = (ROOT / SCRIPT).read_text(encoding="utf-8")
        evaluate(script)
        evaluate(SCROLL_FIXTURE)
        renderer_pid = document_renderer(cdp, session, "astra-x-active")
        evaluate("""xSeek.until(s => !s.offscreen && s.paused && s.buffered >= 11.9 &&
            s.seekable >= 11.9, 'Loaded fixture')""")
        samples = {"ready": sample()}

        click(cdp, session, "#mp4-player [data-testid=playButton]")
        evaluate("xSeek.until(s => !s.paused && s.time > 0.15, 'Manual playback')")
        evaluate("document[Symbol.for('astra.lightweightX')].setSmart(true)")
        samples["playing"] = sample()
        samples["stationaryPlayback"] = sample(
            "new Promise(resolve => setTimeout(() => resolve(xActive.snapshot()), 1000))"
        )
        samples["visibleScroll"] = scroll_sample("visible")
        check_playing_scroll(samples["stationaryPlayback"], samples["visibleScroll"])
        samples["offscreenScroll"] = scroll_sample("offscreen")
        offscreen = samples["offscreenScroll"]["video"]
        if (not offscreen["offscreen"] or not offscreen["paused"] or offscreen.get("error") or
                offscreen["currentSrc"] != MEDIA_URL or offscreen["buffered"] < 11.9 or
                offscreen["seekable"] < 11.9 or offscreen["time"] < samples["visibleScroll"]["video"]["time"]):
            raise AssertionError(f"Offscreen pause lost the manual clip: {offscreen}")

        evaluate("xActive.stop()")
        click(cdp, session, "#mp4-player [data-testid=playButton]")
        evaluate("xSeek.until(s => !s.paused && !s.offscreen, 'Manual playback after return')")
        samples["returnPlayback"] = sample()
        samples["returnScroll"] = scroll_sample("visible")
        check_playing_scroll(samples["returnPlayback"], samples["returnScroll"])

        evaluate("xActive.stop()")
        click(cdp, session, "#mp4-player [data-testid=seekButton]")
        evaluate("""xSeek.until(s => s.paused && !s.seeking && Math.abs(s.time - 7) < 0.05 &&
            s.ready >= 2 && s.buffered >= 11.9, 'Post-scroll manual seek')""")
        samples["afterSeek"] = sample()
        if samples["afterSeek"]["video"]["clicks"] != [True, True, True]:
            raise AssertionError(f"Expected three trusted fixture clicks: {samples['afterSeek']['video']}")
        click(cdp, session, "#mp4-player [data-testid=playButton]")
        evaluate("xSeek.until(s => !s.paused && s.time > 7.4, 'Playback after seek')")
        samples["resumed"] = sample()
        return {"browser": version, "documentRendererPid": renderer_pid, "compactTrials": compact_trials,
                "smartAutoplayActive": evaluate("document[Symbol.for('astra.lightweightX')].smart"),
                "mediaRequests": route.requests, "samples": samples}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", help="Path to an Edge or Chromium executable")
    parser.add_argument("--ffmpeg", default="ffmpeg", help="Path to FFmpeg with libx264")
    parser.add_argument("--compact-trials", action="store_true", help="Request both experimental cache and code policies")
    options = parser.parse_args()
    print(json.dumps(verify(browser_path(options.browser), silent_mp4(options.ffmpeg),
                            compact_trials=options.compact_trials), indent=2))


if __name__ == "__main__":
    main()
