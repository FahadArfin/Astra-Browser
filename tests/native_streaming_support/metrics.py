"""Measure CPU, memory, and GPU use for the streaming probe's browser job."""

from __future__ import annotations

import os
from statistics import median
import time

METRICS = (
    "cpu_percent", "private_ws_bytes", "private_commit_bytes", "gpu_percent",
    "video_decode_percent", "video_codec_percent", "dedicated_vram_bytes",
    "shared_gpu_memory_bytes", "process_count",
)


def sample(job, counters, provenance, previous):
    """Job CPU includes exited children. Discard partial live-process totals."""
    pids = job.pids()
    if job.process.pid not in pids:
        return None
    elapsed = time.perf_counter() - job.started
    cpu = job.cpu_seconds()
    values = counters.sample(pids)
    # The final GPU query may outlive the host. Such a partial measurement
    # represents teardown, not an active interval. Keep all prior evidence.
    if job.api.wait_handle(job.process.process, 0) == 0:
        return None
    provenance.sample(set(pids))
    window_pids = sorted({job.api.pid(hwnd) for hwnd in job.api.windows(pids)})
    stable = pids == job.pids()
    percent = None
    if previous:
        interval = elapsed - previous["elapsed_seconds"]
        percent = 100 * (cpu - previous["cpu_seconds"]) / interval / (os.cpu_count() or 1)
    return {
        "elapsed_seconds": elapsed, "cpu_seconds": cpu, "cpu_percent": percent,
        "pids": pids, "window_pids": window_pids, "stable": stable, **values,
    }


def summarize(samples, playback, window_pids):
    """Find three one-second intervals nearest the observed video window."""
    active = playback["status"] == "video_progress_observed"
    rows = [
        row for row in samples
        if row["cpu_percent"] is not None and window_pids.intersection(row["window_pids"])
    ]
    if active:
        start = playback["samples"][0]["observed_seconds"]
        end = playback["samples"][-1]["observed_seconds"]
        rows = [row for row in rows if start < row["elapsed_seconds"] <= end + 0.15]
    # With no playback, expose page costs separately and never compare as playback.
    rows = rows[-3:]
    result = {
        "phase": "video" if active else "unconfirmed_page",
        "sample_times": [row["elapsed_seconds"] for row in rows],
        "median": {}, "peak": {}, "coverage": {},
    }
    for key in METRICS:
        values = [
            row[key] for row in rows
            if row[key] is not None and (row["stable"] or key == "cpu_percent")
        ]
        result["coverage"][key] = len(values)
        result["median"][key] = median(values) if len(values) == 3 else None
        result["peak"][key] = max(values) if len(values) == 3 else None
    return result
