"""Offline regressions for the public Kick benchmark."""
from types import SimpleNamespace
import unittest
from unittest.mock import Mock

import runner


class KickLiveTests(unittest.TestCase):
    channel = "https://kick.com/example"
    resolution = (1920, 1080)

    def player(self, **changes):
        return {
            "playerId": "player", "pageVisible": True, "live": True, "width": 1920, "height": 1080,
            "paused": False, "seeking": False, "time": 10, "frames": 100, "dropped": 4, **changes,
        }

    def interval(self, **changes):
        after = self.player(**{"time": 11, "frames": 130, "dropped": 6, **changes})
        return runner.kick_playback_interval(self.player(), after, self.resolution)

    def test_media_clock_and_non_dropped_frames_advance(self):
        self.assertEqual(self.interval(), (1, 28))

    def test_excludes_other_players_unverified_timelines_and_wrong_resolution(self):
        for changes in ({"playerId": "other"}, {"playerId": None}, {"pageVisible": False},
                        {"paused": True}, {"seeking": True}, {"live": False}, {"width": 1280}):
            with self.subTest(changes=changes):
                self.assertIsNone(self.interval(**changes))

    def test_excludes_missing_reset_and_non_advancing_counters(self):
        for changes in ({"time": 10}, {"time": None}, {"frames": None}, {"dropped": None},
                        {"frames": 99}, {"dropped": 3}, {"dropped": 34}):
            with self.subTest(changes=changes):
                self.assertIsNone(self.interval(**changes))

    def test_kick_trial_requires_direct_public_channel_url(self):
        scenario = runner.SCENARIOS["kick-live"]
        args = SimpleNamespace(kick_url=self.channel)
        self.assertEqual(runner.fixture_urls(args, None, scenario, "trial"), ([], [self.channel]))
        for url in ("https://kick.com/example/videos", "https://kick.com/example?session=1",
                    "https://kick.com/example#clip", "https://kick.com:443/example",
                    "https://user@kick.com/example", "https://kick.com.example/example"):
            args.kick_url = url
            with self.subTest(url=url), self.assertRaisesRegex(runner.Unsupported, "public HTTPS Kick channel"):
                runner.fixture_urls(args, None, scenario, "trial")

    def test_probe_does_not_request_browser_user_activation(self):
        protocol = Mock()
        runner.video_state(protocol, {self.channel: "target"}, observe_only=True)
        args, kwargs = protocol.evaluate.call_args
        self.assertEqual(args[0], "target")
        self.assertIn(self.channel, args[1])
        self.assertEqual(kwargs, {"user_gesture": False})


if __name__ == "__main__":
    unittest.main()
