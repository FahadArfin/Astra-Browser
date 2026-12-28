"""Offline checks for the streaming targets recorded in benchmark manifests."""

from types import SimpleNamespace
import unittest

import runner


def stream_condition(name, resolution=(1920, 1080)):
    args = SimpleNamespace(
        youtube_url="https://www.youtube.com/watch?v=abcdefghijk",
        twitch_url="https://www.twitch.tv/example",
        kick_url="https://kick.com/example",
        stream_resolution=resolution,
        seconds=None,
        settle=5,
        interval=1,
        timeout=15,
        unoccluded=False,
    )
    return runner.condition(args, runner.SCENARIOS[name], {})


class MediaConditionTests(unittest.TestCase):
    def test_youtube_4k_target_ignores_the_livestream_resolution_override(self):
        default_id, default = stream_condition("youtube-4k60")
        override_id, override = stream_condition("youtube-4k60", (1280, 720))

        self.assertEqual(default["stream_resolution"], (3840, 2160))
        self.assertEqual(default["minimum_presented_fps"], 55)
        self.assertEqual(override, default)
        self.assertEqual(override_id, default_id)

    def test_youtube_1440p_and_4k_targets_have_distinct_conditions(self):
        four_k_id, _ = stream_condition("youtube-4k60")
        quad_hd_id, quad_hd = stream_condition("youtube-1440p60")

        self.assertEqual(quad_hd["stream_resolution"], (2560, 1440))
        self.assertEqual(quad_hd["minimum_presented_fps"], 55)
        self.assertNotEqual(quad_hd_id, four_k_id)

    def test_live_targets_still_record_the_configured_dimensions(self):
        for name in ("twitch-live", "kick-live", "simultaneous-streams"):
            with self.subTest(scenario=name):
                default_id, _ = stream_condition(name)
                override_id, override = stream_condition(name, (1280, 720))

                self.assertEqual(override["stream_resolution"], (1280, 720))
                self.assertNotIn("minimum_presented_fps", override)
                self.assertNotEqual(override_id, default_id)


if __name__ == "__main__":
    unittest.main()
