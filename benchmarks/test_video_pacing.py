"""Regression coverage for pacing from non-overlapping video callback samples."""

from types import SimpleNamespace
import unittest

from runner import SCENARIOS, condition, video_sample


def playing(history=(), dropped=3):
    return {"paused": False, "width": 1920, "height": 1080, "dropped": dropped,
            "history": list(history)}


def regular_history():
    return [(10 * frame, frame) for frame in range(1, 16)]


class VideoPacingTests(unittest.TestCase):
    def test_reports_worst_player_p95_without_hiding_a_slow_interval(self):
        low_latency = regular_history()
        uneven = low_latency[:-1] + [(220, 15)]
        sample = video_sample({"a": playing(low_latency), "b": playing(uneven)}, {})
        self.assertEqual(sample["video_frame_interval_p95_ms"], 80)
        self.assertAlmostEqual(sample["presented_video_fps"], 1000 * 14 / 210)

    def test_requires_fresh_data_for_every_player(self):
        first = {"a": playing(dropped=1), "b": playing(dropped=2)}
        current = {"a": playing(regular_history()), "b": playing()}
        sample = video_sample(current, first)
        self.assertIsNone(sample["video_frame_interval_p95_ms"])
        self.assertIsNone(sample["presented_video_fps"])
        self.assertEqual(sample["dropped_video_frames"], 3)

    def test_skipped_callbacks_still_count_toward_present_rate(self):
        history = regular_history() + [(250, 25)]
        sample = video_sample({"a": playing(history)}, {})
        self.assertEqual(sample["video_frame_interval_p95_ms"], 10)
        self.assertEqual(sample["presented_video_fps"], 100)

    def test_skipped_callbacks_do_not_satisfy_pacing_coverage(self):
        history = regular_history()[:-1] + [(240, 24)]
        sample = video_sample({"a": playing(history)}, {})
        self.assertIsNone(sample["video_frame_interval_p95_ms"])
        self.assertEqual(sample["presented_video_fps"], 100)

    def test_reset_frame_counter_invalidates_window(self):
        history = regular_history() + [(170, 1), (180, 17)]
        sample = video_sample({"a": playing(history)}, {})
        self.assertIsNone(sample["video_frame_interval_p95_ms"])
        self.assertIsNone(sample["presented_video_fps"])

    def test_only_media_recipes_version_pacing_measurement(self):
        args = SimpleNamespace(kick_url=None, seconds=None, settle=2, interval=1, timeout=10,
                               stream_resolution=(1920, 1080), unoccluded=False)
        self.assertEqual(condition(args, SCENARIOS["kick-live"], {})[1]["video_pacing_contract"], 2)
        self.assertNotIn("video_pacing_contract", condition(args, SCENARIOS["empty"], {})[1])


if __name__ == "__main__":
    unittest.main()
