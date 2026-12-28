"""Regression checks for the livestream and social browsing workload."""

from argparse import Namespace
import unittest
from unittest.mock import Mock, call, patch

import runner


class LiveSocialTests(unittest.TestCase):
    def setUp(self):
        self.scenario = runner.SCENARIOS["live-plus-social"]
        self.urls = [f"https://social.example/page/{index}" for index in range(5)]
        self.targets = [f"target-{index}" for index in range(5)]
        self.info = {"urls": self.urls, "tabs": dict(zip(self.urls, self.targets)), "actions": 0}
        self.protocol = Mock()
        self.job = Mock()

    def action(self, cycle):
        runner.active_action(self.scenario, self.protocol, self.job, 100, None, self.info, {}, cycle)

    def check_five_page_schedule(self, browser):
        expected_order = [1, 2, 3, 4, 0]
        self.info["browser"] = browser
        self.protocol.evaluate.side_effect = [True, 300] * 5
        for cycle in range(5):
            self.action(cycle)

        evaluations = self.protocol.evaluate.call_args_list
        self.assertEqual([entry.args[0] for entry in evaluations],
                         [self.targets[index] for index in expected_order for _ in range(2)])
        for index, entry in zip(expected_order, evaluations[1::2]):
            self.assertIn(self.urls[index], entry.args[1])
        self.assertEqual(self.info["actions"], 5)
        self.assertEqual(self.info["social_scroll_steps"],
                         [{"page": index + 1, "pixels": 300} for index in expected_order])
        return expected_order

    def test_astra_selects_each_scheduled_native_tab(self):
        order = self.check_five_page_schedule("Astra")
        self.assertEqual(self.job.key.call_args_list,
                         [call(100, ord("1") + index, (0x11,)) for index in order])
        self.protocol.activate.assert_not_called()

    def test_edge_activates_each_scheduled_exact_url_target(self):
        order = self.check_five_page_schedule("Edge")
        self.assertEqual(self.protocol.activate.call_args_list,
                         [call(self.targets[index]) for index in order])
        self.job.key.assert_not_called()

    def test_visibility_timeout_does_not_scroll_other_tabs(self):
        self.info["browser"] = "Astra"
        self.protocol.evaluate.return_value = False
        with patch.object(runner, "wait_for", side_effect=lambda poll, *_: poll()):
            with self.assertRaisesRegex(runner.Unsupported, "page 2 did not become visible"):
                self.action(0)

        self.protocol.evaluate.assert_called_once()
        target, expression = self.protocol.evaluate.call_args.args
        self.assertEqual(target, self.targets[1])
        self.assertIn(self.urls[1], expression)
        self.assertNotIn("scrollBy", expression)
        self.assertEqual(self.info["actions"], 0)

    def test_visible_but_stationary_document_does_not_count(self):
        self.info["browser"] = "Edge"
        self.protocol.evaluate.side_effect = [True, 0]
        with self.assertRaisesRegex(runner.Unsupported, "did not scroll"):
            self.action(0)
        self.assertEqual(self.info["actions"], 0)
        self.assertNotIn("social_scroll_steps", self.info)

    def test_stream_cannot_also_be_one_of_the_social_targets(self):
        args = Namespace(social_url=self.urls, twitch_url=self.urls[0])
        with self.assertRaisesRegex(runner.Unsupported, "Twitch URL must be distinct"):
            runner.fixture_urls(args, None, self.scenario, "trial")


if __name__ == "__main__":
    unittest.main()
