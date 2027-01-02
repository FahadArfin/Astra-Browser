"""Check X video buffer eviction and manual seeking in disposable headless Edge.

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
            <article data-testid="tweet" style="padding-top: 3000px">
                <div data-testid="videoPlayer">
                    <video width="160" height="90" muted preload="auto"
                        poster="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='160' height='90'/%3E">
                    </video>
                    <button data-testid="playButton">Play</button>
                    <button id="seek">Seek to seven seconds</button>
                </div>
            </article>
        </main>`;
    const video = document.querySelector('video');
    const play = document.querySelector('button');
    const seek = document.querySelector('#seek');
    const clicks = [];
    play.addEventListener('click', event => {
        clicks.push(event.isTrusted);
        video.play().catch(error => { window.playError = error.message; });
    });
    seek.addEventListener('click', event => {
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
        error: video.error?.message || window.playError,
        clicks,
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
    window.xSeek = {snapshot, until};
    scrollTo(0, 3000);
    video.src = url;
    video.load();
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


def verify(executable, media, fragmented):
    with headless(executable) as cdp:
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
        click(cdp, session, "[data-testid=playButton]")
        evaluate("xSeek.until(s => !s.paused && s.time > 0 && s.seekable >= 11.9, 'Manual playback')")
        click(cdp, session, "#seek")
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
        # X can also own the bytes via MediaSource. Exercise the actual blob
        # attachment and SourceBuffer without resetting or replacing either.
        evaluate("""(data => {
            const v = document.querySelector('video').cloneNode(false);
            const source = new MediaSource();
            const url = URL.createObjectURL(source);
            source.addEventListener('sourceopen', () => {
                const b = source.addSourceBuffer('video/mp4; codecs="avc1.42C01E"');
                b.addEventListener('updateend', () => source.endOfStream(), {once:true});
                b.appendBuffer(Uint8Array.from(atob(data), c => c.charCodeAt(0)));
            }, {once:true});
            v.src = url;
            document.querySelector('article').append(v);
            window.stream = {v, source, url};
        })(""" + json.dumps(base64.b64encode(fragmented).decode()) + ")")
        evaluate("xSeek.until(() => stream.v.readyState >= 2 && stream.source.readyState === 'ended', 'MSE load')")
        evaluate("scrollTo(0, 0)")
        evaluate("new Promise(resolve => setTimeout(resolve, 1600))")
        if not evaluate("""stream.v.currentSrc === stream.url && stream.v.buffered.end(0) >= 11.9 &&
                stream.v.getBoundingClientRect().top > innerHeight + 320"""):
            raise AssertionError("Site-managed media lost its offscreen buffer")
        evaluate("scrollTo(0, 3000); stream.v.currentTime = 7")
        evaluate("xSeek.until(() => !stream.v.seeking && stream.v.currentTime === 7 && stream.v.readyState >= 2, 'MSE seek')")
        return {"browser": version, "mseSeek": 7, "mediaRequests": route.requests, "counts": counters, "initial": initial,
                "evicted": evicted, "afterManualSeekAndScroll": returned}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", help="Path to an Edge or Chromium executable")
    parser.add_argument("--ffmpeg", default="ffmpeg", help="Path to FFmpeg with libx264")
    options = parser.parse_args()
    print(json.dumps(verify(browser_path(options.browser), silent_mp4(options.ffmpeg),
                            silent_mp4(options.ffmpeg, fragmented=True)), indent=2))


if __name__ == "__main__":
    main()
