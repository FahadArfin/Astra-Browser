"""Endurance monitoring must distinguish native selection from a rendered frame."""

import sys
import unittest
from threading import Lock
from types import SimpleNamespace
from unittest.mock import Mock, patch
from urllib.parse import urlsplit

if sys.platform == "win32":
    import runner


@unittest.skipUnless(sys.platform == "win32", "Windows benchmark driver")
class EnduranceTests(unittest.TestCase):
    def setUp(self):
        self.job = Mock()
        self.fixtures = Mock()
        self.fixtures.is_fixture.return_value = True
        self.urls = [f"http://127.0.0.1:51000/trial/active-feed-{i}" for i in range(3)]
        self.info = {"urls": self.urls, "actions": 0}
        self.events = {}

    def attempt(self, before, after, framed):
        frame_at = 10.125 if framed else None
        with (patch.object(runner, "title_fixture", side_effect=[before, after]),
              patch.object(runner, "wait_for", return_value=frame_at),
              patch.object(runner.time, "perf_counter", return_value=10),
              patch("builtins.print")):
            runner.endurance_step(self.job, 100, self.fixtures, self.info, self.events)

    def test_missing_frame_is_recorded_and_later_switches_can_recover(self):
        self.attempt(self.urls[0], self.urls[1], False)
        self.attempt(self.urls[1], self.urls[2], True)
        self.assertEqual(self.info["actions"], 2)
        self.assertEqual(self.events["tab_switch_ms"], [125.0])
        self.assertEqual([s["frame_ms"] for s in self.info["switches"]], [None, 125.0])
        self.assertEqual([s["target"] for s in self.info["switches"]], ["feed-1", "feed-2"])

    def test_wrong_native_selection_is_not_timed_and_next_uses_observed_page(self):
        self.attempt(self.urls[0], self.urls[2], True)
        self.assertEqual(self.info["actions"], 0)
        self.assertFalse(self.events)
        self.attempt(self.urls[2], self.urls[0], True)
        self.assertEqual(self.info["switches"][-1]["target"], "feed-0")
        self.assertEqual(self.info["actions"], 1)

    def test_unrecognized_prior_caption_aborts_without_input(self):
        with self.assertRaises(runner.Unsupported):
            self.attempt(None, None, False)
        self.job.key.assert_not_called()

    def test_nonfixture_page_aborts_without_input(self):
        self.fixtures.is_fixture.return_value = False
        with self.assertRaises(runner.Unsupported):
            self.attempt(self.urls[1], self.urls[2], False)
        self.job.key.assert_not_called()

    def test_both_drivers_use_first_target_frame_after_input(self):
        old_path, target_path = (urlsplit(url).path for url in self.urls[:2])
        fixtures = runner.Fixtures.__new__(runner.Fixtures)
        fixtures.http = SimpleNamespace(server_port=51000)
        fixtures.lock = Lock()
        fixtures.events = [
            (9.875, target_path, {"type": "frame"}),
            (10.025, target_path, {"type": "loaded"}),
            (10.05, old_path, {"type": "frame"}),
            (10.125, target_path, {"type": "frame"}),
            (10.250, target_path, {"type": "frame"}),
        ]
        for browser in ("Astra", "Edge"):
            with self.subTest(browser=browser):
                info = {"browser": browser, "urls": self.urls, "actions": 0,
                        "tabs": dict(zip(self.urls, ("old", "target", "other")))}
                events = {}
                protocol = Mock()
                with (patch.object(runner, "title_fixture", side_effect=self.urls[:2]),
                      patch.object(runner, "wait_for", side_effect=lambda poll, _: poll()),
                      patch.object(runner.time, "perf_counter", return_value=10),
                      patch("builtins.print")):
                    runner.active_action(runner.SCENARIOS["endurance"], protocol, self.job, 100,
                                         fixtures, info, events, cycle=0)
                self.assertEqual(events["tab_switch_ms"], [125.0])
                self.assertEqual(info["actions"], 1)


if __name__ == "__main__":
    unittest.main()
