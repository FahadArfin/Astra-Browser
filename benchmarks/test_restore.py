"""Restore comparisons require a stable count of fixture load beacons."""

from itertools import count
from pathlib import Path
from threading import Lock
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
from urllib.parse import urlsplit

import runner


class RestoreSamplingTests(unittest.TestCase):
    def sample_restore(self, second_load_at):
        fixtures = runner.Fixtures.__new__(runner.Fixtures)
        fixtures.http = SimpleNamespace(server_port=51000)
        fixtures.lock = Lock()
        urls = [f"http://127.0.0.1:51000/trial/feed-{index}" for index in range(100)]
        paths = [urlsplit(url).path for url in urls]
        selection = runner.FixtureSelection(urls[0], 8)
        seed_tabs = tuple(enumerate(urls))
        seed_session = runner.AstraSession(False, 7, 0, seed_tabs)
        live_session = runner.AstraSession(True, 7, 0, seed_tabs)
        load = {"type": "loaded", "load_ms": 1}
        fixtures.events = [
            (4, paths[2], load),  # Warm profile seed before this job.
            (8, paths[0], load),
            (11, paths[0], load),  # A repeat beacon does not add a loaded tab.
            (second_load_at, paths[1], load),
        ]
        scenario = runner.SCENARIOS["hundred-restored"]
        browser = runner.Browser("Astra", Path("unused.exe"), "fixture")
        args = SimpleNamespace(timeout=5, unoccluded=False, settle=0, seconds=1, interval=1)
        api = Mock()
        api.pid.return_value = 1
        job = Mock()
        job.api = api
        job.started = 5
        job.pids.return_value = {1}
        job.cpu_sample.side_effect = [runner.JobCpuSample(10, 0), runner.JobCpuSample(12, 0)]
        metrics = Mock()
        metrics.sample.return_value = {"private_ws_bytes": 1024}

        # Sample time 12 follows the start time 10 and deadline check at 11.
        clock = SimpleNamespace(perf_counter=count(11).__next__)
        with (patch.object(runner, "time", clock),
              patch.object(runner, "prepare_profile", return_value=(selection, seed_session)),
              patch.object(runner, "browser_command", return_value=([], {})),
              patch.object(runner, "Job") as job_context,
              patch.object(runner, "configure_view", return_value=(1, 10, True)),
              patch.object(runner, "selected_fixture", return_value=selection),
              patch.object(runner, "wait_for", side_effect=lambda predicate, _: predicate()),
              patch.object(runner, "astra_session", return_value=live_session),
              patch("counters.WindowsMetrics") as metric_context):
            job_context.return_value.__enter__.return_value = job
            metric_context.return_value.__enter__.return_value = metrics
            return runner.measure_job(args, scenario, browser, Path("unused"), fixtures, "trial",
                                      urls, [], api, Mock(), {"condition_id": "test"})

    def test_late_background_load_changes_the_sampling_condition(self):
        values, details, notes = self.sample_restore(12)
        self.assertEqual(values["restored_tabs"], [100])
        self.assertEqual(values["restored_loaded_tabs"], [1])
        self.assertEqual(details["restored_loaded_tabs_at_last_sample"], 2)
        self.assertEqual(notes, ["Restored fixture loads changed during sampling (1 to 2)"])

    def test_beacon_after_final_sample_does_not_change_observed_load_count(self):
        values, details, notes = self.sample_restore(13)
        self.assertEqual(values["restored_loaded_tabs"], [1])
        self.assertEqual(details["restored_loaded_tabs_at_last_sample"], 1)
        self.assertFalse(notes)


if __name__ == "__main__":
    unittest.main()
