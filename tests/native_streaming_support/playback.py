"""Normalize the Gecko and Servo probes without retaining arbitrary page data."""

from collections import Counter, defaultdict
import json
import math
import time

from webrust2_standalone import PROBE_LIMIT, verify_playback


D3D11_DECODER_COUNTERS = ("d3d11Avc", "d3d11Vp9", "d3d11Av1")
D3D11_CONVERT_COUNTER = "d3d11Convert"
NATIVE_BUFFER_COUNTERS = (
    *D3D11_DECODER_COUNTERS, "otherVideo", D3D11_CONVERT_COUNTER, "d3d11Interop",
    "surfaceReadbacks", "interopFallbacks", "createdTextures", "reusedTextures",
    "failedTransfers", "failedRegistrations", "failedUnlocks", "sameFrameHits",
)
ANGLE_COUNTERS = ("angleDirectUnlocks", "angleLocalCopies", "angleDirectFallbacks")
ANGLE_CONVERTER_COUNTER = "angleConverterTextureUnlocks"
ANGLE_CONVERTER_TRANSFERS = (
    "producerCopies", "angleLocalCopies", "angleDirectFallbacks",
    "surfaceReadbacks", "interopFallbacks", "failedTransfers", "failedRegistrations", "failedUnlocks",
)
NETWORK_BUFFER_COUNTERS = (
    "streamedResponses", "streamedBytes", "discardedOversizedReplays",
    "skippedMediaReplays", "skippedMediaReplayBytes",
)
APPEND_MEMORY_COUNTERS = ("retainedBytes", "peakRetainedBytes", "limitBytes", "rejectedAppends")
NATIVE_FRAME_COUNTERS = ("published", "acquired", "repeated", "hostPaints")
VIDEO_TIMING_COUNTERS = {
    "sink_samples": "sinkSamples",
    "wall_gap_pairs": "wallGapPairs",
    "wall_gap_total_us": "wallGapTotalUs",
    "wall_gap_max_us": "wallGapMaxUs",
    "pts_gap_pairs": "ptsGapPairs",
    "pts_gap_total_us": "ptsGapTotalUs",
    "pts_gap_max_us": "ptsGapMaxUs",
    "bunched_pairs": "bunchedPairs",
    "publications": "publications",
    "replaced_before_acquire": "replacedBeforeAcquire",
    "first_lock_attempts": "firstLockAttempts",
    "first_lock_failures": "firstLockFailures",
    "first_lock_successes": "firstLockSuccesses",
    "publish_to_lock_total_us": "publishToLockTotalUs",
    "publish_to_lock_max_us": "publishToLockMaxUs",
    "lock_total_us": "lockTotalUs",
    "lock_max_us": "lockMaxUs",
    "pts_discontinuities": "ptsDiscontinuities",
}
VIDEO_TIMING_SPANS = {
    "wall_gap": "wall_gap_pairs",
    "pts_gap": "pts_gap_pairs",
    "publish_to_lock": "first_lock_attempts",
    "lock": "first_lock_attempts",
}
VIDEO_TIMING_ACTIVITY = (
    "sink_samples", "wall_gap_pairs", "pts_gap_pairs", "publications", "first_lock_successes",
)
BLOCKED_REASONS = ("ad", "consent", "error", "gate", "dialog")
SUSTAINED_BUFFER_OUTPUT = "sustained_buffer_output"
HEAP_OPTIMIZATION_MIN_ELAPSED_MS = 8000


def number(value):
    if type(value) in (int, float) and 0 <= value <= 2**53 - 1 and math.isfinite(value):
        return value
    return None


def count(value):
    return number(value) if type(value) is int else None


def native_frame_counts(counters):
    if not isinstance(counters, dict):
        return None
    counts = {key: counters.get(key) for key in NATIVE_FRAME_COUNTERS}
    if any(type(value) is not int or not 0 <= value < 2**64 for value in counts.values()):
        return None
    return counts


def native_video_timing_counts(counters):
    if not isinstance(counters, dict):
        return None
    counts = {key: counters.get(wire_key) for key, wire_key in VIDEO_TIMING_COUNTERS.items()}
    if any(type(value) is not int or not 0 <= value < 2**64 for value in counts.values()):
        return None
    if (
        counts["wall_gap_pairs"] + counts["pts_discontinuities"] > counts["sink_samples"]
        or not counts["bunched_pairs"] <= counts["pts_gap_pairs"] <= counts["wall_gap_pairs"]
        or counts["first_lock_attempts"] != counts["first_lock_successes"] + counts["first_lock_failures"]
    ):
        return None
    for span, count_key in VIDEO_TIMING_SPANS.items():
        total, maximum = counts[f"{span}_total_us"], counts[f"{span}_max_us"]
        if not maximum <= total <= counts[count_key] * maximum:
            return None
    return counts


def flag(value):
    return value if type(value) is bool else None


def blocked_reason(row):
    reason = row.get("blockedReason")
    return reason if row.get("blocked") is True and reason in BLOCKED_REASONS else None


def normalize(row, gecko, observed):
    native_buffers = None
    network_buffers = None
    if gecko:
        video = row
        playing = (
            row.get("playing") is True and row.get("expected_document") is True
            and row.get("has_video") is True and row.get("blocked") is not True
        )
    else:
        if row.get("event") != "sample":
            return None
        video = row.get("video") or {}
        counters = row.get("nativeBuffers")
        counters = counters if isinstance(counters, dict) else {}
        native_buffers = {key: count(counters.get(key)) for key in NATIVE_BUFFER_COUNTERS}
        native_buffers.update({
            key: value for key in (*ANGLE_COUNTERS, ANGLE_CONVERTER_COUNTER, "producerCopies")
            if (value := count(counters.get(key))) is not None
        })
        network = row.get("networkBuffers")
        if isinstance(network, dict):
            network_buffers = {
                key: value for key in NETWORK_BUFFER_COUNTERS
                if (value := count(network.get(key))) is not None
            }
        playing = (
            row.get("expectedDocument") is True and row.get("blocked") is False
            and row.get("primary") is True and video.get("paused") is False and video.get("ended") is False
            and video.get("muted") is True and video.get("errorCode") is None
            and count(video.get("readyState")) in (2, 3, 4)
        )
    result = {
        "observed_seconds": observed,
        "elapsed_ms": count(row.get("elapsed_ms" if gecko else "elapsedMs")),
        "playing": playing,
        "mse_available": flag(row.get("mse_available" if gecko else "mse")),
        "has_video": flag(row.get("has_video")) if gecko else bool(video),
        "expected_document": flag(row.get("expected_document" if gecko else "expectedDocument")),
        "blocked": flag(row.get("blocked")),
        "blob_source": flag(row.get("blob_source")) if gecko else flag(video.get("blobSource")),
        "media_source_object": flag(row.get("media_source_object")) if gecko else None,
        "primary": None if gecko else flag(row.get("primary")),
        "issues": None if gecko else count(row.get("issues")),
        "mse_mp4": None if gecko else flag(row.get("mseMp4")),
        "mse_webm": None if gecko else flag(row.get("mseWebm")),
        "ready_state": count(video.get("ready_state" if gecko else "readyState")),
        "paused": flag(video.get("paused")),
        "network_state": count(video.get("networkState")),
        "error_code": count(video.get("errorCode")),
        "native_buffers": native_buffers,
        "transfer_error": row.get("transferError") if not gecko else None,
        "buffered_count": count(video.get("bufferedCount")),
        "buffered_start": number(video.get("bufferedStart")),
        "buffered_end": number(video.get("bufferedEnd")),
        "duration": number(video.get("duration")),
        "unbounded": flag(video.get("unbounded")),
        "ended": flag(video.get("ended")),
        "muted": flag(video.get("muted")),
        "seeking": flag(video.get("seeking")),
        "width": count(video.get("width")),
        "height": count(video.get("height")),
        "currentTime": number(video.get("media_time_seconds" if gecko else "currentTime")),
        "totalVideoFrames": count(video.get("total_frames" if gecko else "totalVideoFrames")),
        "droppedVideoFrames": count(video.get("dropped_frames" if gecko else "droppedVideoFrames")),
    }
    if not gecko and (reason := blocked_reason(row)) is not None:
        result["blocked_reason"] = reason
    if not gecko and "nativeFrames" in row:
        # Keep a malformed observation distinguishable from a legacy probe.
        result["native_frames"] = native_frame_counts(row["nativeFrames"])
    if network_buffers:
        result["network_buffers"] = network_buffers
    append = row.get("appendMemory") if not gecko else None
    if isinstance(append, dict):
        append_memory = {
            key: value for key in APPEND_MEMORY_COUNTERS
            if (value := count(append.get(key))) is not None
        }
        if append_memory:
            if "limitBytes" in append and append["limitBytes"] is None:
                append_memory["limitBytes"] = None
            result["append_memory"] = append_memory
    return result


def native_frame_evidence(window):
    """Report process counters over a qualified Servo playback window."""
    observations = [row["native_frames"] for row in window if "native_frames" in row]
    if not observations:
        return None
    evidence = {"scope": "servo_process"}
    if None in observations:
        return {**evidence, "status": "invalid_counters", "reason": "Malformed native frame observation"}
    if len(observations) != len(window):
        return {
            **evidence, "status": "invalid_counters",
            "reason": "Native frame counters were missing in part of the window",
        }

    intervals = []
    for before, after in zip(window, window[1:]):
        start, end = before["elapsed_ms"], after["elapsed_ms"]
        if end <= start:
            return {"scope": "servo_process", "status": "invalid_counters", "reason": "Invalid probe interval"}
        deltas = {
            key: after["native_frames"][key] - before["native_frames"][key]
            for key in NATIVE_FRAME_COUNTERS
        }
        if any(delta < 0 for delta in deltas.values()):
            return {**evidence, "status": "invalid_counters", "reason": "Native frame counters decreased"}
        # Paints, first locks, and subsequent locks are independent events.
        # Even a first lock of a published generation is upstream of display.
        intervals.append({
            "start_elapsed_ms": start,
            "end_elapsed_ms": end,
            "delta": deltas,
            "observed_per_second": {
                key: round(delta * 1000 / (end - start), 2) for key, delta in deltas.items()
            },
        })
    return {**evidence, "status": "observed", "intervals": intervals}


def native_video_timing_evidence(window, *, enabled, probe_complete, d3d11_decode):
    """Combine completed drains whose bounds fall inside qualified playback."""
    intervals = []
    drains = []
    issues = []
    if not enabled:
        issues.append("configuration_unconfirmed")
    if not probe_complete:
        issues.append("probe_incomplete")
    if not window:
        issues.append("no_qualified_playback_window")
    elif not d3d11_decode:
        issues.append("d3d11_decode_unconfirmed")
    for before, after in zip(window, window[1:]):
        counters = after.get("native_video_timing")
        if "native_video_timing" not in after:
            status = "missing_counters"
        elif counters is None:
            status = "malformed_counters"
        else:
            status = "observed"
            drains.append(counters)
        intervals.append({
            "start_elapsed_ms": before["elapsed_ms"], "end_elapsed_ms": after["elapsed_ms"],
            "status": status,
        })
    interval_counts = Counter(row["status"] for row in intervals)
    activity = {key: sum(drain[key] > 0 for drain in drains) for key in VIDEO_TIMING_ACTIVITY}
    if len(drains) < len(intervals):
        issues.append("incomplete_interval_coverage")
    if drains and any(value < len(drains) for value in activity.values()):
        issues.append("insufficient_timing_activity")
    evidence = {
        "scope": "servo_process",
        "status": "incomplete" if issues else "observed",
        "issues": issues,
        "coverage": {
            "expected_intervals": len(intervals),
            "observed_intervals": len(drains),
            "missing_intervals": interval_counts["missing_counters"],
            "malformed_intervals": interval_counts["malformed_counters"],
            "active_intervals": activity,
        },
        "intervals": intervals,
    }
    if drains:
        totals = {
            key: (max if key.endswith("_max_us") else sum)(drain[key] for drain in drains)
            for key in VIDEO_TIMING_COUNTERS
        }
        evidence["observed_totals"] = totals
        evidence["mean_us"] = {
            span: round(totals[f"{span}_total_us"] / totals[count_key], 2)
            for span, count_key in VIDEO_TIMING_SPANS.items() if totals[count_key]
        }
    return evidence


def buffer_evidence(windows, counters):
    """Find one counter that advances in each interval of a playback window."""
    status = "no_qualified_playback_window" if not windows else "counters_unavailable"
    for window in windows:
        increases = {}
        for key in counters:
            values = [row["native_buffers"][key] for row in window]
            if None in values:
                continue
            status = "sustained_buffer_output_unconfirmed"
            deltas = [after - before for before, after in zip(values, values[1:])]
            if all(delta > 0 for delta in deltas):
                increases[key] = deltas
        if increases:
            return {
                "status": SUSTAINED_BUFFER_OUTPUT,
                "sample_elapsed_ms": [row["elapsed_ms"] for row in window],
                "sample_observed_seconds": [row["observed_seconds"] for row in window],
                "buffers_per_interval": increases,
            }
    return {"status": status}


def gpu_evidence(windows):
    for window in windows:
        if any(row["native_buffers"][key] != 0 for row in window
               for key in ("surfaceReadbacks", "interopFallbacks", "failedTransfers",
                           "failedRegistrations", "failedUnlocks")):
            continue
        evidence = buffer_evidence(
            [window], (*D3D11_DECODER_COUNTERS, D3D11_CONVERT_COUNTER, "d3d11Interop", "reusedTextures")
        )
        counters = evidence.get("buffers_per_interval", {})
        if (D3D11_CONVERT_COUNTER in counters and "d3d11Interop" in counters
                and any(key in counters for key in D3D11_DECODER_COUNTERS)):
            if "reusedTextures" in counters:
                return evidence
            converter = angle_converter_evidence([window])
            if converter["status"] == SUSTAINED_BUFFER_OUTPUT:
                counters.update(converter["buffers_per_interval"])
                return evidence
    return {"status": "gpu_presentation_unconfirmed"}


def angle_direct_evidence(windows, *, copied=False):
    moving, idle = ("angleLocalCopies", "angleDirectUnlocks") if copied else ("angleDirectUnlocks", "angleLocalCopies")
    if not windows:
        return {"status": "no_qualified_playback_window"}
    status = "counters_unavailable"
    for window in windows:
        counters = [row["native_buffers"] for row in window]
        if any(key not in row for row in counters for key in ANGLE_COUNTERS):
            continue
        status = "angle_copy_unconfirmed" if copied else "angle_direct_unconfirmed"
        # These counters are cumulative. Compare consecutive samples from the
        # same window that verified video progress.
        if any(
            before[key] != after[key]
            for before, after in zip(counters, counters[1:])
            for key in (idle, "angleDirectFallbacks")
        ):
            continue
        evidence = buffer_evidence([window], (moving,))
        if evidence["status"] == SUSTAINED_BUFFER_OUTPUT:
            return evidence
    return {"status": status}


def angle_converter_evidence(windows):
    status = "no_qualified_playback_window" if not windows else "counters_unavailable"
    for window in windows:
        counters = [row["native_buffers"] for row in window]
        advancing = (ANGLE_CONVERTER_COUNTER, "angleDirectUnlocks", "d3d11Interop")
        if any(row.get(key) is None for row in counters for key in (*advancing, *ANGLE_CONVERTER_TRANSFERS)):
            continue
        status = "angle_converter_texture_unconfirmed"
        if any(
            before[key] != after[key]
            for before, after in zip(counters, counters[1:])
            for key in ANGLE_CONVERTER_TRANSFERS
        ):
            continue
        evidence = buffer_evidence([window], advancing)
        intervals = evidence.get("buffers_per_interval", {})
        converter = intervals.get(ANGLE_CONVERTER_COUNTER)
        if converter and all(intervals.get(key) == converter for key in advancing):
            return evidence
    return {"status": status}


def normalize_heap_optimization(row):
    status = row.get("status")
    if status not in ("complete", "heap_unavailable", "thread_unavailable"):
        raise ValueError("Invalid Servo heap optimization report")
    return {
        "status": status,
        "api_success": flag(row.get("apiSuccess")),
        "elapsed_ms": count(row.get("elapsedMs")),
        "duration_micros": count(row.get("durationMicros")),
        "committed_bytes_before": count(row.get("committedBytesBefore")),
        "committed_bytes_after": count(row.get("committedBytesAfter")),
        "win32_error": count(row.get("win32Error")),
    }


def heap_optimization_observed(event):
    elapsed = event.get("elapsed_ms")
    return (
        event.get("status") == "complete" and event.get("api_success") is True
        and elapsed is not None and elapsed >= HEAP_OPTIMIZATION_MIN_ELAPSED_MS
        and all(event.get(key) is not None for key in (
            "duration_micros", "committed_bytes_before", "committed_bytes_after",
        ))
    )


MEMORY_CATEGORIES = (
    "canvasBackingBuffer", "domOutOfTree", "domTreeNodes", "httpCache",
    "imageCache", "jsGcHeapAdmin", "jsGcHeapDecommitted", "jsGcHeapUnused",
    "jsGcHeapUsed", "jsMallocHeap", "jsNonHeap", "layoutFontContext",
    "layoutStylist", "layoutTrees", "paintScrollTree", "systemFonts",
    "webRenderClipStores", "webRenderDisplayList", "webRenderFonts",
    "webRenderFrameAllocator", "webRenderHitTesters", "webRenderImages",
    "webRenderTextureCacheMetadata", "webRenderUploadStaging",
)
JS_RUNTIME_KINDS = ("window", "dedicated-worker", "shared-worker", "other-worker")
JS_RUNTIME_COUNTERS = {
    "nurseryCapacityBytes": "nursery_capacity_bytes",
    "majorGcCount": "major_gc_count",
    "minorGcCount": "minor_gc_count",
}
JS_RUNTIME_BYTES = (
    "jsGcHeapUsed", "jsGcHeapUnused", "jsGcHeapAdmin", "jsGcHeapDecommitted",
    "jsMallocHeap", "jsNonHeap",
)
# Match the detailed producer cap so optional rows stay within the JSONL budget.
MAX_JS_RUNTIME_ROWS = 64


def summarize_js_runtimes(rows):
    """Aggregate complete anonymous rows by the four supported runtime kinds."""
    if not isinstance(rows, list) or not 1 <= len(rows) <= MAX_JS_RUNTIME_ROWS:
        return None

    # Emit fixed keys and bounded integers. Runtime order, unknown fields,
    # free text, identifiers, and the unaggregated rows stay out of the report.
    # GC counts describe the lifetimes of the included runtimes.
    sums = defaultdict(Counter)
    for row in rows:
        if not isinstance(row, dict) or row.get("kind") not in JS_RUNTIME_KINDS:
            continue
        memory = row.get("bytes")
        if not isinstance(memory, dict):
            continue
        counters = {key: count(row.get(source)) for source, key in JS_RUNTIME_COUNTERS.items()}
        if any(value is None or value > 2**32 - 1 for value in counters.values()):
            continue
        byte_counts = {key: count(memory.get(key)) for key in JS_RUNTIME_BYTES}
        if None in byte_counts.values():
            continue
        group = sums[row["kind"]]
        group["runtime_count"] += 1
        group.update(counters)
        group.update(byte_counts)
        collections = count(row.get("startupGcCount"))
        elapsed = count(row.get("startupGcMicros"))
        if collections in (0, 1) and elapsed is not None and (collections or not elapsed):
            group["gc_reports"] += 1
            group["startup_gc_count"] += collections
            group["startup_gc_micros"] += elapsed

    result = {}
    for kind in JS_RUNTIME_KINDS:
        if kind not in sums:
            continue
        group = sums[kind]
        result[kind] = {
            "runtime_count": group["runtime_count"],
            **{key: group[key] for key in JS_RUNTIME_COUNTERS.values()},
            # Suppress out-of-range byte totals rather than rounding or clipping.
            "bytes": {key: group[key] for key in JS_RUNTIME_BYTES if count(group[key]) is not None},
        }
        if group["gc_reports"] == group["runtime_count"] and count(group["startup_gc_micros"]) is not None:
            result[kind]["startup_gc_count"] = group["startup_gc_count"]
            result[kind]["startup_gc_micros"] = group["startup_gc_micros"]
    return result or None


def normalize_memory(row):
    if (row.get("source") != "servo" or row.get("unit") != "bytes"
            or row.get("status") not in ("ok", "partial", "timeout", "unavailable")):
        raise ValueError("Invalid heap report")
    totals = row.get("bytes", {})
    if not isinstance(totals, dict):
        raise ValueError("Invalid heap report categories")
    heap = row.get("processHeap")
    result = {
        "process_heap_bytes": {
            key: count(heap.get(key)) for key in ("allocated", "committed", "reserved")
        } if isinstance(heap, dict) else None,
        "status": row["status"],
        "elapsed_ms": count(row.get("elapsedMs")),
        "collection_ms": count(row.get("collectionMs")),
        "js_runtimes_reported": count(row.get("jsRuntimesReported")),
        "bytes": {key: count(totals[key]) for key in MEMORY_CATEGORIES if key in totals},
    }
    activity = row.get("documentActivity")
    if isinstance(activity, dict):
        counts = {
            "fully_active": count(activity.get("fullyActive")),
            "non_fully_active": count(activity.get("nonFullyActive")),
            "inactive_only_runtimes": count(activity.get("inactiveOnlyRuntimes")),
        }
        if None not in counts.values():
            result["document_activity"] = counts
    if (runtime_summary := summarize_js_runtimes(row.get("jsRuntimeBreakdown"))) is not None:
        result["js_runtime_summary"] = runtime_summary
    return result


class Probe:
    """Timestamp complete new lines to match playback with job measurements."""

    def __init__(self, path, gecko, angle_direct=False, video_timing=False):
        self.path = path
        self.gecko = gecko
        self.angle_direct = angle_direct
        self.video_timing = video_timing and not gecko
        self.prefix = b""
        self.rows = []
        self.configuration = {}
        self.started = False
        self.ended = False
        self.errors = []
        self.memory = None
        self.heap_optimization = None

    def read(self, started, final=False):
        try:
            with self.path.open("rb") as stream:
                data = stream.read(PROBE_LIMIT + 1)
        except FileNotFoundError:
            return
        except PermissionError:
            if final:
                raise
            return
        if len(data) > PROBE_LIMIT or not data.startswith(self.prefix):
            raise ValueError("Playback probe exceeded the size bound or rewrote its records")
        complete = data[:data.rfind(b"\n") + 1]
        if final and data != complete:
            raise ValueError("Incomplete final playback probe record")
        observed = time.perf_counter() - started
        for line in complete[len(self.prefix):].splitlines():
            item = json.loads(line)
            if not self.gecko:
                event = item.get("event")
                if self.ended or (not self.started and event != "start"):
                    raise ValueError("Out-of-order Servo probe event")
                if event == "start":
                    if self.started or item.get("muted") is not True:
                        raise ValueError("Unexpected Servo startup report")
                    self.configuration = {key: flag(item.get(key)) for key in ("compactJs", "angleBuild")}
                    for key in (
                        "compactCache", "compactMediaCache", "discardHistoryDocuments",
                        "startupGc", "streamUncached", "videoRepaint", "videoPaintCadence",
                    ):
                        if key in item:
                            self.configuration[key] = flag(item[key])
                    if self.video_timing and "videoTiming" in item:
                        self.configuration["videoTiming"] = flag(item["videoTiming"])
                    if (mode := item.get("compactGc")) is not None:
                        if mode not in ("malloc", "nursery", "growth"):
                            raise ValueError("Unrecognized compact GC mode")
                        self.configuration["compactGc"] = mode
                    self.started = True
                elif event == "memory":
                    if self.memory is not None:
                        raise ValueError("Duplicate Servo memory snapshot")
                    self.memory = normalize_memory(item)
                elif event == "heapOptimization":
                    if self.heap_optimization is not None:
                        raise ValueError("Duplicate Servo heap optimization report")
                    self.heap_optimization = normalize_heap_optimization(item)
                elif event == "end":
                    self.ended = True
                elif event == "error":
                    code = item.get("code")
                    self.errors.append(code if code in (
                        "evaluation_failed", "evaluation_timeout", "document_timeout", "invalid_sample",
                    ) else "unknown")
                elif event != "sample":
                    raise ValueError("Unexpected Servo probe event")
            row = normalize(item, self.gecko, observed)
            if row is not None:
                if self.video_timing and "nativeVideoTiming" in item:
                    row["native_video_timing"] = native_video_timing_counts(item["nativeVideoTiming"])
                self.rows.append(row)
        self.prefix = complete

    def result(self):
        scope = "expected_document" if self.gecko else "visible_primary_player"
        playback = None
        time_only = None
        native_windows = []
        blocked_counts = Counter()
        last_blocked = -1
        if not self.gecko:
            for index, row in enumerate(self.rows):
                if row["blocked"] is True:
                    blocked_counts[row.get("blocked_reason", "unknown")] += 1
                    last_blocked = index
        for index in range(3, len(self.rows)):
            # A recent window cannot prove playback through a subsequent blocker.
            if index <= last_blocked:
                continue
            window = self.rows[index - 3:index + 1]
            if any(
                not row["playing"] or any(row[key] is None for key in (
                    "elapsed_ms", "width", "height", "currentTime",
                ))
                or min(row["width"], row["height"]) <= 0
                for row in window
            ):
                continue
            if any(
                not 650 <= after["elapsed_ms"] - before["elapsed_ms"] <= 2000
                or not 0.5 <= after["observed_seconds"] - before["observed_seconds"] <= 2.2
                or not 0 < after["currentTime"] - before["currentTime"] <= 4
                for before, after in zip(window, window[1:])
            ):
                continue
            if any(
                row["totalVideoFrames"] is None or row["droppedVideoFrames"] is None
                for row in window
            ):
                time_only = {
                    "status": "inconclusive", "scope": scope, "samples": window,
                    "reason": "Video time advanced but frame and drop counters were unavailable",
                    "position_delta_seconds": round(window[-1]["currentTime"] - window[0]["currentTime"], 3),
                }
                continue
            if any(row["droppedVideoFrames"] > row["totalVideoFrames"] for row in window):
                continue
            result = verify_playback(window, servo=not self.gecko)
            if result["status"] == "video_progress_observed":
                if self.gecko:
                    return {**result, "scope": scope}
                # Use the last sustained window, including costs after live
                # quality switches. An early burst followed by a stall is not
                # sufficient. Align GPU evidence with the same exact window.
                if (self.rows[-1]["observed_seconds"] - window[-1]["observed_seconds"] <= 2.3
                        and all(row["seeking"] is False for row in window)):
                    playback = {**result, "scope": scope}
                    native_windows = [window]
        playback = playback or time_only or {
            "status": "inconclusive", "scope": scope, "samples": self.rows,
            "reason": (
                "No four consecutive observations proved sustained time and presented frames" if self.gecko
                else "No four consecutive observations proved sustained time and advancing sink frame counters"
            ),
        }
        if not self.gecko:
            playback["diagnostic_samples"] = self.rows
            if native_windows:
                if (frame_evidence := native_frame_evidence(native_windows[0])) is not None:
                    playback["native_frames"] = frame_evidence
            elif any("native_frames" in row for row in self.rows):
                playback["native_frames"] = {
                    "scope": "servo_process", "status": "no_qualified_playback_window",
                }
            if blocked_counts:
                playback["blocked_sample_counts"] = dict(blocked_counts)
            if self.rows and last_blocked == len(self.rows) - 1:
                playback["reason"] = "Playback was blocked at the final observation"
                playback["terminal_blocked_reason"] = self.rows[-1].get("blocked_reason")
            # These GStreamer pad counters are process-wide. Other video in the
            # Servo process can contribute. Sink counts and native frame events are separate.
            playback["native_d3d11"] = {
                "scope": "servo_process",
                "decode": buffer_evidence(native_windows, D3D11_DECODER_COUNTERS),
                "conversion": buffer_evidence(native_windows, (D3D11_CONVERT_COUNTER,)),
                "gpu_path": gpu_evidence(native_windows),
            }
            if self.angle_direct or any(
                key in row["native_buffers"] for row in self.rows for key in ANGLE_COUNTERS
            ):
                playback["native_d3d11"]["angle_direct"] = angle_direct_evidence(native_windows)
                playback["native_d3d11"]["angle_copy"] = angle_direct_evidence(native_windows, copied=True)
            if any(ANGLE_CONVERTER_COUNTER in row["native_buffers"] for row in self.rows):
                playback["native_d3d11"]["angle_converter_texture"] = angle_converter_evidence(native_windows)
            if self.video_timing:
                playback["native_video_timing"] = native_video_timing_evidence(
                    native_windows[0] if native_windows else [],
                    enabled=self.configuration.get("videoTiming") is True,
                    probe_complete=self.ended and not self.errors,
                    d3d11_decode=playback["native_d3d11"]["decode"]["status"] == SUSTAINED_BUFFER_OUTPUT,
                )
        return playback
