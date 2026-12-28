"""Verify muted AAC and Opus playback in an iframe in a fresh Astra instance.

python -B tests/audio_formats.py --exe target/release/astra.exe --out out/audio/results.json
"""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from queue import Empty, Queue
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from threading import Thread
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import runner  # noqa: E402


TITLE = "Astra embedded audio playback"
MEDIA_TITLE = "Synthetic audio formats"
FORMATS = {
    "aac": (
        "aac.mp4",
        "video/mp4",
        "h264",
        (
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
        ),
    ),
    "opus": (
        "opus.webm",
        "video/webm",
        "vp8",
        (
            "-c:v",
            "libvpx",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-c:a",
            "libopus",
        ),
    ),
}
PAGE = f"""<!doctype html><meta charset=utf-8><title>{TITLE}</title>
<iframe src="players" title="Audio and video playback" allow="autoplay" width="680" height="215"></iframe>
""".encode()
PLAYERS = b"""<!doctype html><meta charset=utf-8>
<video id="aac" width="320" height="180" muted playsinline src="aac.mp4"></video>
<video id="opus" width="320" height="180" muted playsinline src="opus.webm"></video>
<script>
const session = navigator.mediaSession;
if (session) session.metadata = new MediaMetadata({title: "Synthetic audio formats"});
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

async function inspect(video) {
    let frame = null;
    function presented(_, metadata) {
        frame = metadata;
        video.requestVideoFrameCallback(presented);
    }
    function sample() {
        return {
            position: video.currentTime,
            audio_bytes: video.webkitAudioDecodedByteCount ?? null,
            presented_frames: frame?.presentedFrames ?? 0,
            presented_position: frame?.mediaTime ?? null,
            paused: video.paused,
            muted: video.muted,
            ended: video.ended,
            ready_state: video.readyState,
        };
    }
    function report(data) {
        return fetch(`report/${video.id}`, {
            method: "POST", keepalive: true,
            headers: {"Content-Type": "application/json"}, body: JSON.stringify(data),
        });
    }
    let before;
    try {
        video.requestVideoFrameCallback(presented);
        await video.play();
        if (session) session.playbackState = "playing";
        before = sample();
        while (true) {
            await delay(75);
            const after = sample();
            if (video.error || video.ended || (
                after.position - before.position >= 0.35 && after.audio_bytes > 0 &&
                after.presented_frames > before.presented_frames
            )) {
                await report({
                    before, after, error: video.error?.code ?? null,
                    width: video.videoWidth, height: video.videoHeight,
                    duration: video.duration,
                    source: video.currentSrc === video.src ? video.currentSrc.split("/").pop() : null,
                    iframe: window.parent !== window && frameElement?.tagName === "IFRAME",
                    visibility: document.visibilityState,
                    media_session: session ? {title: session.metadata?.title, state: session.playbackState} : null,
                });
                return;
            }
        }
    } catch (error) {
        await report({before, after: sample(), error: video.error?.code ?? error.name});
    }
}
for (const video of document.querySelectorAll("video")) inspect(video);
</script>
"""


def generate(ffmpeg, ffprobe, folder, report):
    clips = {}
    for audio, (name, content_type, video, encoders) in FORMATS.items():
        path = folder / name
        subprocess.run(
            [
                ffmpeg,
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=24:duration=3",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo:d=3",
                "-pix_fmt",
                "yuv420p",
                *encoders,
                str(path),
            ],
            check=True,
            timeout=10,
        )
        streams = json.loads(
            subprocess.check_output(
                [
                    ffprobe,
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,codec_name,width,height,sample_rate",
                    "-of",
                    "json",
                    str(path),
                ],
                timeout=5,
            )
        )["streams"]
        expected = {
            "video": {
                "codec_type": "video",
                "codec_name": video,
                "width": 320,
                "height": 180,
            },
            "audio": {
                "codec_type": "audio",
                "codec_name": audio,
                "sample_rate": "48000",
            },
        }
        if (
            len(streams) != 2
            or {stream["codec_type"]: stream for stream in streams} != expected
        ):
            raise RuntimeError(f"Unexpected streams in {name}: {streams}")
        data = path.read_bytes()
        clips[name] = content_type, data
        report[audio] = {
            "file": name,
            "sha256": hashlib.sha256(data).hexdigest(),
            "bytes": len(data),
            "streams": streams,
        }
    return clips


@contextmanager
def fixture(clips):
    prefix = f"/{secrets.token_hex(16)}/"
    routes = {
        "": ("text/html; charset=utf-8", PAGE),
        "players": ("text/html; charset=utf-8", PLAYERS),
        **clips,
    }
    events = Queue()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            resource = self.path.removeprefix(prefix)
            if not self.path.startswith(prefix) or resource not in routes:
                self.send_error(404)
                return
            content_type, data = routes[resource]
            size = len(data)
            status, start, end = 200, 0, size - 1
            if requested := self.headers.get("Range"):
                match = re.fullmatch(r"bytes=(\d+)-(\d*)", requested)
                if match:
                    start = int(match[1])
                    end = min(end, int(match[2] or end))
                if not match or start > end:
                    self.send_response(416)
                    self.send_header("Content-Range", f"bytes */{size}")
                    self.end_headers()
                    return
                status = 206
            self.send_response(status)
            if status == 206:
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.send_header("Content-Type", content_type)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            try:
                self.wfile.write(data[start : end + 1])
            except ConnectionError:
                pass  # Chromium may cancel a range request after buffering enough data.

        def do_POST(self):
            route = prefix + "report/"
            codec = self.path.removeprefix(route)
            if (
                not self.path.startswith(route)
                or codec not in FORMATS
                or self.headers.get("Origin") != origin
            ):
                self.send_error(403)
                return
            size = self.headers.get("Content-Length", "")
            if (
                not size.isascii()
                or not size.isdigit()
                or len(size) > 4
                or not 0 < int(size) <= 2048
            ):
                self.send_error(400)
                return
            try:
                evidence = json.loads(self.rfile.read(int(size)))
            except ValueError:
                self.send_error(400)
                return
            self.send_response(204)
            self.end_headers()
            events.put((codec, evidence))

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield origin + prefix, server.server_port, events
        finally:
            server.shutdown()
            thread.join()


def verify(codec, evidence):
    if evidence.get("error") is not None:
        raise RuntimeError(f"{codec} reported media error {evidence['error']}")
    before, after = evidence["before"], evidence["after"]
    if not (
        evidence["iframe"] is True
        and evidence["visibility"] == "visible"
        and evidence["source"] == FORMATS[codec][0]
        and (evidence["width"], evidence["height"]) == (320, 180)
        and 2.9 <= evidence["duration"] <= 3.1
        and after["muted"] is True
        and after["paused"] is False
        and after["ended"] is False
        and after["ready_state"] >= 2
        and after["position"] - before["position"] >= 0.35
        and (after["audio_bytes"] or 0) > 0
        and after["presented_frames"] > before["presented_frames"]
        and after["presented_position"] > (before["presented_position"] or 0)
    ):
        raise RuntimeError(
            f"{codec} did not demonstrate decoded audio and progressing iframe video"
        )
    if evidence["media_session"] != {"title": MEDIA_TITLE, "state": "playing"}:
        raise RuntimeError(f"{codec} did not report the iframe's Media Session state")


def run(exe, ffmpeg, ffprobe, timeout, report):
    with exe.open("rb") as stream:
        report["sha256"] = runner.hashlib_file(stream)
    browser = runner.Browser("Astra", exe, report["sha256"])
    runner.verify_profile_policy(browser)
    with tempfile.TemporaryDirectory(prefix="astra-audio-clips-") as folder:
        clips = generate(ffmpeg, ffprobe, Path(folder), report["fixtures"])
    profile = runner.disposable_profile()
    try:
        with fixture(clips) as (url, port, events):
            argv, env = runner.browser_command(browser, profile, [url], "fresh")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server=http://127.0.0.1:{port} "
                "--proxy-bypass-list=127.0.0.1"
            )
            with runner.Job(runner.Windows(), argv, env) as job:
                deadline = job.started + timeout
                while report["playback"].keys() != FORMATS.keys():
                    try:
                        codec, evidence = events.get(
                            timeout=max(0, deadline - time.perf_counter())
                        )
                    except Empty:
                        missing = ", ".join(
                            sorted(FORMATS.keys() - report["playback"].keys())
                        )
                        raise RuntimeError(
                            f"Timed out waiting for iframe playback evidence for {missing}"
                        ) from None
                    report["playback"][codec] = evidence
                frame = job.main_window(browser.name)
                report["astra_frame_verified"] = bool(
                    frame and job.owned_title(frame) == f"{TITLE} — Astra"
                )
                if not report["astra_frame_verified"]:
                    raise RuntimeError(
                        "The job-owned Astra frame did not display the fixture title"
                    )
                for codec, evidence in report["playback"].items():
                    verify(codec, evidence)
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError("Could not remove the disposable Astra profile")


def main():
    started = time.perf_counter()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument(
        "--out", type=Path, required=True, help="JSON result file or output directory"
    )
    parser.add_argument("--ffmpeg", default=shutil.which("ffmpeg"))
    parser.add_argument("--ffprobe", default=shutil.which("ffprobe"))
    parser.add_argument("--timeout", type=float, default=8)
    args = parser.parse_args()
    if (
        sys.platform != "win32"
        or not args.ffmpeg
        or not args.ffprobe
        or not 0 < args.timeout < 60
    ):
        parser.error(
            "Windows, FFmpeg, ffprobe, and a timeout between 0 and 60 seconds are required"
        )
    output = (
        args.out if args.out.suffix.lower() == ".json" else args.out / "results.json"
    )
    output.parent.mkdir(parents=True, exist_ok=True)
    report = {
        "status": "failed",
        "exe": str(args.exe.resolve()),
        "fixtures": {},
        "playback": {},
    }
    try:
        run(
            args.exe.resolve(strict=True),
            args.ffmpeg,
            args.ffprobe,
            args.timeout,
            report,
        )
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        print(f"AAC and Opus playback check failed: {error}", file=sys.stderr)
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if report["status"] == "passed":
        print(f"Embedded AAC and Opus playback verified in {report['seconds']:.2f}s")
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
