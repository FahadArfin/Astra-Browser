"""Offline checks for the native streaming probe's numeric telemetry."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time
import unittest

from native_streaming_support.playback import (
    MAX_JS_RUNTIME_ROWS,
    Probe,
    normalize,
    normalize_memory,
)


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


class MemorySummaryTests(unittest.TestCase):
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
                "streamedBytes": 123,
                "url": "https://example.test/private",
            },
        }
        self.assertNotIn("network_buffers", normalize(baseline, False, 0))
        self.assertNotIn("network_buffers", normalize(valid, True, 0))
        self.assertEqual(
            normalize(valid, False, 0)["network_buffers"],
            {"streamedResponses": 1, "streamedBytes": 123},
        )
        partial = {
            **baseline,
            "networkBuffers": {"streamedResponses": 0, "streamedBytes": 2**53},
        }
        self.assertEqual(normalize(partial, False, 0)["network_buffers"], {"streamedResponses": 0})
        for counters in (None, [1, 123], {"streamedResponses": True, "streamedBytes": -1}):
            row = normalize({**baseline, "networkBuffers": counters}, False, 0)
            self.assertNotIn("network_buffers", row)


if __name__ == "__main__":
    unittest.main()
