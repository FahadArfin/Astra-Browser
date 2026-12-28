"""Pair local H.264 playback with and without a bounded offscreen D3D11 render."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile
import time

import decoder
import playback
from runner import Browser, Windows, host_details, workload_processes


HEIGHT = 1080
SIZE = [1920, HEIGHT]
MIN_OVERLAP_SAMPLES = 2
LOAD_TIMEOUT = 8
VIDEO_ENGINE = re.compile(r"video(?:decode|codec(?:engine)?)\d*")
RENDER_ENGINE = re.compile(r"3d\d*")
COUNTERS = ("gpu_percent", "video_decode_percent", "video_codec_percent",
            "dedicated_vram_bytes", "dedicated_vram_lower_bound_bytes",
            "shared_gpu_memory_bytes", "shared_gpu_memory_lower_bound_bytes")


class RenderLoad:
    def __init__(self, executable, expected_digest):
        self.executable = executable
        self.expected_digest = expected_digest
        self.process = None
        self.start = None

    def __enter__(self):
        if self.executable is not None and playback.digest(self.executable) != self.expected_digest:
            raise decoder.DiagnosticError("Render helper executable changed")
        return self

    def __exit__(self, *_):
        if self.process is not None:
            if self.process.poll() is None:
                self.process.kill()
            self.process.communicate(timeout=2)

    def observe(self, job, counters, sample):
        foreground = job.api.foreground()
        frame = job.main_window("Astra")
        sample["owned_foreground"] = bool(frame and foreground == frame)
        sample["window_bounds"] = list(job.api.bounds(frame)) if frame else None

        browser_pids = set(job.pids())
        load_pid = None
        if self.executable is not None:
            if self.process is None:
                self.start = time.monotonic()
                self.process = subprocess.Popen(
                    [str(self.executable)], cwd=self.executable.parent, stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    creationflags=subprocess.CREATE_NO_WINDOW,
                )
            elif time.monotonic() - self.start >= LOAD_TIMEOUT:
                raise decoder.DiagnosticError("Render helper exceeded its deadline during playback")
            elif self.process.poll() is None:
                load_pid = self.process.pid

        engines = counters.active_gpu_engines(browser_pids | ({load_pid} if load_pid else set()))
        sample["browser_video_engines"] = [
            engine for engine in engines if engine["pid"] in browser_pids
            and VIDEO_ENGINE.fullmatch(engine["kind"])
        ]
        sample["render_engines"] = [
            engine for engine in engines if engine["pid"] == load_pid
            and RENDER_ENGINE.fullmatch(engine["kind"])
        ]

    def result(self):
        if self.executable is None:
            return None
        if self.process is None:
            raise decoder.DiagnosticError("Render helper never started")
        try:
            output, _ = self.process.communicate(timeout=max(0.1, self.start + LOAD_TIMEOUT - time.monotonic()))
            if self.process.returncode != 0:
                raise decoder.DiagnosticError(f"Render helper exited with code {self.process.returncode}")
            value = json.loads(output)
        except subprocess.TimeoutExpired as error:
            raise decoder.DiagnosticError("Render helper did not finish within its deadline") from error
        except (UnicodeError, ValueError) as error:
            raise decoder.DiagnosticError("Render helper did not report its completed frames") from error
        keys = {"adapter_luid", "completed_frames", "wall_ms"}
        if not isinstance(value, dict) or value.keys() != keys or any(type(value[key]) is not int for key in keys):
            raise decoder.DiagnosticError("Invalid render helper result")
        if not (0 < value["adapter_luid"] < 2**64 and 45 <= value["completed_frames"] <= 148
                and 5000 <= value["wall_ms"] <= 5350):
            raise decoder.DiagnosticError("Render workload was incomplete")
        return value


def gpu_nodes(engines):
    return {(engine["adapter_luid"], engine["physical_node"]) for engine in engines}


def evaluate(result):
    samples = result["samples"]
    gpu_samples = [gpu_nodes(sample["browser_video_engines"]) for sample in samples]
    browser_nodes = set().union(*gpu_samples)
    render = result["render"]
    node = next(iter(browser_nodes)) if len(browser_nodes) == 1 else None
    concurrent = sum(
        bool(node and render and node[0] == render["adapter_luid"]
             and node in browser and gpu_nodes(sample["render_engines"]) == {node})
        for sample, browser in zip(samples, gpu_samples)
    )
    result["gpu_node"] = list(node) if node else None
    result["same_gpu_concurrent_samples"] = concurrent
    window_sizes = {tuple(sample["window_bounds"][2:]) for sample in samples if sample["window_bounds"]}
    result["window_size"] = list(next(iter(window_sizes))) if len(window_sizes) == 1 else None
    decoder_checks = result["checks"]
    result["comparison_checks"] = {
        "hardware_decoder": decoder_checks["stable_d3d11_platform_decoder"],
        "observed_visible_playback_interval": (
            result["visible"] and result["size"] == SIZE and result["foreground"]["wall_seconds"] >= 3.9
        ),
        "stable_foreground_window": (
            len(samples) >= MIN_OVERLAP_SAMPLES and not any(
                not sample["window_bounds"] or not sample["owned_foreground"] for sample in samples
            ) and result["window_size"] is not None
        ),
        "video_adapter_confirmed": node is not None and sum(bool(nodes) for nodes in gpu_samples) >= MIN_OVERLAP_SAMPLES,
        "render_overlap": result["condition"] == "baseline" or concurrent >= MIN_OVERLAP_SAMPLES,
        "runtime_identified": bool(result.get("fixture_user_agent")),
        "graceful_exit": result["graceful_exit"],
    }
    result["valid"] = all(result["comparison_checks"].values())


def median_present(values):
    observed = [value for value in values if value is not None]
    return statistics.median(observed) if observed else None


def playback_metrics(result):
    foreground = result["foreground"]
    return {
        "non_dropped_fps": foreground["non_dropped_fps"],
        "dropped_frames": foreground["dropped_frames"],
        "waiting_events": foreground["waiting_events"],
        "media_clock_speed": foreground["speed"],
        "presentation_interval_p95_ms": result["presentation_interval_p95_ms"],
        "system_cpu_percent": result.get("system_cpu_percent"),
        **{key: median_present([sample.get(key) for sample in result["samples"]]) for key in COUNTERS},
    }


def compare(baseline, loaded):
    pair = {"valid": False}
    if not baseline.get("valid") or not loaded.get("valid"):
        pair["reason"] = "Playback or GPU overlap evidence incomplete"
        return pair
    if baseline["background_process_counts"] is None or loaded["background_process_counts"] is None:
        pair["reason"] = "Background process counts unavailable"
        return pair
    for key in ("gpu_node", "window_size", "fixture_user_agent", "background_process_counts"):
        if baseline[key] != loaded[key]:
            pair["reason"] = f"Conditions differed: {key}"
            return pair
    before = playback_metrics(baseline)
    after = playback_metrics(loaded)
    pair.update(valid=True, baseline=before, d3d11_render=after, delta={
        key: after[key] - value if value is not None and after[key] is not None else None
        for key, value in before.items()
    })
    return pair


def measure(api, browser, clip, condition, load_path, load_digest):
    result = {"condition": condition, "height": HEIGHT, "valid": False, "samples": [],
              "background_process_counts": workload_processes()}
    try:
        with RenderLoad(load_path if condition == "d3d11-render" else None, load_digest) as load:
            decoder.trial(api, browser, clip, result, sample_observer=load.observe)
            result["render"] = load.result()
        evaluate(result)
    except decoder.DiagnosticError as error:
        result.update(valid=False, error=str(error))
    except Exception as error:
        # WebSocket and low-level errors may include a private fixture URL or local path.
        result.update(valid=False, error=type(error).__name__)
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--load-exe", type=Path, required=True, help="Reviewed d3d_playback_load.exe fixture")
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--pairs", type=int, choices=(1, 3), default=1)
    parser.add_argument("--out", type=Path, required=True, help="A fresh output directory")
    args = parser.parse_args(argv)
    if sys.platform != "win32" or not all(
        path is not None and path.is_file() for path in (args.exe, args.load_exe, args.ffmpeg)
    ):
        parser.error("Windows and existing Astra, render helper and FFmpeg executables are required")
    if args.out.exists():
        parser.error("Choose a new output directory")
    args.out.mkdir(parents=True, exist_ok=False)
    args.out = args.out.resolve()
    exe = args.exe.resolve()
    load_path = args.load_exe.resolve()
    ffmpeg = args.ffmpeg.resolve()
    browser = Browser("Astra", exe, playback.digest(exe))
    load_digest = playback.digest(load_path)
    api = Windows()
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "scope": "generated-offscreen-d3d11-render",
        "astra_sha256": browser.version, "render_helper_sha256": load_digest,
        "host": host_details(api), "ffmpeg_version": subprocess.check_output(
            [ffmpeg, "-version"], text=True, timeout=10).splitlines()[0], "pairs": [],
    }
    with tempfile.TemporaryDirectory(prefix="clip-", dir=args.out) as temp:
        clip, report["fixture"] = playback.generate(ffmpeg, HEIGHT, Path(temp), "autoplay")
        for index in range(args.pairs):
            order = ("baseline", "d3d11-render") if index % 2 == 0 else ("d3d11-render", "baseline")
            legs = {condition: measure(api, browser, clip, condition, load_path, load_digest)
                    for condition in order}
            comparison = compare(legs["baseline"], legs["d3d11-render"])
            report["pairs"].append({"order": order, "runs": list(legs.values()), "comparison": comparison})
            (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    comparisons = [pair["comparison"] for pair in report["pairs"] if pair["comparison"]["valid"]]
    if len(comparisons) == 3:
        summary = {}
        for key in comparisons[0]["delta"]:
            values = [pair["delta"][key] for pair in comparisons]
            summary[key] = None if None in values else statistics.median(values)
        report["median_paired_delta"] = summary
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Comparable pairs {len(comparisons)}/{args.pairs}. Evidence in {args.out / 'results.json'}")
    return 0 if len(comparisons) == args.pairs else 2


if __name__ == "__main__":
    sys.exit(main())
