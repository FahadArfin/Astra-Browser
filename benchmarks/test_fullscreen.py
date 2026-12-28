"""Bounds checks for the fullscreen benchmark's production action."""

import unittest
from unittest.mock import Mock, call, patch

import runner


class FullscreenTests(unittest.TestCase):
    def setUp(self):
        self.job = Mock()
        self.protocol = Mock()
        self.windowed = (-1500, 100, 1280, 800)
        self.fullscreen = (-1920, 0, 1920, 1080)
        self.info = {
            "browser": "Astra",
            "tabs": {"fixture": "target"},
            "window_bounds": self.windowed,
            "fullscreen_monitor_bounds": self.fullscreen,
            "actions": 0,
        }
        self.events = {}

    def run_step(self, cycle, before, *observed):
        self.job.api.bounds.side_effect = [before, *observed]

        def poll_bounds(poll, seconds):
            return any(poll() for _ in observed)

        with (patch.object(runner, "wait_for", side_effect=poll_bounds),
              patch.object(runner.time, "perf_counter", side_effect=[10, 10.125])):
            runner.active_action(
                runner.SCENARIOS["fullscreen"], self.protocol, self.job, 100, None, self.info, self.events, cycle,
            )

    def test_astra_counts_two_full_cycles_on_a_monitor_with_negative_coordinates(self):
        resized = (-1550, 40, 1600, 900)
        for cycle in (0, 2):
            self.run_step(cycle, self.windowed, resized, self.fullscreen)
            self.run_step(cycle + 1, self.fullscreen, resized, self.windowed)
        self.assertEqual(self.job.key.call_args_list, [call(100, 0x7A)] * 4)
        self.assertEqual(self.info["actions"], 4)
        self.assertEqual(self.events["fullscreen_transition_ms"], [125.0] * 4)

    def test_resize_without_entering_fullscreen_does_not_count(self):
        with self.assertRaisesRegex(runner.Unsupported, "did not reach its fullscreen monitor bounds"):
            self.run_step(0, self.windowed, (-1800, 0, 1920, 1080))
        self.assertEqual(self.info["actions"], 0)
        self.assertFalse(self.events)

    def test_exit_must_restore_the_window_position_as_well_as_the_size(self):
        self.info["browser"] = "Chrome"
        self.run_step(0, self.windowed, self.fullscreen)
        with self.assertRaisesRegex(runner.Unsupported, "did not reach its original window bounds"):
            self.run_step(1, self.fullscreen, (-1450, 150, 1280, 800))
        self.assertEqual(self.protocol.fullscreen.call_args_list, [call("target", True), call("target", False)])
        self.assertEqual(self.info["actions"], 1)
        self.assertEqual(self.events["fullscreen_transition_ms"], [125.0])

    def test_unexpected_starting_bounds_fail_before_dispatch(self):
        with self.assertRaisesRegex(runner.Unsupported, "before the transition"):
            self.run_step(0, self.fullscreen)
        self.job.key.assert_not_called()
        self.protocol.fullscreen.assert_not_called()
        self.assertFalse(self.events)


if __name__ == "__main__":
    unittest.main()
