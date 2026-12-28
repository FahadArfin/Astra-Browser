"""Page-load metrics require timing for every fixture that reported completion."""

import csv
import io
import sys
import unittest

if sys.platform == "win32":
    import runner


@unittest.skipUnless(sys.platform == "win32", "Windows benchmark driver")
class PageLoadTests(unittest.TestCase):
    def test_complete_fixture_timings_are_published(self):
        events = {}
        details = {}
        runner.record_fixture_page_loads(events, details, {
            "/run/feed-0": (1, {"load_ms": 18.5}),
            "/run/docs-1": (2, {"load_ms": 21}),
        })
        self.assertEqual(events, {"page_load_ms": [18.5, 21]})
        self.assertEqual(details["fixture_page_load_timing"], {
            "loaded": 2, "timed": 2, "missing": [],
        })

    def test_one_untimed_fixture_suppresses_only_the_page_load_metric(self):
        for payload in ({}, {"load_ms": None}, {"load_ms": 0}, {"load_ms": -1},
                        {"load_ms": True}, {"load_ms": "42"}, {"load_ms": float("nan")},
                        {"load_ms": float("inf")}):
            with self.subTest(payload=payload):
                events = {"startup_window_ms": [2.5]}
                details = {}
                runner.record_fixture_page_loads(events, details, {
                    "/run/feed-0": (1, {"load_ms": 18.5}),
                    "/run/docs-1": (2, payload),
                })
                self.assertEqual(details["fixture_page_load_timing"], {
                    "loaded": 2, "timed": 1, "missing": ["docs-1"],
                })
                output = io.StringIO()
                runner.record_run(csv.DictWriter(output, runner.RUN_FIELDS), {}, events, "ok", [])
                output.seek(0)
                rows = {row["metric"]: row for row in csv.DictReader(output, runner.RUN_FIELDS)}
                self.assertEqual(rows["page_load_ms"]["status"], "unsupported")
                self.assertEqual(rows["page_load_ms"]["median"], "")
                self.assertEqual(rows["startup_window_ms"]["status"], "ok")
                self.assertEqual(rows["startup_window_ms"]["median"], "2.5")

    def test_no_restored_loads_does_not_imply_zero_duration(self):
        events = {}
        details = {}
        runner.record_fixture_page_loads(events, details, {})
        self.assertEqual(events, {})
        self.assertEqual(details["fixture_page_load_timing"], {
            "loaded": 0, "timed": 0, "missing": [],
        })
