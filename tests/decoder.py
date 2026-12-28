"""Correlate the Astra fixture's WebView2 Media events, frames and Windows GPU counters."""

import argparse
from datetime import datetime, timezone
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import queue
import re
import socket
import sys
import tempfile
import time

import playback
from counters import WindowsMetrics
from runner import Browser, Job, Windows, browser_command, debug_port, wait_for


class DiagnosticError(RuntimeError):
    """Fixed, safe error text only. Do not serialize remote responses or URLs."""


def require_owned(job, port):
    if not job.api.loopback_listener_owned(port, job.pids()):
        raise DiagnosticError("Listener is not on IPv4 loopback in the disposable job")


def target(job, port, url):
    """Query the job-local directory without proxies, redirects or browser-wide sessions."""
    require_owned(job, port)
    http = HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        http.connect()
        require_owned(job, port)
        http.request("GET", "/json/list")
        response = http.getresponse()
        if response.status != 200:
            raise DiagnosticError("Target discovery failed")
        pages = json.loads(response.read(256 * 1024))
    finally:
        http.close()
    matches = [page for page in pages if page.get("type") == "page" and page.get("url") == url]
    if not matches:
        return None
    page = matches[0]
    token = page.get("id", "")
    endpoint = f"ws://127.0.0.1:{port}/devtools/page/{token}"
    if (len(matches) != 1 or not re.fullmatch(r"[a-zA-Z0-9-]{1,128}", token)
            or page.get("webSocketDebuggerUrl") != endpoint):
        raise DiagnosticError("Ambiguous or unexpected fixture endpoint")
    return endpoint


def update_player(players, message):
    if message.get("method") != "Media.playerPropertiesChanged":
        return
    params = message["params"]
    # Never write the ID, player URL, logs, arbitrary strings or raw CDP traffic.
    player = players.setdefault(params["playerId"], {})
    for prop in params["properties"]:
        name = prop.get("name")
        value = prop.get("value")
        if name == "kVideoDecoderName":
            if value not in ("D3D11VideoDecoder", "D3D12VideoDecoder", "MojoVideoDecoder",
                             "FFmpegVideoDecoder", "VpxVideoDecoder", "Dav1dVideoDecoder",
                             "MediaFoundationVideoDecoder", "GpuVideoDecoder", "VDAVideoDecoder"):
                value = "other" if value else None
        elif name == "kIsPlatformVideoDecoder":
            value = {"true": True, "false": False, True: True, False: False}.get(value)
        else:
            continue
        if name in player and player[name] != value:
            player["changed"] = True
        player[name] = value


def texture_evidence(message, markers):
    """Keep only Chromium's fixed decoder output tags, never messages or URLs."""
    if message.get("method") != "Media.playerMessagesLogged":
        return
    allowed = {
        "D3DVideoDecoder is binding textures": "direct_texture_binding",
        "D3DVideoDecoder is copying textures": "texture_copy",
        "D3DVideoDecoder: Selected NV12": "NV12",
        "D3DVideoDecoder: Selected P010LE": "P010LE",
        "D3DVideoDecoder: Selected ARGB": "ARGB",
        "D3DVideoDecoder: Selected XB30": "XB30",
    }
    for entry in message.get("params", {}).get("messages", []):
        if isinstance(entry, dict) and isinstance(entry.get("message"), str):
            tag = allowed.get(entry["message"].strip())
            if tag:
                markers.add(tag)


def measure(job, port, wire, events, counters, result):
    wire.send('{"id":1,"method":"Media.enable"}')
    deadline = time.monotonic() + 15
    enabled = False
    players = {}
    markers = set()
    begin = end = first_sample = next_sample = cpu_start = None
    while time.monotonic() < deadline:
        try:
            event = events.get_nowait()
        except queue.Empty:
            event = None
        if event:
            if event["event"] == "error":
                raise DiagnosticError("Fixture reported a playback error")
            if event["event"] == "begin":
                begin = event
                cpu_start = job.cpu_seconds()
                first_sample = next_sample = time.monotonic()
            if event["event"] == "foreground":
                end = event
                cpu_end = job.cpu_seconds()
                break
        if next_sample is not None and time.monotonic() >= next_sample:
            require_owned(job, port)
            seconds = time.monotonic() - first_sample
            sample = counters.sample(job.pids())
            selected = {k: sample[k] for k in (
                "process_count", "video_decode_percent", "video_codec_percent", "gpu_percent",
                "private_ws_bytes", "private_commit_bytes", "dedicated_vram_bytes",
                "shared_gpu_memory_bytes", "dedicated_vram_lower_bound_bytes",
                "shared_gpu_memory_lower_bound_bytes")}
            result["samples"].append({"seconds_after_begin": seconds, **selected})
            next_sample = time.monotonic() + 1
        try:
            message = json.loads(wire.recv(timeout=.04))
        except TimeoutError:
            continue
        if message.get("id") == 1:
            if "error" in message:
                raise DiagnosticError("This runtime rejected Media.enable")
            enabled = True
        update_player(players, message)
        texture_evidence(message, markers)
    require_owned(job, port)
    if not enabled or not begin or not end:
        raise DiagnosticError("Incomplete Media subscription or playback interval")
    result["players"] = list(players.values())
    result["decoder_output_tags"] = sorted(markers)
    result["foreground"] = playback.interval(begin, end)
    result["startup_drops"] = begin["dropped"]
    if cpu_start is not None and end["wall_ms"] > begin["wall_ms"]:
        cpu_seconds = max(0, cpu_end - cpu_start)
        duration = (end["wall_ms"] - begin["wall_ms"]) / 1000
        result["cpu_seconds"] = cpu_seconds
        result["system_cpu_percent"] = 100 * cpu_seconds / (duration * (os.cpu_count() or 1))
    result["size"] = [end["width"], end["height"]]
    result["visible"] = begin["visibility"] == end["visibility"] == "visible"
    result["frame_intervals"] = len(end["intervals_ms"])


def evidence(result):
    media = result["players"]
    fg = result["foreground"]
    height = result["height"]
    checks = {
        "stable_d3d11_platform_decoder": len(media) == 1 and media[0] == {
            "kVideoDecoderName": "D3D11VideoDecoder", "kIsPlatformVideoDecoder": True},
        "frames": (result["visible"] and result["size"] == [height * 16 // 9, height]
                   and fg["wall_seconds"] >= 3.9 and .9 <= fg["speed"] <= 1.1
                   and 0 <= fg["dropped_frames"] < fg["total_frames"]
                   and result["frame_intervals"] > 1),
        "decode_or_codec_activity": any(
            (s[k] or 0) > 0 for s in result["samples"]
            for k in ("video_decode_percent", "video_codec_percent")),
    }
    if result.get("mode") == "software-control":
        # Require positive identification. A missing GPU counter does not
        # demonstrate software playback.
        checks = {
            "frames": checks["frames"],
            "stable_software_decoder": len(media) == 1 and media[0] in [
                {"kVideoDecoderName": name, "kIsPlatformVideoDecoder": False}
                for name in ("Dav1dVideoDecoder", "VpxVideoDecoder", "FFmpegVideoDecoder")
            ],
        }
    result["checks"] = checks
    result["passed"] = all(checks.values())


def diagnose(job, port, url, events, result):
    from websockets.sync.client import connect

    if not wait_for(lambda: job.api.loopback_listener_owned(port, job.pids()), 10):
        raise DiagnosticError("No job-owned loopback debugging listener appeared")
    endpoint = wait_for(lambda: target(job, port, url), 5)
    if not endpoint:
        raise DiagnosticError("No page target matched the private fixture URL")
    require_owned(job, port)
    with socket.create_connection(("127.0.0.1", port), timeout=2) as sock:
        require_owned(job, port)
        # The WebSocket reader thread can be idle between Media events.
        # Bound each receive in measure() instead of timing out the transport.
        sock.settimeout(None)
        with connect(endpoint, sock=sock, proxy=None, open_timeout=2, close_timeout=1) as wire:
            require_owned(job, port)
            with WindowsMetrics() as counters:
                measure(job, port, wire, events, counters, result)
    evidence(result)


def trial(api, browser, clip, result):
    with tempfile.TemporaryDirectory(prefix="astra-decoder-") as profile:
        with playback.fixture(clip, "autoplay") as (url, events):
            port = debug_port()
            argv, env = browser_command(browser, Path(profile), [url], "normal", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            if result.get("mode") == "software-control":
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --disable-accelerated-video-decode"
            if playback.digest(browser.path) != browser.version:
                raise DiagnosticError("Astra executable changed")
            with Job(api, argv, env) as job:
                try:
                    diagnose(job, port, url, events, result)
                finally:
                    result["graceful_exit"] = job.graceful_exit("Astra")
                if not result["graceful_exit"]:
                    raise DiagnosticError("Astra did not exit gracefully")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/decoder"))
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--heights", type=int, nargs="+", choices=[1080, 1440, 2160],
                        default=[1080, 1440, 2160])
    parser.add_argument("--runs", type=int, default=1)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.runs < 1:
        parser.error("Windows, an Astra --exe and a positive run count are required")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Supply --ffmpeg pointing to FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    browser = Browser("Astra", args.exe.resolve(), playback.digest(args.exe))
    api = Windows()
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": browser.version,
              "fixtures": {}, "runs": []}
    with tempfile.TemporaryDirectory(prefix="astra-decoder-media-") as tmp:
        clips = {}
        for height in dict.fromkeys(args.heights):
            clips[height], report["fixtures"][height] = playback.generate(
                args.ffmpeg, height, Path(tmp), "autoplay")
        for run in range(1, args.runs + 1):
            for height, clip in clips.items():
                result = {"run": run, "height": height, "passed": False, "samples": []}
                report["runs"].append(result)
                try:
                    trial(api, browser, clip, result)
                except DiagnosticError as error:
                    result.update(passed=False, error=str(error))
                except Exception as error:
                    # Transport and protocol exceptions can contain full URLs.
                    result.update(passed=False, error=type(error).__name__)
                print(run, height, result.get("error") or result.get("checks"), flush=True)
                (args.out / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return int(any(not result["passed"] for result in report["runs"]))


if __name__ == "__main__":
    sys.exit(main())
