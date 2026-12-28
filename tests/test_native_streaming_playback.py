"""Offline checks for the native streaming probe's numeric telemetry."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time
import unittest

from native_streaming_support.playback import (
    MAX_JS_RUNTIME_ROWS,
    SUSTAINED_BUFFER_OUTPUT,
    Probe,
    heap_optimization_observed,
    normalize,
    normalize_memory,
)


START = {"event": "start", "muted": True}
END = {"event": "end"}
ANGLE = {"angleDirectUnlocks": 10, "angleLocalCopies": 0, "angleDirectFallbacks": 0}
HEAP_OPTIMIZATION = {
    "event": "heapOptimization",
    "status": "complete",
    "apiSuccess": True,
    "elapsedMs": 10000,
    "durationMicros": 250,
    "committedBytesBefore": 10_000_000,
    "committedBytesAfter": 10_100_000,
    "win32Error": None,
}
RUNTIME_BYTES = {
    "jsGcHeapUsed": 11,
    "jsGcHeapUnused": 12,
    "jsGcHeapAdmin": 13,
    "jsGcHeapDecommitted": 14,
    "jsMallocHeap": 15,
    "jsNonHeap": 16,
}
MEMORY = {
    "event": "memory",
    "source": "servo",
    "unit": "bytes",
    "status": "partial",
    "elapsedMs": 100,
    "collectionMs": 5,
    "jsRuntimesReported": 4,
    "bytes": {"jsGcHeapUsed": 100},
}


def runtime(kind="window", **overrides):
    return {
        "kind": kind,
        "nurseryCapacityBytes": 1024,
        "majorGcCount": 1,
        "minorGcCount": 3,
        "bytes": RUNTIME_BYTES.copy(),
        **overrides,
    }


def playing_sample(index, counters, **probe_fields):
    return normalize({
        "event": "sample",
        "elapsedMs": index * 1000,
        "expectedDocument": True,
        "blocked": False,
        "primary": True,
        "nativeBuffers": counters,
        "video": {
            "paused": False, "ended": False, "muted": True, "seeking": False,
            "readyState": 4, "width": 1280, "height": 720, "currentTime": index,
            "totalVideoFrames": index * 30, "droppedVideoFrames": 0,
        },
        **probe_fields,
    }, False, index)


class PlaybackExperimentTests(unittest.TestCase):
    def test_legacy_playback_accepts_missing_angle_counters(self):
        probe = Probe(None, gecko=False)
        probe.rows = [playing_sample(index, {}) for index in range(1, 5)]
        result = probe.result()
        self.assertEqual(result["status"], "video_progress_observed")
        self.assertEqual(result["servo_sink_non_dropped_frames_per_second"], 30)
        self.assertNotIn("approx_presented_fps", result)
        self.assertNotIn("native_frames", result)
        self.assertNotIn("angle_direct", result["native_d3d11"])
        probe.angle_direct = True
        self.assertEqual(probe.result()["native_d3d11"]["angle_direct"]["status"],
                         "counters_unavailable")

    def test_copied_control_rejects_a_mixed_route(self):
        probe = Probe(None, gecko=False)
        probe.rows = [
            playing_sample(index, {**ANGLE, "angleLocalCopies": 20 * index})
            for index in range(1, 5)
        ]
        native = probe.result()["native_d3d11"]
        self.assertEqual(native["angle_copy"]["status"], SUSTAINED_BUFFER_OUTPUT)
        self.assertNotEqual(native["angle_direct"]["status"], SUSTAINED_BUFFER_OUTPUT)
        probe.rows[-1]["native_buffers"]["angleDirectUnlocks"] += 1
        self.assertNotEqual(probe.result()["native_d3d11"]["angle_copy"]["status"], SUSTAINED_BUFFER_OUTPUT)

    def test_direct_texture_unlocks_must_advance_across_the_verified_window(self):
        probe = Probe(None, gecko=False, angle_direct=True)
        probe.rows = [
            playing_sample(index, {**ANGLE, "angleDirectUnlocks": index * 30})
            for index in range(1, 5)
        ]
        evidence = probe.result()["native_d3d11"]["angle_direct"]
        self.assertEqual(evidence["status"], SUSTAINED_BUFFER_OUTPUT)
        self.assertEqual(evidence["buffers_per_interval"], {"angleDirectUnlocks": [30, 30, 30]})
        self.assertEqual(evidence["sample_elapsed_ms"], [1000, 2000, 3000, 4000])

        # An earlier valid window cannot attest to a later mode switch.
        for changes in (
            {"angleDirectUnlocks": 120}, {"angleLocalCopies": 1},
            {"angleDirectFallbacks": 1}, {"angleLocalCopies": True},
            {"angleDirectFallbacks": "private text"}, {"angleDirectUnlocks": 2**53},
        ):
            with self.subTest(changes=changes):
                last = playing_sample(5, {**ANGLE, "angleDirectUnlocks": 150, **changes})
                probe.rows.append(last)
                self.assertNotEqual(probe.result()["native_d3d11"]["angle_direct"]["status"],
                                    SUSTAINED_BUFFER_OUTPUT)
                probe.rows.pop()

    def read_heap_optimization(self, *events):
        with TemporaryDirectory() as tmp:
            source = Path(tmp) / "playback.jsonl"
            source.write_text("".join(json.dumps(row) + "\n" for row in (START, *events, END)),
                              encoding="utf-8")
            probe = Probe(source, gecko=False)
            probe.read(time.perf_counter(), final=True)
            return probe.heap_optimization

    def test_heap_report_keeps_only_fixed_fields_and_does_not_require_savings(self):
        event = self.read_heap_optimization({**HEAP_OPTIMIZATION, "details": "private text"})
        self.assertEqual(event, {
            "status": "complete",
            "api_success": True,
            "elapsed_ms": 10000,
            "duration_micros": 250,
            "committed_bytes_before": 10_000_000,
            "committed_bytes_after": 10_100_000,
            "win32_error": None,
        })
        self.assertTrue(heap_optimization_observed(event))
        self.assertIsNone(self.read_heap_optimization())
        self.assertFalse(heap_optimization_observed({}))

    def test_heap_report_rejects_duplicate_success_and_invalid_evidence(self):
        with self.assertRaisesRegex(ValueError, "Duplicate Servo heap optimization"):
            self.read_heap_optimization(HEAP_OPTIMIZATION, HEAP_OPTIMIZATION)
        for changes in (
            {"status": "thread_unavailable"}, {"apiSuccess": False}, {"apiSuccess": 1},
            {"elapsedMs": 7999}, {"durationMicros": True}, {"committedBytesBefore": None},
            {"committedBytesAfter": 2**53},
        ):
            with self.subTest(changes=changes):
                event = self.read_heap_optimization({**HEAP_OPTIMIZATION, **changes})
                self.assertFalse(heap_optimization_observed(event))


class NativeFrameCounterTests(unittest.TestCase):
    def test_only_complete_u64_observations_are_normalized(self):
        counters = {"published": 2**64 - 1, "acquired": 0, "repeated": 4, "hostPaints": 8}
        row = {"event": "sample", "nativeFrames": {**counters, "url": "https://example.test/private"}}
        self.assertEqual(normalize(row, False, 0)["native_frames"], counters)
        self.assertNotIn("native_frames", normalize(row, True, 0))
        self.assertNotIn("native_frames", normalize({"event": "sample"}, False, 0))
        for invalid in (
            None, [], {"published": 1, "acquired": 1, "repeated": 0},
            {**counters, "published": 2**64}, {**counters, "acquired": True},
            {**counters, "repeated": 0.0}, {**counters, "hostPaints": -1},
        ):
            with self.subTest(invalid=invalid):
                self.assertIsNone(normalize({**row, "nativeFrames": invalid}, False, 0)["native_frames"])

    def test_reports_independent_interval_rates_using_the_probe_clock(self):
        probe = Probe(None, gecko=False)
        # The malformed pre-roll falls outside the selected playback window.
        probe.rows = [playing_sample(0, {}, nativeFrames=None)] + [
            playing_sample(index, {}, elapsedMs=stamp, nativeFrames={
                "published": published, "acquired": acquired, "repeated": repeated, "hostPaints": paints,
            })
            for index, (stamp, published, acquired, repeated, paints) in enumerate((
                (1000, 100, 90, 3, 120), (1800, 124, 106, 3, 160),
                (2800, 124, 106, 13, 210), (4300, 154, 130, 16, 270),
            ), 1)
        ]
        result = probe.result()
        self.assertEqual(result["status"], "video_progress_observed")
        self.assertEqual(result["servo_sink_non_dropped_frames_per_second"], 27.27)
        self.assertEqual(result["native_frames"], {
            "scope": "servo_process", "status": "observed",
            "intervals": [
                {
                    "start_elapsed_ms": 1000, "end_elapsed_ms": 1800,
                    "delta": {"published": 24, "acquired": 16, "repeated": 0, "hostPaints": 40},
                    "observed_per_second": {"published": 30, "acquired": 20, "repeated": 0, "hostPaints": 50},
                },
                {
                    "start_elapsed_ms": 1800, "end_elapsed_ms": 2800,
                    "delta": {"published": 0, "acquired": 0, "repeated": 10, "hostPaints": 50},
                    "observed_per_second": {"published": 0, "acquired": 0, "repeated": 10, "hostPaints": 50},
                },
                {
                    "start_elapsed_ms": 2800, "end_elapsed_ms": 4300,
                    "delta": {"published": 30, "acquired": 24, "repeated": 3, "hostPaints": 60},
                    "observed_per_second": {"published": 20, "acquired": 16, "repeated": 2, "hostPaints": 40},
                },
            ],
        })

    def test_rejects_missing_malformed_and_decreasing_counters_inside_the_window(self):
        probe = Probe(None, gecko=False)
        counters = {"published": 100, "acquired": 80, "repeated": 10, "hostPaints": 200}
        for sample_fields in (
            {}, {"nativeFrames": None},
            *({"nativeFrames": {**counters, key: value - 1}} for key, value in counters.items()),
        ):
            with self.subTest(sample_fields=sample_fields):
                probe.rows = [
                    playing_sample(1, {}, nativeFrames=counters),
                    playing_sample(2, {}, **sample_fields),
                    playing_sample(3, {}, nativeFrames=counters),
                    playing_sample(4, {}, nativeFrames=counters),
                ]
                result = probe.result()
                self.assertEqual(result["status"], "video_progress_observed")
                self.assertEqual(result["native_frames"]["status"], "invalid_counters")
                self.assertNotIn("intervals", result["native_frames"])

    def test_gecko_keeps_the_existing_rate(self):
        probe = Probe(None, gecko=True)
        probe.rows = [normalize({
            "elapsed_ms": index * 1000, "width": 1280, "height": 720,
            "playing": True, "expected_document": True, "has_video": True,
            "media_time_seconds": index, "total_frames": index * 30, "dropped_frames": 0,
        }, True, index) for index in range(1, 5)]
        result = probe.result()
        self.assertEqual(result["approx_presented_fps"], 30)
        self.assertNotIn("servo_sink_non_dropped_frames_per_second", result)
        self.assertNotIn("native_frames", result)


class MemorySummaryTests(unittest.TestCase):
    def test_startup_collection_requires_complete_consistent_observations(self):
        def group(*rows):
            report = normalize_memory({**MEMORY, "jsRuntimeBreakdown": list(rows)})
            return report["js_runtime_summary"]["window"]

        ran = runtime(startupGcCount=1, startupGcMicros=2500)
        off = runtime(startupGcCount=0, startupGcMicros=0)
        self.assertEqual(group(ran, ran, off)["startup_gc_micros"], 5000)
        self.assertEqual(group(ran, off)["startup_gc_count"], 1)
        for other in (runtime(), runtime(startupGcCount=0, startupGcMicros=15),
                      runtime(startupGcCount=True, startupGcMicros=0),
                      runtime(startupGcCount=2, startupGcMicros=0)):
            self.assertNotIn("startup_gc_count", group(ran, other))

    def test_probe_propagates_only_fixed_runtime_totals(self):
        memory = {
            **MEMORY,
            "jsRuntimeBreakdown": [
                runtime(url="https://example.test/private"),
                runtime("shared-worker", bytes={**RUNTIME_BYTES, "worker name": 99}),
                runtime(majorGcCount=2, runtimeId="private-runtime"),
                runtime("https://example.test/unknown"),
            ],
        }
        events = [{"event": "start", "muted": True}, memory, {"event": "end"}]
        with TemporaryDirectory() as tmp:
            source = Path(tmp) / "playback.jsonl"
            source.write_text("".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")
            probe = Probe(source, gecko=False)
            probe.read(time.perf_counter(), final=True)
            self.assertTrue(probe.ended)
            self.assertEqual(probe.memory, {
                "process_heap_bytes": None,
                "status": "partial",
                "elapsed_ms": 100,
                "collection_ms": 5,
                "js_runtimes_reported": 4,
                "bytes": {"jsGcHeapUsed": 100},
                "js_runtime_summary": {
                    "window": {
                        "runtime_count": 2,
                        "nursery_capacity_bytes": 2048,
                        "major_gc_count": 3,
                        "minor_gc_count": 6,
                        "bytes": {key: value * 2 for key, value in RUNTIME_BYTES.items()},
                    },
                    "shared-worker": {
                        "runtime_count": 1,
                        "nursery_capacity_bytes": 1024,
                        "major_gc_count": 1,
                        "minor_gc_count": 3,
                        "bytes": RUNTIME_BYTES,
                    },
                },
            })

    def test_legacy_missing_and_invalid_optional_data_keep_existing_report(self):
        expected = normalize_memory(MEMORY)
        self.assertNotIn("js_runtime_summary", expected)
        for value in (
            None,
            {},
            [],
            [runtime()] * (MAX_JS_RUNTIME_ROWS + 1),
            [
                "private text",
                runtime(kind=[]),
                runtime(bytes={}),
                runtime(nurseryCapacityBytes=True),
                runtime(nurseryCapacityBytes=2**32),
                runtime(majorGcCount=2.0),
                runtime(minorGcCount=-1),
                runtime(bytes={**RUNTIME_BYTES, "jsGcHeapUsed": 2**53}),
            ],
        ):
            with self.subTest(shape=type(value).__name__):
                self.assertEqual(normalize_memory({**MEMORY, "jsRuntimeBreakdown": value}), expected)

    def test_summary_omits_totals_larger_than_the_safe_integer_limit(self):
        summary = normalize_memory({
            **MEMORY,
            "jsRuntimeBreakdown": [
                runtime("other-worker", bytes={**RUNTIME_BYTES, "jsGcHeapUsed": 2**53 - 1}),
                runtime("other-worker"),
                runtime("other-worker", minorGcCount=False),
            ],
        })["js_runtime_summary"]["other-worker"]
        self.assertEqual(summary["runtime_count"], 2)
        self.assertNotIn("jsGcHeapUsed", summary["bytes"])
        self.assertEqual(summary["bytes"]["jsGcHeapUnused"], 24)

    def test_same_frame_hits_is_an_optional_numeric_servo_counter(self):
        baseline = {"event": "sample", "nativeBuffers": {"d3d11Interop": 5}}
        self.assertIsNone(normalize(baseline, False, 0)["native_buffers"]["sameFrameHits"])
        for value, expected in ((0, 0), (7, 7), (False, None), ("7", None), (-1, None)):
            with self.subTest(value=value):
                row = {**baseline, "nativeBuffers": {"d3d11Interop": 5, "sameFrameHits": value}}
                counters = normalize(row, False, 0)["native_buffers"]
                self.assertEqual(counters["sameFrameHits"], expected)
                self.assertEqual(counters["d3d11Interop"], 5)
        self.assertIsNone(normalize(baseline, True, 0)["native_buffers"])

    def test_network_buffer_counters_keep_only_recognized_safe_numbers(self):
        baseline = {"event": "sample"}
        valid = {
            **baseline,
            "networkBuffers": {
                "streamedResponses": 1,
                "streamedBytes": 123, "discardedOversizedReplays": 9,
                "url": "https://example.test/private",
            },
        }
        self.assertNotIn("network_buffers", normalize(baseline, False, 0))
        self.assertNotIn("network_buffers", normalize(valid, True, 0))
        self.assertEqual(
            normalize(valid, False, 0)["network_buffers"],
            {"streamedResponses": 1, "streamedBytes": 123, "discardedOversizedReplays": 9},
        )
        partial = {
            **baseline,
            "networkBuffers": {"streamedResponses": 0, "streamedBytes": 2**53},
        }
        self.assertEqual(normalize(partial, False, 0)["network_buffers"], {"streamedResponses": 0})
        for counters in (None, [1, 123], {"streamedResponses": True, "streamedBytes": -1}):
            row = normalize({**baseline, "networkBuffers": counters}, False, 0)
            self.assertNotIn("network_buffers", row)

    def test_append_memory_counters_are_optional_and_typed(self):
        baseline = {"event": "sample"}
        unbounded = {
            **baseline,
            "appendMemory": {
                "retainedBytes": 0, "peakRetainedBytes": 8192,
                "limitBytes": None, "rejectedAppends": 0,
                "url": "https://example.test/private",
            },
        }
        self.assertNotIn("append_memory", normalize(baseline, False, 0))
        self.assertNotIn("append_memory", normalize(unbounded, True, 0))
        self.assertEqual(normalize(unbounded, False, 0)["append_memory"], {
            "retainedBytes": 0, "peakRetainedBytes": 8192,
            "limitBytes": None, "rejectedAppends": 0,
        })
        partial = {**baseline, "appendMemory": {
            "retainedBytes": True, "peakRetainedBytes": 2**53,
            "limitBytes": 1048576, "rejectedAppends": -1,
        }}
        self.assertEqual(normalize(partial, False, 0)["append_memory"], {"limitBytes": 1048576})
        for counters in (None, [], {"retainedBytes": "0"}, {"limitBytes": None}):
            row = normalize({**baseline, "appendMemory": counters}, False, 0)
            self.assertNotIn("append_memory", row)


if __name__ == "__main__":
    unittest.main()
