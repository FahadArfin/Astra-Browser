"""Check that playback comparisons require positive overlap on one physical GPU node."""

from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

with patch.object(sys, "path", [str(Path(__file__).resolve().parent), *sys.path]):
    import playback_contention as contention

from counters import WindowsMetrics


def trial(condition, *, browser_node=0, load_node=0, sample_count=2, visible=True):
    gpu = {"adapter_luid": 782, "physical_node": browser_node}
    load = {"adapter_luid": 782, "physical_node": load_node}
    result = {
        "condition": condition,
        "samples": [{
            "browser_video_engines": [gpu],
            "render_engines": [load] if condition == "d3d11-render" else [],
            "window_bounds": [0, 0, 1280, 800],
            "owned_foreground": visible,
        } for _ in range(sample_count)],
        "visible": True,
        "size": [1920, 1080],
        "foreground": {
            "wall_seconds": 4, "non_dropped_fps": 59, "dropped_frames": 4,
            "waiting_events": 1, "speed": .95,
        },
        "checks": {"stable_d3d11_platform_decoder": True, "frames": False},
        "render": {"adapter_luid": 782} if condition == "d3d11-render" else None,
        "graceful_exit": True,
        "fixture_user_agent": "Runtime under test",
        "background_process_counts": {},
        "presentation_interval_p95_ms": 19,
    }
    contention.evaluate(result)
    return result


class PlaybackContentionTests(unittest.TestCase):
    def test_valid_pair_preserves_waits_and_drops_even_if_playback_frame_check_failed(self):
        baseline = trial("baseline")
        loaded = trial("d3d11-render")
        loaded["foreground"]["dropped_frames"] = 20
        result = contention.compare(baseline, loaded)
        self.assertTrue(result["valid"])
        self.assertEqual(result["delta"]["dropped_frames"], 16)
        self.assertIsNone(result["delta"]["dedicated_vram_bytes"])

    def test_same_luid_requires_same_physical_node(self):
        result = trial("d3d11-render", load_node=1)
        self.assertFalse(result["valid"])
        self.assertEqual(result["same_gpu_concurrent_samples"], 0)

    def test_one_sample_or_background_window_is_incomplete(self):
        self.assertFalse(trial("d3d11-render", sample_count=1)["valid"])
        self.assertFalse(trial("d3d11-render", visible=False)["valid"])

    def test_matching_overlap_cannot_be_compared_across_different_gpu_nodes(self):
        baseline = trial("baseline", browser_node=1)
        loaded = trial("d3d11-render")
        self.assertFalse(contention.compare(baseline, loaded)["valid"])

    def test_active_engine_parser_preserves_adapter_and_node_and_scopes_pids(self):
        metrics = object.__new__(WindowsMetrics)
        metrics._gpu = Mock(_has_baseline=True)
        metrics._gpu._array.return_value = [
            ("pid_5_luid_0x2_0x123_phys_3_eng_0_engtype_Video_Codec", 5.0),
            ("pid_6_luid_0x2_0x123_phys_3_eng_0_engtype_3D", 8.0),
            ("pid_5_luid_0x2_0x123_phys_3_eng_0_engtype_3D", 0.0),
            ("pid_5_luid_0x2_0x123_phys_3_eng_0_engtype_3D", None),
        ]
        result = metrics.active_gpu_engines([5])
        self.assertEqual(result, [{"pid": 5, "adapter_luid": (2 << 32) | 0x123,
                                   "physical_node": 3, "kind": "videocodec", "percent": 5.0}])
