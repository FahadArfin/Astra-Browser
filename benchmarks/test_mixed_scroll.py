"""Check the ten-tab scroll evidence without running a fixture server."""

from threading import Lock
from types import SimpleNamespace
import unittest

import runner


class MixedScrollTests(unittest.TestCase):
    def setUp(self):
        self.fixtures = runner.Fixtures.__new__(runner.Fixtures)
        self.fixtures.http = SimpleNamespace(server_port=51400)
        self.fixtures.lock = Lock()
        self.fixtures.events = []
        self.feed = "/trial/active-feed-0"
        self.docs = "/trial/active-docs-1"
        self.urls = [f"http://127.0.0.1:51400{path}" for path in (self.feed, self.docs)]

    def test_only_current_run_scroll_events_inside_sampling_count(self):
        self.fixtures.events = [
            (9.5, self.feed, {"type": "scroll"}),
            (10.5, self.feed, {"type": "scroll"}),
            (11, self.docs, {"type": "frame"}),
            (11.5, self.feed, {"type": "scroll"}),
            (12, "/other-trial/active-feed-0", {"type": "scroll"}),
            (12.5, self.feed, {"type": "scroll"}),
            (13.5, self.feed, {"type": "scroll"}),
        ]
        self.assertEqual(self.fixtures.scroll_coverage(self.urls, 10, 13), {
            "feed-0": {"beacons": 3, "max_gap_seconds": 1},
        })

    def test_coverage_includes_other_tabs_and_both_sampling_boundaries(self):
        self.fixtures.events = [
            (10.5, self.feed, {"type": "scroll"}),
            (12.5, self.docs, {"type": "scroll"}),
        ]
        self.assertEqual(self.fixtures.scroll_coverage(self.urls, 10, 13), {
            "feed-0": {"beacons": 1, "max_gap_seconds": 2.5},
            "docs-1": {"beacons": 1, "max_gap_seconds": 2.5},
        })

    def test_mixed_recipe_records_scroll_thresholds(self):
        args = SimpleNamespace(seconds=None, settle=0, interval=1, timeout=5, unoccluded=False)
        _, mixed_recipe = runner.condition(args, runner.SCENARIOS["ten-mixed"], {})
        _, idle_recipe = runner.condition(args, runner.SCENARIOS["ten-idle"], {})
        self.assertEqual(mixed_recipe["scroll_min_beacons"], 2)
        self.assertEqual(mixed_recipe["scroll_max_gap_seconds"], 2)
        self.assertNotIn("scroll_max_gap_seconds", idle_recipe)


if __name__ == "__main__":
    unittest.main()
