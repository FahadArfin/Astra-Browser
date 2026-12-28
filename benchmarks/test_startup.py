"""Verify startup frame selection without launching a browser or fixture server."""

import csv
from io import StringIO
from threading import Lock
from types import SimpleNamespace
import unittest

import runner


class StartupFrameTests(unittest.TestCase):
    def setUp(self):
        self.url = "http://127.0.0.1:50000/trial/search-0"
        self.job = SimpleNamespace(owned_title=lambda _: "Browser benchmark search 0 - Astra")
        self.fixtures = runner.Fixtures.__new__(runner.Fixtures)
        self.fixtures.http = SimpleNamespace(server_port=50000)
        self.fixtures.lock = Lock()
        self.fixtures.events = [
            (9.75, "/trial/search-0", {"type": "frame"}),
            (10.0625, "/another-trial/search-0", {"type": "frame"}),
            (10.125, "/trial/search-0", {"type": "loaded"}),
        ]

    def test_first_frame_is_scoped_to_this_launch_and_fixture(self):
        self.fixtures.events.extend([
            (10.25, "/trial/search-0", {"type": "frame"}),
            (10.5, "/trial/search-0", {"type": "frame"}),
        ])
        selected = runner.selected_fixture(self.job, 1, self.fixtures, [self.url], 10, first_frame=True)
        self.assertEqual(selected.frame_at, 10.25)
        self.assertEqual(selected.evidence, "title-and-frame")
        latest = runner.selected_fixture(self.job, 1, self.fixtures, [self.url], 10)
        self.assertEqual(latest.frame_at, 10.5)

    def test_a_seed_frame_or_load_beacon_cannot_establish_readiness(self):
        selected = runner.selected_fixture(self.job, 1, self.fixtures, [self.url], 10, first_frame=True)
        self.assertIsNone(selected.frame_at)
        self.assertEqual(selected.evidence, "title-only")

    def test_a_frame_without_the_owned_fixture_title_cannot_establish_readiness(self):
        self.job.owned_title = lambda _: "Different page - Astra"
        self.fixtures.events.append((10.25, "/trial/search-0", {"type": "frame"}))
        selected = runner.selected_fixture(self.job, 1, self.fixtures, [self.url], 10, first_frame=True)
        self.assertIsNone(selected.frame_at)
        self.assertEqual(selected.evidence, "unverified")

    def test_summary_reports_startup_endpoints_separately(self):
        for values, expected_status, expected_median in (([], "unsupported", ""), ([250], "ok", "250")):
            with self.subTest(values=values):
                stream = StringIO()
                writer = csv.DictWriter(stream, runner.RUN_FIELDS)
                writer.writeheader()
                runner.record_run(
                    writer, {"scenario": "warm-start"},
                    {"startup_window_ms": [80], "startup_first_frame_ms": values}, "ok", [],
                )
                stream.seek(0)
                measures = {row["metric"]: row for row in csv.DictReader(stream)}
                self.assertEqual(measures["startup_window_ms"]["median"], "80")
                first_frame = measures["startup_first_frame_ms"]
                self.assertEqual(first_frame["unit"], "ms")
                self.assertEqual(first_frame["status"], expected_status)
                self.assertEqual(first_frame["median"], expected_median)


if __name__ == "__main__":
    unittest.main()
