"""Verify which open and close operations count as completed churn cycles."""

import sys
import unittest
from unittest.mock import Mock, call, patch

if sys.platform == "win32":
    import runner


@unittest.skipUnless(sys.platform == "win32", "Windows benchmark driver")
class TabChurnTests(unittest.TestCase):
    def setUp(self):
        self.job = Mock()
        self.protocol = Mock()
        self.fixtures = Mock()
        self.original_url = "http://127.0.0.1:51000/trial/feed-0"
        self.churn_url = "http://127.0.0.1:51000/trial/feed-200"
        self.fixtures.add.return_value = self.churn_url
        self.fixtures.matching.return_value = {self.churn_url: (1.0, {})}
        self.protocol.open_tab.return_value = "temporary"
        self.original_tabs = {"original": self.original_url}
        self.open_tabs = {**self.original_tabs, "temporary": self.churn_url}
        self.info = {"browser": "Astra", "key": "trial", "urls": [self.original_url],
                     "tabs": {self.original_url: "original"}, "actions": 0}

    def run_cycle(self):
        with patch.object(runner, "wait_for", side_effect=lambda poll, *args: poll()):
            runner.active_action(runner.SCENARIOS["tab-churn"], self.protocol, self.job,
                                 100, self.fixtures, self.info, {}, 0)

    def native_captions(self, after_navigation, after_close):
        self.job.owned_title.return_value = "Browser benchmark feed 0 — Astra"

        def key(hwnd, virtual_key, modifiers):
            self.job.owned_title.return_value = {
                ord("T"): "New tab — Astra", ord("W"): after_close,
            }[virtual_key]

        def navigate(hwnd, url):
            self.job.owned_title.return_value = after_navigation

        self.job.key.side_effect = key
        self.job.astra_navigate.side_effect = navigate

    def test_native_cycle_counts_verified_selection_and_return(self):
        self.native_captions(
            "Browser benchmark feed 200 — Astra", "Browser benchmark feed 0 — Astra",
        )
        self.run_cycle()
        self.assertEqual(self.info["actions"], 1)
        self.assertEqual(self.job.key.call_args_list, [
            call(100, ord("T"), (0x11,)), call(100, ord("W"), (0x11,)),
        ])

    def test_native_load_without_selection_never_sends_close(self):
        self.native_captions(
            "Browser benchmark feed 0 — Astra", "Browser benchmark feed 0 — Astra",
        )
        with self.assertRaisesRegex(runner.Unsupported, "expected benchmark tab"):
            self.run_cycle()
        self.assertEqual(self.info["actions"], 0)
        self.job.key.assert_called_once_with(100, ord("T"), (0x11,))

    def test_native_close_without_return_does_not_count(self):
        self.native_captions(
            "Browser benchmark feed 200 — Astra", "Browser benchmark feed 200 — Astra",
        )
        with self.assertRaisesRegex(runner.Unsupported, "expected benchmark tab"):
            self.run_cycle()
        self.assertEqual(self.info["actions"], 0)
        self.job.key.assert_called_with(100, ord("W"), (0x11,))

    def test_protocol_cycle_counts_when_only_original_target_remains(self):
        self.info["browser"] = "Edge"
        self.protocol.tabs.side_effect = [self.open_tabs, self.original_tabs]
        self.run_cycle()
        self.assertEqual(self.info["actions"], 1)
        self.protocol.close_tab.assert_called_once_with("temporary")

    def test_protocol_close_acknowledgement_alone_does_not_count(self):
        self.info["browser"] = "Edge"
        self.protocol.tabs.return_value = self.open_tabs
        with self.assertRaisesRegex(runner.Unsupported, "target did not disappear"):
            self.run_cycle()
        self.assertEqual(self.info["actions"], 0)

    def test_protocol_cycle_requires_original_target_identity(self):
        self.info["browser"] = "Firefox"
        self.protocol.tabs.side_effect = [self.open_tabs, {"replacement": self.original_url}]
        with self.assertRaisesRegex(runner.Unsupported, "original tab preserved"):
            self.run_cycle()
        self.assertEqual(self.info["actions"], 0)
