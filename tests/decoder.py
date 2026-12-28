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


COLOR_PROBE_IDS = (2, 3)
PLAYBACK_COLOR_PROBE = """(() => {
    const result = {};
    for (const feature of ['dynamic-range', 'video-dynamic-range']) {
        const standard = matchMedia(`(${feature}: standard)`).matches;
        const high = matchMedia(`(${feature}: high)`).matches;
        result[feature] = standard ? (high ? 'high' : 'standard')
                                   : (high ? 'inconsistent' : 'unavailable');
    }
    const video = document.querySelector('video');
    if (typeof VideoFrame !== 'function') {
        result.frame = 'unsupported';
    } else if (!video || video.paused || video.readyState < 2 || document.hidden) {
        result.frame = 'not_playing';
    } else {
        try {
            const frame = new VideoFrame(video);
            try {
                result.frame = {format: frame.format, color: frame.colorSpace.toJSON(),
                                timestamp: frame.timestamp};
            } finally {
                frame.close();
            }
        } catch {
            result.frame = 'unavailable';
        }
    }
    return result;
})()"""


def playback_color_probe(message):
    """Report allowlisted metadata only; never copy pixels or retain the frame."""
    value = message.get("result", {}).get("result", {}).get("value")
    if not isinstance(value, dict):
        return {"display_range": "unavailable", "video_dynamic_range": "unavailable",
                "frame": {"status": "unavailable"}}
    ranges = ("standard", "high", "unavailable", "inconsistent")
    sample = {output: value.get(feature) if value.get(feature) in ranges else "unavailable"
              for output, feature in (("display_range", "dynamic-range"),
                                      ("video_dynamic_range", "video-dynamic-range"))}
    frame = value.get("frame")
    if not isinstance(frame, dict):
        sample["frame"] = {"status": frame if frame in ("unsupported", "not_playing") else "unavailable"}
        return sample
    formats = ("I420", "I420P10", "I420P12", "I422", "I422P10", "I422P12", "I444", "I444P10",
               "I444P12", "NV12", "RGBA", "RGBX", "BGRA", "BGRX")
    allowed = {"primaries": ("bt709", "bt470bg", "smpte170m", "bt2020", "smpte432"),
               "transfer": ("bt709", "smpte170m", "iec61966-2-1", "linear", "pq", "hlg"),
               "matrix": ("rgb", "bt709", "bt470bg", "smpte170m", "bt2020-ncl")}
    color = frame.get("color")
    color = color if isinstance(color, dict) else {}
    timestamp = frame.get("timestamp")
    sample["frame"] = {
        "status": "observed", "format": frame.get("format") if frame.get("format") in formats else None,
        "timestamp_us": timestamp if type(timestamp) is int and 0 <= timestamp <= 60_000_000 else None,
        "color": {**{key: color.get(key) if color.get(key) in values else None for key, values in allowed.items()},
                  "full_range": color.get("fullRange") if type(color.get("fullRange")) is bool else None},
    }
    return sample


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


def track_report(value):
    """Extract Chromium's fixed color enums for a single reported video track."""
    if isinstance(value, str):
        try:
            value = json.loads(value)
        except ValueError:
            return {"status": "unrecognized"}
    if not isinstance(value, list):
        return {"status": "unrecognized"}
    if len(value) != 1:
        return {"status": "no_tracks" if not value else "multiple_tracks"}
    track = value[0]
    if not isinstance(track, dict):
        return {"status": "unrecognized"}
    color = track.get("color space")
    if track.get("codec") != "av1":
        return {"status": "unexpected_codec"}
    if not isinstance(color, dict):
        return {"status": "color_unavailable"}
    allowed = {
        "primaries": ("BT709", "BT2020"),
        "transfer": ("BT709", "SMPTEST2084", "ARIB_STD_B67"),
        "matrix": ("BT709", "BT2020_NCL"),
        "range": ("LIMITED", "FULL"),
    }
    fields = {key: color.get(key) if color.get(key) in values else None for key, values in allowed.items()}
    return {"status": "reported" if all(fields.values()) else "incomplete_color", "color": fields}


def update_player(players, message, tracks=None):
    if message.get("method") != "Media.playerPropertiesChanged":
        return
    params = message["params"]
    # Never write the ID, player URL, logs, arbitrary strings or raw CDP traffic.
    player_id = params["playerId"]
    player = players.setdefault(player_id, {})
    for prop in params["properties"]:
        name = prop.get("name")
        value = prop.get("value")
        if name == "kVideoTracks" and tracks is not None:
            track = track_report(value)
            if player_id in tracks and tracks[player_id] != track:
                tracks[player_id] = {"status": "changed"}
            else:
                tracks[player_id] = track
            continue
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


def texture_evidence(message, markers, selections=None, native_formats=None):
    """Keep only Chromium's fixed decoder output tags, never messages or URLs."""
    if message.get("method") != "Media.playerMessagesLogged":
        return
    for entry in message.get("params", {}).get("messages", []):
        if isinstance(entry, dict) and isinstance(entry.get("message"), str):
            log = entry["message"].strip()
            for prefix in ("D3DVideoDecoder", "D3D11VideoDecoder"):
                if log == f"{prefix} is binding textures":
                    markers.add("direct_texture_binding")
                elif log == f"{prefix} is copying textures":
                    markers.add("texture_copy")
                elif log.startswith(f"{prefix}: Selected "):
                    selected = log.removeprefix(f"{prefix}: Selected ")
                    if selected in ("NV12", "P010LE", "ARGB", "XB30"):
                        markers.add(selected)
                        if selections is not None:
                            selections.append(selected)
                elif native_formats is not None and log.startswith(f"{prefix} producing "):
                    native = log.removeprefix(f"{prefix} producing ")
                    if native in ("NV12", "P010", "P016"):
                        native_formats.append(native)


def measure(job, port, wire, events, counters, result, *, report_track_color=False,
            sample_observer=None):
    wire.send('{"id":1,"method":"Media.enable"}')
    deadline = time.monotonic() + 15
    enabled = False
    players = {}
    tracks = {} if report_track_color else None
    markers = set()
    markers_by_player = {} if report_track_color else None
    selections = {}
    native_formats = {}
    color_samples = {}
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
            if sample_observer is not None and event["event"] == "seeked":
                result["fixture_user_agent"] = event.get("user_agent")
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
            if report_track_color:
                selected["private_ws_processes_sampled"] = sample["private_ws_processes_sampled"]
                # Sample a current frame near the start and midpoint of foreground playback.
                if len(result["samples"]) in (0, 2):
                    wire.send(json.dumps({
                        "id": COLOR_PROBE_IDS[len(result["samples"]) // 2], "method": "Runtime.evaluate",
                        "params": {"expression": PLAYBACK_COLOR_PROBE, "returnByValue": True},
                    }))
            if sample_observer is not None:
                sample_observer(job, counters, selected)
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
        if report_track_color and message.get("id") in COLOR_PROBE_IDS:
            color_samples[message["id"]] = playback_color_probe(message)
        update_player(players, message, tracks)
        if markers_by_player is None:
            texture_evidence(message, markers)
        elif message.get("method") == "Media.playerMessagesLogged":
            player_id = message.get("params", {}).get("playerId")
            if isinstance(player_id, str):
                texture_evidence(message, markers_by_player.setdefault(player_id, set()),
                                 selections.setdefault(player_id, []), native_formats.setdefault(player_id, []))
    require_owned(job, port)
    if not enabled or not begin or not end:
        raise DiagnosticError("Incomplete Media subscription or playback interval")
    result["players"] = list(players.values())
    if report_track_color:
        result["color_samples"] = [color_samples.get(probe_id, playback_color_probe({}))
                                   for probe_id in COLOR_PROBE_IDS]
        if len(players) == 1:
            player_id = next(iter(players))
            result["video_track"] = tracks.get(player_id, {"status": "not_reported"})
            markers = markers_by_player.get(player_id, set())
            result["decoder_format_selections"] = selections.get(player_id, [])
            result["decoder_native_format_reports"] = native_formats.get(player_id, [])
        else:
            result["video_track"] = {"status": "unresolved_player"}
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
    if sample_observer is not None:
        gaps = sorted(end["intervals_ms"])
        result["presentation_interval_p95_ms"] = gaps[int((len(gaps) - 1) * .95)] if gaps else None


def video_engine_activity(samples, counter):
    activity = "unavailable"
    for sample in samples:
        value = sample.get(counter)
        if value is not None:
            if value > 0:
                return "active"
            activity = "idle"
    return activity


def evidence(result):
    media = result["players"]
    fg = result["foreground"]
    height = result["height"]
    activity = {
        "decode": video_engine_activity(result["samples"], "video_decode_percent"),
        "codec": video_engine_activity(result["samples"], "video_codec_percent"),
    }
    checks = {
        "stable_d3d11_platform_decoder": len(media) == 1 and media[0] == {
            "kVideoDecoderName": "D3D11VideoDecoder", "kIsPlatformVideoDecoder": True},
        "frames": (result["visible"] and result["size"] == [height * 16 // 9, height]
                   and fg["wall_seconds"] >= 3.9 and .9 <= fg["speed"] <= 1.1
                   and 0 <= fg["dropped_frames"] < fg["total_frames"]
                   and result["frame_intervals"] > 1),
        "decode_or_codec_activity": "active" in activity.values(),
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
    elif result.get("require_video_decode_counter"):
        checks["decode_only_activity"] = activity["decode"] == "active"
    result["video_engine_activity"] = activity
    result["checks"] = checks
    result["passed"] = all(checks.values())


def diagnose(job, port, url, events, result, *, report_track_color=False,
             sample_observer=None):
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
                measure(job, port, wire, events, counters, result,
                        report_track_color=report_track_color, sample_observer=sample_observer)
    evidence(result)


def trial(api, browser, clip, result, *, report_track_color=False, document=None,
          prepare_window=None, sample_display=None, sample_observer=None):
    with tempfile.TemporaryDirectory(prefix="astra-decoder-") as profile:
        with playback.fixture(clip, "autoplay", document=document) as (url, events):
            port = debug_port()
            argv, env = browser_command(browser, Path(profile), [url], "normal", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            if result.get("mode") == "software-control":
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --disable-accelerated-video-decode"
            if playback.digest(browser.path) != browser.version:
                raise DiagnosticError("Astra executable changed")
            with Job(api, argv, env) as job:
                try:
                    if prepare_window is not None:
                        prepare_window(job)
                    diagnose(job, port, url, events, result,
                             report_track_color=report_track_color, sample_observer=sample_observer)
                    if sample_display is not None:
                        # The fixture continues playing after the measured interval.
                        result["desktop_sample"] = sample_display(job)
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
    parser.add_argument("--require-video-decode-counter", action="store_true",
                        help="Require positive Windows VideoDecode activity for each successful trial")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.runs < 1:
        parser.error("Windows, an Astra --exe and a positive run count are required")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Supply --ffmpeg pointing to FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    browser = Browser("Astra", args.exe.resolve(), playback.digest(args.exe))
    api = Windows()
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": browser.version,
              "require_video_decode_counter": args.require_video_decode_counter,
              "fixtures": {}, "runs": []}
    with tempfile.TemporaryDirectory(prefix="astra-decoder-media-") as tmp:
        clips = {}
        for height in dict.fromkeys(args.heights):
            clips[height], report["fixtures"][height] = playback.generate(
                args.ffmpeg, height, Path(tmp), "autoplay")
        for run in range(1, args.runs + 1):
            for height, clip in clips.items():
                result = {"run": run, "height": height, "passed": False, "samples": [],
                          "require_video_decode_counter": args.require_video_decode_counter}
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
