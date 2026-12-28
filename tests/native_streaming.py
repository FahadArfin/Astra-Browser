"""Sample isolated WebRust2 jobs on the same public video, one at a time.

    python -B tests/native_streaming.py --exe path/to/webrust2-gecko.exe ^
        --exe path/to/webrust2-mse.exe --out out/native-youtube ^
        --url https://www.youtube.com/watch?v=8aGhZQkoFbQ

Use one or both executables. Only run trusted local builds. Each receives a new
report path, a minimal environment and a private non-input desktop. Gecko owns
its separate Firefox profile. Servo requires a visible player on the requested page. Both probes reject
known blocking overlays, but cannot identify every ad or guarantee content identity.
Use --firefox-diagnostics to record observed Gecko process exit codes.
Use --d3d11-convert to request the optional Servo conversion sink and
--require-d3d11-decode to require sustained decoder buffers during playback.
Use --angle-direct or --angle-copy to verify direct or copied ANGLE sampling. Use
--optimize-heap with --lightweight --startup-gc for the post-collection heap experiment.
Use --video-timing to sample D3D11 sink cadence, native frame publication and
first-lock timing in the standalone Servo player. Use matching routes and
playback dimensions when comparing runs. These timings are upstream of display.
For a GC comparison, use the same Servo executable, URL and options in both
arms, including --lightweight --compact-js --no-startup-gc. Add one
--compact-gc mode only to the experimental arm. Use separate output
directories and compare verified runs with matching playback dimensions
and decoder paths. Compare private working set, private commit, CPU and
frame delivery. The requested mode is recorded in the run report.
--memory takes three Windows memory maps and one Servo heap snapshot. The collection
can perturb playback and is deliberately omitted from regular benchmarks.
"""

import argparse
from contextlib import nullcontext
import json
import os
from pathlib import Path
import re
import sys
import time

from isolated_desktop import run_on_desktop
from site_efficiency import WindowsMetrics, public_url, runner
from native_streaming_support.firefox_diagnostics import FirefoxDiagnostics
from native_streaming_support.metrics import sample, summarize
from native_streaming_support.memory_map import capture_memory_map
from native_streaming_support.playback import Probe, SUSTAINED_BUFFER_OUTPUT, heap_optimization_observed
from native_streaming_support.provenance import Provenance
from native_streaming_support.shutdown import close_job


GECKO = "webrust2-gecko.exe"
SERVO = "webrust2-mse.exe"
DEADLINE = 40


def video_url(value):
    public_url(value)
    if not re.fullmatch(
        r"https://www\.(?:youtube\.com/watch\?v=[\w-]{11}|twitch\.tv/\w{1,25})",
        value, re.ASCII,
    ):
        raise argparse.ArgumentTypeError("use a public www.youtube.com watch URL or www.twitch.tv channel")
    return value


def environment(profile):
    # Shell known folders expand %USERPROFILE% regardless of a separate
    # LOCALAPPDATA override. Make both views point at this disposable tree.
    for name in ("temp", "home/AppData/Local", "home/AppData/Roaming"):
        (profile / name).mkdir(parents=True)
    root = Path(os.environ["SystemRoot"])
    return {
        **{key: os.environ[key] for key in (
            "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData",
            "ALLUSERSPROFILE", "CommonProgramFiles", "OS", "COMSPEC",
            "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS",
        ) if key in os.environ},
        "SystemRoot": str(root), "SystemDrive": root.drive, "WINDIR": str(root),
        "PATH": os.pathsep.join(map(str, (root / "System32", root))),
        "TEMP": str(profile / "temp"), "TMP": str(profile / "temp"),
        "APPDATA": str(profile / "home/AppData/Roaming"), "LOCALAPPDATA": str(profile / "home/AppData/Local"),
        "USERPROFILE": str(profile / "home"),
    }


def observe(job, counters, probe, report, diagnostics=None):
    provenance = Provenance()
    samples = report["samples"] = []
    next_sample = job.started
    try:
        while time.perf_counter() < job.started + DEADLINE:
            probe.read(job.started)
            if diagnostics is not None:
                diagnostics.observe()
            if job.api.wait_handle(job.process.process, 0) == 0:
                return
            # Closing a successfully finished host tears down its module list.
            # Collect through the final active sample, then await normal exit.
            if probe.ended and not probe.gecko:
                job.api.wait_handle(job.process.process, 1500)
                return
            if time.perf_counter() >= next_sample:
                row = sample(job, counters, provenance, samples[-1] if samples else None)
                if row is None:
                    return
                samples.append(row)
                if report.get("memory_requested"):
                    for threshold, key in ((2, "startup_map"), (8, "memory_map"), (13, "late_map")):
                        if key not in report and row["elapsed_seconds"] >= threshold:
                            report[key] = capture_memory_map(job)
                            break
                next_sample = job.started + row["elapsed_seconds"] + 1
            time.sleep(min(0.05, max(0, next_sample - time.perf_counter())))
        report["timeout"] = True
    finally:
        report["provenance"] = provenance.report()
        try:
            if diagnostics is not None:
                diagnostics.observe()
        finally:
            try:
                report["shutdown"] = close_job(job)
            finally:
                if diagnostics is not None:
                    diagnostics.observe(during_close=True)
                    report["firefox_diagnostics"] = diagnostics.report()


def run(exe, url, desktop, report, firefox_diagnostics=False, lightweight=False):
    profile = runner.disposable_profile()
    try:
        angle_direct = report.get("angle_direct_requested", False)
        angle_copy = report.get("angle_copy_requested", False)
        optimize_heap = report.get("optimize_heap_requested", False)
        probe = Probe(
            profile / "playback.jsonl", report["executable"] == GECKO, angle_direct=angle_direct,
            video_timing=report.get("video_timing_requested", False),
        )
        argv = [str(exe), "--probe", "--muted", "--report", str(probe.path), url]
        if lightweight and not probe.gecko:
            argv.insert(1, "--lightweight")
            report["lightweight"] = True
        if report.get("memory_requested") and not probe.gecko:
            argv.insert(1, "--memory")
        if not probe.gecko and (compact_gc := report.get("compact_gc_requested")) is not None:
            argv[-1:-1] = ["--compact-gc", compact_gc]
        child_environment = environment(profile)
        if probe.video_timing:
            child_environment["WEBRUST2_D3D11_VIDEO_TIMING"] = "1"
        if report.get("video_repaint_requested") is not None and not probe.gecko:
            child_environment["WEBRUST2_D3D11_VIDEO_REPAINT"] = (
                "1" if report["video_repaint_requested"] else "0"
            )
        if report.get("video_paint_cadence_requested") is not None and not probe.gecko:
            child_environment["WEBRUST2_D3D11_VIDEO_PAINT_CADENCE"] = (
                "1" if report["video_paint_cadence_requested"] else "0"
            )
        if report.get("discard_history_documents") is not None and not probe.gecko:
            child_environment["WEBRUST2_DISCARD_HISTORY"] = (
                "1" if report["discard_history_documents"] else "0"
            )
        if report.get("compact_cache") is not None and not probe.gecko:
            child_environment["WEBRUST2_COMPACT_CACHE"] = "1" if report["compact_cache"] else "0"
        if report.get("compact_media_cache") is not None and not probe.gecko:
            child_environment["WEBRUST2_COMPACT_MEDIA_CACHE"] = (
                "1" if report["compact_media_cache"] else "0"
            )
        if report.get("startup_gc") is not None and not probe.gecko:
            child_environment["WEBRUST2_STARTUP_GC"] = "1" if report["startup_gc"] else "0"
        if report.get("stream_uncached") is not None and not probe.gecko:
            child_environment["WEBRUST2_STREAM_UNCACHED"] = "1" if report["stream_uncached"] else "0"
        if report.get("compact_js") is not None and not probe.gecko:
            child_environment["WEBRUST2_COMPACT_JS"] = "1" if report["compact_js"] else "0"
        if report.get("all_plugins") and not probe.gecko:
            child_environment["WEBRUST2_ALL_PLUGINS"] = "1"
        if (report.get("d3d11_interop_requested") or angle_direct or angle_copy) and not probe.gecko:
            child_environment["WEBRUST2_D3D11_INTEROP"] = "1"
        elif not probe.gecko and (report.get("cpu_handoff") or report.get("d3d11_convert_requested")):
            child_environment["WEBRUST2_D3D11_INTEROP"] = "0"
        if report.get("d3d11_convert_requested") and not probe.gecko:
            child_environment["WEBRUST2_D3D11_CONVERT"] = "1"
        if (angle_direct or angle_copy) and not probe.gecko:
            child_environment["WEBRUST2_ANGLE_DIRECT"] = "1" if angle_direct else "0"
        if report.get("angle_converter") is not None and not probe.gecko:
            child_environment["WEBRUST2_ANGLE_CONVERTER_SHARE"] = "1" if report["angle_converter"] else "0"
        if optimize_heap and not probe.gecko:
            child_environment["WEBRUST2_OPTIMIZE_HEAP"] = "1"
        with WindowsMetrics() as counters, runner.Job(
            runner.Windows(), argv, child_environment, desktop=desktop,
        ) as job:
            report["host_pid"] = job.process.pid
            collector = FirefoxDiagnostics(job) if firefox_diagnostics and probe.gecko else nullcontext()
            with collector as diagnostics:
                observe(job, counters, probe, report, diagnostics)
        probe.read(job.started, final=True)
        report["probe_complete"] = bool(probe.rows) if probe.gecko else probe.ended
        report["probe_errors"] = probe.errors
        if not probe.gecko:
            report["configuration"] = probe.configuration
        if report.get("memory_requested") and not probe.gecko:
            report["servo_memory"] = probe.memory or {"status": "unavailable"}
        if not probe.gecko and (optimize_heap or probe.heap_optimization is not None):
            report["heap_optimization"] = probe.heap_optimization or {"status": "not_observed"}
        report["playback"] = probe.result()
    finally:
        report["temporary_directory_removed"] = runner.remove_profile(profile)


def assess(report, require_d3d11_decode=False):
    provenance = report["provenance"]
    images = {p["pid"]: p["image"] for p in provenance["processes"]}
    expected_window = "firefox.exe" if report["executable"] == GECKO else SERVO
    window_pids = {pid for pid, image in images.items() if image == expected_window}
    report["resources"] = summarize(report["samples"], report["playback"], window_pids)
    coverage = report["resources"]["coverage"]
    checks = {
        "expected_host": images.get(report["host_pid"]) == report["executable"],
        "expected_window": any(window_pids.intersection(row["window_pids"]) for row in report["samples"]),
        "no_known_chromium_in_sampled_job": bool(images) and not (
            provenance["forbidden"] or provenance["unverified"]
        ),
        "playback": report["playback"]["status"] == "video_progress_observed",
        "probe_complete": report["probe_complete"] and not report["probe_errors"],
        "resource_coverage": all(coverage[k] == 3 for k in (
            "cpu_percent", "private_ws_bytes", "private_commit_bytes", "gpu_percent",
        )),
        "clean_exit": report["shutdown"]["graceful_exit"] and not report["timeout"],
        "temporary_directory_removed": report["temporary_directory_removed"],
    }
    if report.get("discard_history_documents") is not None:
        checks["discard_history_documents_setting"] = (
            report.get("configuration", {}).get("discardHistoryDocuments")
            is report["discard_history_documents"]
        )
    if report.get("compact_cache") is not None:
        checks["compact_cache_setting"] = (
            report.get("configuration", {}).get("compactCache") is report["compact_cache"]
        )
    if report.get("compact_media_cache") is not None:
        checks["compact_media_cache_setting"] = (
            report.get("configuration", {}).get("compactMediaCache") is report["compact_media_cache"]
        )
    if report.get("video_repaint_requested") is not None:
        checks["video_repaint_setting"] = (
            report.get("configuration", {}).get("videoRepaint") is report["video_repaint_requested"]
        )
    if report.get("video_paint_cadence_requested") is not None:
        checks["video_paint_cadence_setting"] = (
            report.get("configuration", {}).get("videoPaintCadence")
            is report["video_paint_cadence_requested"]
        )
    if report.get("video_timing_requested"):
        checks["video_timing"] = report["playback"]["native_video_timing"]["status"] == "observed"
    if report.get("startup_gc") is not None:
        checks["startup_gc_setting"] = (
            report.get("configuration", {}).get("startupGc") is report["startup_gc"]
        )
        if report.get("memory_requested"):
            runtimes = (report.get("servo_memory") or {}).get("js_runtime_summary") or {}
            counts = [row.get("startup_gc_count") for row in runtimes.values()]
            checks["startup_gc_observed"] = (
                bool(counts) and None not in counts and bool(sum(counts)) == report["startup_gc"]
            )
    if report.get("stream_uncached") is not None:
        checks["response_streaming_setting"] = (
            report.get("configuration", {}).get("streamUncached") is report["stream_uncached"]
        )
    if require_d3d11_decode and report["executable"] == SERVO:
        checks["d3d11_decode"] = (
            report["playback"]["native_d3d11"]["decode"]["status"] == SUSTAINED_BUFFER_OUTPUT
        )
    if report.get("d3d11_interop_requested") and report["executable"] == SERVO:
        native = report["playback"]["native_d3d11"]
        checks["d3d11_interop"] = native["gpu_path"]["status"] == SUSTAINED_BUFFER_OUTPUT
    for route in ("angle_direct", "angle_copy"):
        if report.get(route + "_requested"):
            native = report["playback"]["native_d3d11"]
            checks[route] = (
                report.get("configuration", {}).get("angleBuild") is True
                and native.get(route, {}).get("status") == SUSTAINED_BUFFER_OUTPUT
                and native["gpu_path"]["status"] == SUSTAINED_BUFFER_OUTPUT
            )
    if report.get("angle_converter") is not None:
        playback = report["playback"]
        converter = playback["native_d3d11"].get("angle_converter_texture", {})
        if report["angle_converter"]:
            checks["angle_converter"] = converter.get("status") == SUSTAINED_BUFFER_OUTPUT
        else:
            frames = [s.get("native_buffers", {}) for s in playback["samples"]]
            checks["angle_owned"] = (
                len(frames) >= 2 and all(f.get("angleConverterTextureUnlocks") == 0 for f in frames)
                and all(b.get("producerCopies", 0) > a.get("producerCopies", 0)
                        for a, b in zip(frames, frames[1:]))
            )
    if report.get("optimize_heap_requested"):
        checks["heap_optimization"] = (
            report.get("startup_gc") is True
            and heap_optimization_observed(report.get("heap_optimization", {}))
        )
    if (mode := report.get("compact_gc_requested")) is not None:
        checks["compact_gc_mode"] = report.get("configuration", {}).get("compactGc") == mode
    requested_js = True if report.get("compact_gc_requested") else report.get("compact_js")
    if requested_js is not None:
        checks["compact_js"] = report.get("configuration", {}).get("compactJs") is requested_js
    report["checks"] = checks
    report["status"] = "verified" if all(checks.values()) else "inconclusive"


def session(exe, url, firefox_diagnostics=False, lightweight=False,
            d3d11_convert=False, require_d3d11_decode=False, memory=False, interop=False,
            compact_js=None, all_plugins=False, cpu_handoff=False, stream_uncached=None, startup_gc=None,
            compact_cache=None, angle_direct=False, optimize_heap=False, angle_copy=False,
            compact_media_cache=None, angle_converter=None, compact_gc=None,
            discard_history_documents=None, video_repaint=None, video_paint_cadence=None,
            video_timing=False):
    executable = exe.name.lower()
    report = {
        "started_utc": runner.timestamp(), "executable": executable,
        "timeout": False, "status": "incomplete",
        "memory_requested": memory,
        "compact_cache": compact_cache if executable == SERVO else None,
        "compact_media_cache": compact_media_cache if executable == SERVO else None,
        "startup_gc": startup_gc if lightweight and executable == SERVO else None,
        "stream_uncached": stream_uncached if executable == SERVO else None,
        "compact_js": compact_js if lightweight and executable == SERVO else None,
        "cpu_handoff": cpu_handoff and executable == SERVO,
        "all_plugins": all_plugins and lightweight and executable == SERVO,
        "d3d11_interop_requested": interop and executable == SERVO,
        "d3d11_convert_requested": (d3d11_convert or angle_direct or angle_copy) and executable == SERVO,
    }
    if video_repaint is not None and executable == SERVO:
        report["video_repaint_requested"] = video_repaint
    if video_paint_cadence is not None and executable == SERVO:
        report["video_paint_cadence_requested"] = video_paint_cadence
    if video_timing and executable == SERVO:
        report["video_timing_requested"] = True
    if compact_gc is not None and executable == SERVO:
        report["compact_gc_requested"] = compact_gc
    if discard_history_documents is not None and executable == SERVO:
        report["discard_history_documents"] = discard_history_documents
    if angle_direct and executable == SERVO:
        report["angle_direct_requested"] = True
        report["angle_converter"] = angle_converter
    if angle_copy and executable == SERVO:
        report["angle_copy_requested"] = True
    if optimize_heap and executable == SERVO:
        report["optimize_heap_requested"] = True
    try:
        with exe.open("rb") as binary:
            report["sha256"] = runner.hashlib_file(binary)
        run_on_desktop(lambda desktop: run(exe, url, desktop, report, firefox_diagnostics, lightweight))
        assess(report, require_d3d11_decode)
    except Exception as error:
        # No paths, raw telemetry, titles or site-controlled text in diagnostics.
        report["error_type"] = type(error).__name__
        trace = error.__traceback__
        while trace and trace.tb_next:
            trace = trace.tb_next
        if trace:
            report["error_line"] = trace.tb_lineno
            report["error_module"] = Path(trace.tb_frame.f_code.co_filename).stem
        report["winerror"] = getattr(error, "winerror", None)
    return report


def compare(runs):
    """Describe paired observations only. Servo cannot establish content identity."""
    if any(run["status"] != "verified" for run in runs):
        return {"status": "incomplete_evidence"}
    gecko, servo = sorted(runs, key=lambda run: run["executable"])
    if any(gecko["playback"][key] != servo["playback"][key] for key in ("width", "height")):
        return {"status": "different_video_dimensions"}
    left, right = (run["resources"]["median"] for run in (gecko, servo))
    return {
        "status": "same_dimensions_content_unverified",
        "servo_minus_gecko": {
            key: right[key] - left[key] for key in left if None not in (left[key], right[key])
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, action="append", required=True)
    parser.add_argument("--url", type=video_url, required=True)
    parser.add_argument("--out", type=Path, required=True, help="new local evidence directory")
    parser.add_argument(
        "--firefox-diagnostics", action="store_true",
        help="record the exit statuses of observed Firefox and crash reporting processes",
    )
    parser.add_argument("--cpu-handoff", action="store_true", help="disable native texture handoff without disabling GPU decode")
    js = parser.add_mutually_exclusive_group()
    js.add_argument("--compact-js", action="store_true", default=None, help="request baseline JS and WebAssembly")
    js.add_argument("--full-jit", action="store_false", dest="compact_js", help="enable optimizing JS and WebAssembly compilers")
    parser.add_argument("--discard-history-documents", action=argparse.BooleanOptionalAction, default=None,
                        help="compare reloading inactive history entries in the Servo player")
    parser.add_argument("--compact-cache", action=argparse.BooleanOptionalAction, default=None,
                        help="require bounded HTTP cache admission or its full-cache control")
    parser.add_argument("--angle-converter", action=argparse.BooleanOptionalAction, default=None,
                        help="require direct converter textures or the owned D3D11 bridge on --angle-direct")
    parser.add_argument("--compact-media-cache", action=argparse.BooleanOptionalAction, default=None,
                        help="compare skipping encoded media replays in the focused Servo player")
    parser.add_argument("--video-repaint", action=argparse.BooleanOptionalAction, default=None,
                        help="compare direct D3D11 native video frame scheduling in Servo")
    parser.add_argument("--video-paint-cadence", action=argparse.BooleanOptionalAction, default=None,
                        help="compare video-only follow-ups after WebRender paint with --video-repaint")
    parser.add_argument("--video-timing", action="store_true",
                        help="measure D3D11 sink cadence and native texture handoff in Servo")
    parser.add_argument("--startup-gc", action=argparse.BooleanOptionalAction, default=None,
                        help="compare the post-startup shrinking collection in compact Servo playback")
    parser.add_argument("--compact-gc", choices=("malloc", "nursery", "growth"),
                        help="request one GC experiment in the lightweight Servo player")
    parser.add_argument("--stream-uncached", action=argparse.BooleanOptionalAction, default=None,
                        help="require the requested Servo setting for forwarding uncached responses")
    parser.add_argument("--all-plugins", action="store_true", help="run with the full media plugin set")
    parser.add_argument("--lightweight", action="store_true", help="use official YouTube or Twitch player mode in Servo")
    parser.add_argument(
        "--d3d11-interop", action="store_true",
        help="request D3D11 GPU presentation in Servo and require active hardware counters without readbacks",
    )
    angle = parser.add_mutually_exclusive_group()
    angle.add_argument("--angle-copy", action="store_true",
                       help="require local ANGLE copies with no direct unlocks or fallbacks")
    angle.add_argument(
        "--angle-direct", action="store_true",
        help="require sustained direct ANGLE texture unlocks without local copies or fallbacks",
    )
    parser.add_argument(
        "--optimize-heap", action="store_true",
        help="require a Windows default heap optimization after eligible playback with --startup-gc",
    )
    parser.add_argument(
        "--d3d11-convert", action="store_true",
        help="request the optional D3D11 conversion sink in Servo",
    )
    parser.add_argument(
        "--require-d3d11-decode", action="store_true",
        help="require sustained native D3D11 decoder output during Servo playback",
    )
    parser.add_argument(
        "--memory", action="store_true", help="take an extra Windows memory map and Servo heap report",
    )
    args = parser.parse_args()
    if args.video_paint_cadence is not None and args.video_repaint is not True:
        parser.error("--[no-]video-paint-cadence requires --video-repaint")
    if args.angle_converter is not None and not args.angle_direct:
        parser.error("--[no-]angle-converter requires --angle-direct")
    if args.cpu_handoff and args.d3d11_interop:
        parser.error("choose either --cpu-handoff or --d3d11-interop")
    if args.cpu_handoff and (args.angle_direct or args.angle_copy):
        parser.error("--cpu-handoff is incompatible with ANGLE texture sharing")
    if (args.compact_js is not None or args.all_plugins) and not args.lightweight:
        parser.error("--compact-js, --full-jit and --all-plugins apply to --lightweight")
    if args.startup_gc is not None and (not args.lightweight or args.compact_js is False):
        parser.error("--[no-]startup-gc requires --lightweight and compact JavaScript")
    if args.compact_gc is not None and (not args.lightweight or args.compact_js is False):
        parser.error("--compact-gc requires --lightweight and compact JavaScript")
    if args.optimize_heap and args.startup_gc is not True:
        parser.error("--optimize-heap requires --startup-gc")
    if all(p.name.lower() != SERVO for p in args.exe):
        if args.compact_gc is not None:
            parser.error("--compact-gc requires the Servo host")
        if args.discard_history_documents is not None:
            parser.error("--[no-]discard-history-documents requires the Servo host")
        if args.compact_cache is not None:
            parser.error("--[no-]compact-cache requires the Servo host")
        if args.compact_media_cache is not None:
            parser.error("--[no-]compact-media-cache requires the Servo host")
        if args.video_repaint is not None:
            parser.error("--[no-]video-repaint requires the Servo host")
        if args.stream_uncached is not None:
            parser.error("--[no-]stream-uncached requires the Servo host")
        for option in (
            "cpu_handoff", "lightweight", "compact_js", "all_plugins", "d3d11_convert",
            "require_d3d11_decode", "d3d11_interop", "angle_direct", "angle_copy", "optimize_heap",
            "video_timing",
        ):
            if getattr(args, option) or (option == "compact_js" and args.compact_js is not None):
                parser.error(f"--{option.replace('_', '-')} requires the Servo host")
    engines = [path.resolve() for path in args.exe]
    if sys.platform != "win32" or any(
        path.name.lower() not in (GECKO, SERVO) or not path.is_file() for path in engines
    ) or len({path.name.lower() for path in engines}) != len(engines):
        parser.error("use one local Windows build of each requested WebRust2 probe")
    args.out.mkdir(parents=True, exist_ok=False)
    runs = []
    path = args.out / "report.json"
    site = "youtube" if args.url.startswith("https://www.youtube.com/") else "twitch"
    for exe in engines:
        run_report = session(
            exe, args.url, args.firefox_diagnostics, args.lightweight,
            compact_js=args.compact_js, all_plugins=args.all_plugins, cpu_handoff=args.cpu_handoff,
            memory=args.memory, interop=args.d3d11_interop, stream_uncached=args.stream_uncached,
            startup_gc=args.startup_gc, compact_cache=args.compact_cache, compact_gc=args.compact_gc,
            compact_media_cache=args.compact_media_cache, angle_converter=args.angle_converter,
            discard_history_documents=args.discard_history_documents, video_repaint=args.video_repaint,
            video_paint_cadence=args.video_paint_cadence, video_timing=args.video_timing,
            angle_direct=args.angle_direct, angle_copy=args.angle_copy, optimize_heap=args.optimize_heap,
            d3d11_convert=args.d3d11_convert or args.d3d11_interop,
            require_d3d11_decode=args.require_d3d11_decode or args.d3d11_interop,
        )
        runs.append(run_report)
        # Keep the legacy field without recording the address or video identity.
        result = {"url": None, "site": site, "isolated_desktop": True, "muted_requested": True, "runs": runs}
        if len(runs) == 2:
            result["comparison"] = compare(runs)
        path.write_text(json.dumps(result, indent=2, allow_nan=False) + "\n", encoding="utf-8")
        print(path, exe.name, run_report["status"], flush=True)
    return int(any(report["status"] != "verified" for report in runs))


if __name__ == "__main__":
    sys.exit(main())
