"""Check X video buffer admission, eviction and seeking in disposable headless Edge.

Run `python tests/x_seek.py` with FFmpeg and websockets installed. The page is
synthetic and DevTools serves its generated silent MP4 without network access.
"""

import argparse
import base64
import json
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import time

from x_churn import ROOT, SCRIPT, browser_path, headless


MEDIA_URL = "https://video.twimg.com/ext_tw_video/100/pu/vid/160x90/fixture.mp4"
FIXTURE = """
(url => {
    document.body.innerHTML = `
        <main style="min-height: 4500px">
            <article data-testid="tweet" style="padding-top: 3000px"></article>
        </main>`;
    const article = document.querySelector('article');
    const createOriginalObjectURL = URL.createObjectURL.bind(URL);
    const earlySource = new MediaSource();
    const earlyUrl = createOriginalObjectURL(earlySource);

    function makePlayer(id, sourceState = () => ({})) {
        const player = document.createElement('div');
        player.id = id;
        player.dataset.testid = 'videoPlayer';
        player.innerHTML = `
            <video width="160" height="90" muted preload="auto"
                poster="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='160' height='90'/%3E">
            </video>
            <button data-testid="playButton">Play</button>
            <button data-testid="seekButton">Seek to seven seconds</button>`;
        const video = player.querySelector('video');
        const clicks = [];
        let playError;
        player.querySelector('[data-testid=playButton]').addEventListener('click', event => {
            clicks.push(event.isTrusted);
            video.play().catch(error => { playError = error.message; });
        });
        player.querySelector('[data-testid=seekButton]').addEventListener('click', event => {
            clicks.push(event.isTrusted);
            video.pause();
            video.currentTime = 7;
        });
        const snapshot = () => ({
            src: video.getAttribute('src'), currentSrc: video.currentSrc,
            ready: video.readyState, paused: video.paused, muted: video.muted, seeking: video.seeking,
            time: video.currentTime, duration: Number.isFinite(video.duration) ? video.duration : null,
            buffered: video.buffered.length ? video.buffered.end(video.buffered.length - 1) : 0,
            seekable: video.seekable.length ? video.seekable.end(video.seekable.length - 1) : 0,
            offscreen: video.getBoundingClientRect().top > 2 * innerHeight,
            error: video.error?.message || playError,
            clicks,
            ...sourceState(),
        });
        async function until(condition, label) {
            const deadline = performance.now() + 6000;
            do {
                const state = snapshot();
                if (state.error) throw Error(label + ': ' + state.error);
                if (condition(state)) return state;
                await new Promise(resolve => setTimeout(resolve, 40));
            } while (performance.now() < deadline);
            throw Error(label + ': ' + JSON.stringify(snapshot()));
        }
        return {player, video, snapshot, until};
    }

    function mountStream(data, precreated) {
        const source = precreated ? earlySource : new MediaSource();
        const url = precreated ? earlyUrl : URL.createObjectURL(source);
        const stats = document[Symbol.for('astra.lightweightX')];
        let sourceOpens = 0;
        const stream = makePlayer('mse-player', () => ({
            url, sourceOpens, sourceReady: source.readyState, held: stats.held, resumed: stats.resumed,
        }));
        source.addEventListener('sourceopen', () => {
            if (++sourceOpens !== 1) return;
            const buffer = source.addSourceBuffer('video/mp4; codecs="avc1.42C01E"');
            buffer.addEventListener('updateend', () => source.endOfStream(), {once: true});
            buffer.appendBuffer(Uint8Array.from(atob(data), c => c.charCodeAt(0)));
        });
        if (precreated) {
            article.append(stream.player);
            stream.video.src = url;
            stream.video.load();
        } else {
            stream.video.src = url;
            article.append(stream.player);
        }
        return stream;
    }

    const clip = makePlayer('mp4-player');
    article.append(clip.player);
    window.xSeek = {...clip, mountStream};
    scrollTo(0, 3000);
    clip.video.src = url;
    clip.video.load();
})
"""


def silent_mp4(ffmpeg, fragmented=False):
    with TemporaryDirectory(prefix="astra-x-seek-media-") as directory:
        path = Path(directory) / "fixture.mp4"
        subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=black:s=160x90:r=10:d=12", "-an", "-c:v", "libx264",
            "-g", "10", "-pix_fmt", "yuv420p", "-profile:v", "baseline", "-level", "3.0",
            "-movflags", "frag_keyframe+empty_moov+default_base_moof" if fragmented else "+faststart", str(path),
        ], check=True)
        return path.read_bytes()


class MediaRoute:
    """Handle intercepted browser events while the shared CDP client waits for replies."""

    def __init__(self, wire, media):
        self.wire = wire
        self.media = media
        self.sequence = 1_000_000
        self.requests = 0

    def send(self, message):
        self.wire.send(message)

    def recv(self, timeout):
        deadline = time.monotonic() + timeout
        while True:
            message = self.wire.recv(timeout=max(0, deadline - time.monotonic()))
            event = json.loads(message)
            if event.get("method") == "Fetch.requestPaused":
                self.respond(event)
            elif event.get("id", 0) <= 1_000_000:
                return message
            elif "error" in event:
                raise RuntimeError(event["error"])

    def respond(self, event):
        self.sequence += 1
        params = event["params"]
        reply = {"id": self.sequence, "sessionId": event["sessionId"]}
        request = params["request"]
        response = {"requestId": params["requestId"]}
        if request["url"] != MEDIA_URL:
            reply["method"] = "Fetch.failRequest"
            response["errorReason"] = "BlockedByClient"
        else:
            reply["method"] = "Fetch.fulfillRequest"
            self.requests += 1
            start, stop = 0, len(self.media)
            headers = {name.lower(): value for name, value in request["headers"].items()}
            response_headers = {"Content-Type": "video/mp4", "Accept-Ranges": "bytes",
                                "Cache-Control": "no-store", "Access-Control-Allow-Origin": "*"}
            status = 200
            if "range" in headers:
                match = re.fullmatch(r"bytes=(\d+)-(\d*)", headers["range"])
                if not match:
                    raise RuntimeError(f"Unsupported fixture range {headers['range']}")
                start = int(match[1])
                if match[2]:
                    stop = min(int(match[2]) + 1, stop)
                status = 206
                response_headers["Content-Range"] = f"bytes {start}-{stop - 1}/{len(self.media)}"
            body = self.media[start:stop]
            response_headers["Content-Length"] = str(len(body))
            response.update(responseCode=status, body=base64.b64encode(body).decode("ascii"),
                            responseHeaders=[{"name": name, "value": value}
                                             for name, value in response_headers.items()])
        self.send(json.dumps({**reply, "params": response}))


def click(cdp, session, selector):
    point = cdp.evaluate(session, f"""(() => {{
        const bounds = document.querySelector({json.dumps(selector)}).getBoundingClientRect();
        return {{ x: bounds.x + bounds.width / 2, y: bounds.y + bounds.height / 2 }};
    }})()""")
    for event in ("mousePressed", "mouseReleased"):
        cdp.call("Input.dispatchMouseEvent", {
            "type": event, **point, "button": "left", "clickCount": 1,
        }, session)


def verify_mse(cdp, session, data, *, precreated, previous_resumes):
    def evaluate(expression):
        return cdp.evaluate(session, expression)

    label = "Precreated MediaSource" if precreated else "Tracked MediaSource"
    evaluate(f"window.stream = xSeek.mountStream({data}, {json.dumps(precreated)})")
    deferred = evaluate("new Promise(resolve => setTimeout(() => resolve(stream.snapshot()), 350))")
    if (deferred["sourceOpens"] or deferred["sourceReady"] != "closed" or deferred["ready"] or
            deferred["buffered"] or deferred["seekable"] or deferred["clicks"] or deferred.get("error") or
            not deferred["paused"] or not deferred["muted"] or deferred["offscreen"] or
            deferred["held"] != 1 or deferred["resumed"] != previous_resumes):
        raise AssertionError(f"{label} attached or loaded before manual playback: {deferred}")

    click(cdp, session, "#mse-player [data-testid=playButton]")
    expected_resumes = previous_resumes + 1
    evaluate(f"""stream.until(s => !s.paused && s.time > 0 && s.sourceOpens === 1 &&
        s.sourceReady === 'ended' && s.src === s.url && s.currentSrc === s.url &&
        s.buffered >= 11.9 && s.seekable >= 11.9 && s.held === 0 && s.resumed === {expected_resumes},
        '{label} manual playback')""")
    click(cdp, session, "#mse-player [data-testid=seekButton]")
    evaluate(f"""stream.until(s => s.paused && !s.seeking && Math.abs(s.time - 7) < 0.05 &&
        s.ready >= 2 && s.buffered >= 11.9, '{label} manual seek')""")

    evaluate("scrollTo(0, 0)")
    offscreen = evaluate("new Promise(resolve => setTimeout(() => resolve(stream.snapshot()), 1600))")
    evaluate("scrollTo(0, 3000)")
    returned = evaluate("stream.snapshot()")
    for state in (offscreen, returned):
        if (state["src"] != state["url"] or state["currentSrc"] != state["url"] or
                state["sourceOpens"] != 1 or state["sourceReady"] != "ended" or
                state["ready"] < 2 or state["buffered"] < 11.9 or state["seekable"] < 11.9 or
                not state["paused"] or state["seeking"] or abs(state["time"] - 7) >= 0.05 or
                state["clicks"] != [True, True] or state.get("error") or
                state["held"] != 0 or state["resumed"] != expected_resumes):
            raise AssertionError(f"{label} lost manual playback or seek during scrolling: {state}")
    if not offscreen["offscreen"] or returned["offscreen"]:
        raise AssertionError(f"{label} did not leave and return to the viewport")
    evaluate("stream.player.remove()")
    return deferred, returned


def verify_smart(cdp, session, data):
    def evaluate(expression):
        return cdp.evaluate(session, expression)

    evaluate("xSeek.player.remove(); scrollTo(0, 0)")
    script = (ROOT / SCRIPT).read_text(encoding="utf-8")
    evaluate("(() => {const astraSmartAutoplay = true; " + script + "})()")
    evaluate(f"""(() => {{
        const bytes = {data};
        window.first = xSeek.mountStream(bytes, false);
        window.second = xSeek.mountStream(bytes, false);
        first.player.id = 'first';
        second.player.id = 'second';
        second.player.style.marginTop = '1200px';
        first.video.addEventListener('click', () => first.video.pause());
    }})()""")
    evaluate("new Promise(r => setTimeout(r, 260))")
    if not evaluate("first.snapshot().held === 2 && !first.snapshot().sourceOpens && !second.snapshot().sourceOpens"):
        raise AssertionError("Offscreen smart previews must stay deferred")
    evaluate("scrollBy(0, first.video.getBoundingClientRect().top - innerHeight + 45)")
    evaluate("new Promise(r => setTimeout(r, 280))")
    if not evaluate("Math.abs(innerHeight - first.video.getBoundingClientRect().top - 45) < 2 && !first.snapshot().sourceOpens"):
        raise AssertionError("Half-visible previews must remain deferred")
    evaluate("first.video.scrollIntoView({block:'center'})")
    evaluate("new Promise(r => {let n = 0; const id = setInterval(() => {scrollBy(0, 3); if (++n === 5) {clearInterval(id); r()}}, 55)})")
    evaluate("new Promise(r => setTimeout(r, 225))")
    if evaluate("first.snapshot().sourceOpens"):
        raise AssertionError("Scrolling opened a transient preview")
    evaluate("first.until(s => s.time > 0 && s.muted && !s.paused && !second.snapshot().sourceOpens, 'First preview')")
    if not evaluate("""new Promise(resolve => {
        let n = 0, active = false;
        const id = setInterval(() => {
            scrollBy(0, 3);
            active ||= document[Symbol.for('astra.lightweightX')].activePreview;
            if (++n === 15) { clearInterval(id); resolve(active); }
        }, 55);
    })"""):
        raise AssertionError("No presented Smart Autoplay frames while scrolling")
    evaluate("scrollBy(0, first.video.getBoundingClientRect().top - innerHeight + 45)")
    evaluate("new Promise(r => setTimeout(r, 300))")
    if not evaluate("!first.video.paused && first.snapshot().sourceOpens === 1"):
        raise AssertionError("Half-visible preview interrupted")
    evaluate("second.video.scrollIntoView({block:'center'})")
    evaluate("second.until(s => s.time > 0 && s.muted && !s.paused && first.video.paused, 'Handoff')")
    evaluate("first.video.scrollIntoView({block:'center'})")
    evaluate("first.until(s => !s.paused && s.time > 0 && s.sourceOpens === 1 && second.video.paused, 'Resume')")
    evaluate("first.video.currentTime = 7")
    evaluate("first.until(s => !s.seeking && s.time >= 6.95 && s.sourceOpens === 1, 'Seek after handoff')")
    evaluate("first.video.currentTime = 1")
    evaluate("first.until(s => !s.seeking && s.time >= .95 && s.time < 3 && s.sourceOpens === 1, 'Rewind after handoff')")
    click(cdp, session, "#first video")
    evaluate("new Promise(r => setTimeout(r, 300))")
    if not evaluate("first.video.paused && second.video.paused"):
        raise AssertionError("Smart preview overrode a manual pause")
    evaluate("document[Symbol.for('astra.lightweightX')].setSmart(false)")
    evaluate("second.video.scrollIntoView({block:'center'})")
    evaluate("new Promise(r => setTimeout(r, 300))")
    if not evaluate("second.video.paused"):
        raise AssertionError("Maximum Savings unexpectedly started a preview")


def verify_cold_admission(cdp, session, data):
    def evaluate(expression):
        return cdp.evaluate(session, expression)

    evaluate(f"""(() => {{
        first.player.remove();
        second.player.remove();
        scrollTo(0, 0);
        window.fastScroll = xSeek.mountStream({data}, false);
        window.following = xSeek.mountStream({data}, false);
        following.player.id = 'following';
        following.player.hidden = true;
        document[Symbol.for('astra.lightweightX')].setSmart(true);
    }})()""")
    deferred = evaluate("""new Promise(resolve => {
        const box = fastScroll.video.getBoundingClientRect();
        const center = scrollY + box.top - (innerHeight - box.height) / 2;
        const offsets = [1.8, 1.2, 0.6, 0];
        const id = setInterval(() => {
            scrollTo(0, center - offsets.shift() * innerHeight);
            if (offsets.length) return;
            clearInterval(id);
            setTimeout(() => {
                const box = fastScroll.video.getBoundingClientRect();
                resolve({fullyVisible: box.top >= 0 && box.bottom <= innerHeight,
                    ...fastScroll.snapshot()});
            }, 480);
        }, 60);
    })""")
    if not deferred["fullyVisible"] or deferred["sourceOpens"] or deferred["buffered"]:
        raise AssertionError(f"Rapid scrolling attached a cold preview during the short stop: {deferred}")

    evaluate("""(async () => {
        await fastScroll.until(s => s.sourceOpens === 1 && !s.paused, 'Settled cold preview');
        fastScroll.player.hidden = true;
        following.player.hidden = false;
    })()""")
    paced = evaluate("new Promise(resolve => setTimeout(() => resolve(following.snapshot()), 470))")
    if paced["sourceOpens"] or paced["buffered"]:
        raise AssertionError(f"A consecutive cold preview attached without spacing: {paced}")
    click(cdp, session, "#following [data-testid=playButton]")
    played = evaluate("""following.until(s => s.sourceOpens === 1 && !s.paused && s.time > 0 &&
        s.buffered >= 11.9 && s.clicks[0], 'Manual play during cold preview spacing')""")
    if not evaluate("fastScroll.snapshot().sourceOpens === 1 && fastScroll.snapshot().buffered >= 11.9"):
        raise AssertionError("Cold preview spacing reset the earlier source or buffer")
    return {"rapidScrollSourceOpens": deferred["sourceOpens"],
            "pacedSourceOpens": paced["sourceOpens"], "manualSourceOpens": played["sourceOpens"]}


def verify(executable, media, fragmented, *, compact_trials=False):
    with headless(executable, compact_trials=compact_trials) as cdp:
        route = MediaRoute(cdp.wire, media)
        cdp.wire = route
        version = cdp.call("Browser.getVersion")["product"]
        targets = cdp.call("Target.getTargets")["targetInfos"]
        page = next(target for target in targets if target["url"] == "about:blank" and target["type"] == "page")
        session = cdp.call("Target.attachToTarget", {"targetId": page["targetId"], "flatten": True})["sessionId"]
        cdp.call("Fetch.enable", {"patterns": [{"urlPattern": "*"}]}, session)

        def evaluate(expression):
            return cdp.evaluate(session, expression)

        evaluate(f"{FIXTURE}({json.dumps(MEDIA_URL)})")
        initial = evaluate("""xSeek.until(s => !s.offscreen && s.src === s.currentSrc && s.paused && s.muted &&
            s.time === 0 && s.duration === 12 && s.buffered >= 11.9 && s.seekable >= 11.9,
            'Initial seekable fixture')""")
        evaluate((ROOT / SCRIPT).read_text(encoding="utf-8"))
        visible = evaluate("new Promise(resolve => setTimeout(() => resolve(xSeek.snapshot()), 1500))")
        if visible["src"] != MEDIA_URL or visible["buffered"] < 11.9:
            raise AssertionError(f"The visible video lost its source or buffer: {visible}")

        evaluate("scrollTo(0, 0)")
        evicted = evaluate("""xSeek.until(s => s.offscreen && s.src === s.currentSrc &&
            s.ready === 0 && s.buffered === 0 && s.seekable === 0,
            'Offscreen video releases its buffer with the source intact')""")
        if evicted["src"] != MEDIA_URL:
            raise AssertionError(f"The reset changed the source: {evicted}")

        # load() synchronously clears ranges before the media pipeline settles.
        settled = evaluate("new Promise(resolve => setTimeout(() => resolve(xSeek.snapshot()), 350))")
        if settled["buffered"] or settled["ready"] or not settled["offscreen"]:
            raise AssertionError(f"The offscreen buffer refilled: {settled}")
        evaluate("scrollTo(0, 3000)")
        back = evaluate("new Promise(resolve => setTimeout(() => resolve(xSeek.snapshot()), 150))")
        if back["src"] != MEDIA_URL or not back["paused"] or back["time"] != 0 or back["offscreen"]:
            raise AssertionError(f"The returned video must wait for playback: {back}")
        click(cdp, session, "#mp4-player [data-testid=playButton]")
        evaluate("xSeek.until(s => !s.paused && s.time > 0 && s.seekable >= 11.9, 'Manual playback')")
        click(cdp, session, "#mp4-player [data-testid=seekButton]")
        seek = evaluate("""xSeek.until(s => s.paused && !s.seeking && Math.abs(s.time - 7) < 0.05 &&
            s.ready >= 2 && s.buffered >= 11.9, 'Manual seek')""")
        if seek["clicks"] != [True, True]:
            raise AssertionError(f"Expected two trusted DevTools clicks: {seek}")

        evaluate("scrollTo(0, 0)")
        offscreen = evaluate("new Promise(resolve => setTimeout(() => resolve(xSeek.snapshot()), 1600))")
        evaluate("scrollTo(0, 3000)")
        returned = evaluate("xSeek.snapshot()")
        for state in (offscreen, returned):
            if (state["src"] != MEDIA_URL or state["buffered"] < 11.9 or
                    not state["paused"] or abs(state["time"] - 7) >= 0.05):
                raise AssertionError(f"Manual seek or buffer was lost during scrolling: {state}")
        if not offscreen["offscreen"] or returned["offscreen"]:
            raise AssertionError("The manual video did not leave and return to the viewport")
        counters = evaluate("""(() => {
            const {deferred, released} = document[Symbol.for('astra.lightweightX')];
            return {deferred, released};
        })()""")
        if counters != {"deferred": 1, "released": 1}:
            raise AssertionError(f"Expected exactly one deferred player and one release: {counters}")
        data = json.dumps(base64.b64encode(fragmented).decode("ascii"))
        deferred, mse_returned = verify_mse(cdp, session, data, precreated=False, previous_resumes=0)
        early_deferred, early_returned = verify_mse(cdp, session, data, precreated=True, previous_resumes=1)
        verify_smart(cdp, session, data)
        cold_admission = verify_cold_admission(cdp, session, data)
        return {"browser": version, "mseSeek": mse_returned["time"], "mediaRequests": route.requests,
                "coldAdmission": cold_admission,
                "counts": counters, "initial": initial, "evicted": evicted,
                "afterManualSeekAndScroll": returned, "mseBeforeClick": deferred,
                "mseAfterManualSeekAndScroll": mse_returned, "precreatedMseBeforeClick": early_deferred,
                "precreatedMseAfterManualSeekAndScroll": early_returned}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", help="Path to an Edge or Chromium executable")
    parser.add_argument("--ffmpeg", default="ffmpeg", help="Path to FFmpeg with libx264")
    parser.add_argument("--compact-trials", action="store_true", help="Request both experimental cache and code policies")
    options = parser.parse_args()
    print(json.dumps(verify(browser_path(options.browser), silent_mp4(options.ffmpeg),
                            silent_mp4(options.ffmpeg, fragmented=True), compact_trials=options.compact_trials), indent=2))


if __name__ == "__main__":
    main()
