"""Offline contract checks for the simultaneous livestream workload."""

from hashlib import sha256
import json
import unittest

import runner


class SimultaneousStreamsTests(unittest.TestCase):
    urls = ("https://twitch.example/live", "https://kick.example/live")

    @staticmethod
    def player(time, frames, dropped=0, *, paused=False, live=True):
        return {"time": time, "frames": frames, "dropped": dropped, "paused": paused, "live": live}

    def check_interval(self, before, after):
        return runner.simultaneous_streams_advanced(
            dict(zip(self.urls, before)), dict(zip(self.urls, after)), self.urls
        )

    def test_both_live_players_advance_clock_and_frames_in_same_interval(self):
        before = [self.player(10, 100), self.player(20, 300, 4)]
        after = [self.player(11, 160), self.player(21, 331, 5)]
        self.assertTrue(self.check_interval(before, after))

    def test_alternating_advancement_does_not_verify_a_shared_interval(self):
        first = [self.player(10, 100), self.player(20, 300)]
        middle = [self.player(11, 160), self.player(20, 300)]
        last = [self.player(11, 160), self.player(21, 330)]
        self.assertFalse(self.check_interval(first, middle))
        self.assertFalse(self.check_interval(middle, last))

    def test_missing_paused_or_nonlive_player_excludes_the_interval(self):
        before = [self.player(10, 100), self.player(20, 300)]
        for kick in (None, self.player(21, 330, paused=True), self.player(21, 330, live=False)):
            with self.subTest(kick=kick):
                self.assertFalse(self.check_interval(before, [self.player(11, 160), kick]))

    def test_unavailable_reset_or_fully_dropped_frames_exclude_the_interval(self):
        before = [self.player(10, 100), self.player(20, 300, 4)]
        for kick in (self.player(21, None), self.player(21, 330, None), self.player(21, 30, 0),
                     self.player(21, 330, 0), self.player(21, 330, 34), self.player(21, 300, 4)):
            with self.subTest(kick=kick):
                self.assertFalse(self.check_interval(before, [self.player(11, 160), kick]))

    def test_qualification_changes_only_the_simultaneous_streams_condition(self):
        args = runner.parse_args(["--twitch-url", self.urls[0], "--kick-url", self.urls[1]])
        key, recipe = runner.condition(args, runner.SCENARIOS["simultaneous-streams"], {})
        self.assertEqual(recipe.pop("media_progress"), "shared-sample-interval")
        legacy_key = sha256(json.dumps(recipe, sort_keys=True).encode()).hexdigest()[:16]
        self.assertNotEqual(key, legacy_key)
        for name in ("twitch-live", "kick-live", "youtube-4k60", "live-plus-social"):
            with self.subTest(scenario=name):
                _, single = runner.condition(args, runner.SCENARIOS[name], {})
                self.assertNotIn("media_progress", single)


if __name__ == "__main__":
    unittest.main()
