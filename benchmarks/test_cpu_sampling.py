"""Regression tests for the benchmark's Job Object CPU sampling clock."""

import ctypes
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import runner


class JobCpuSampleTests(unittest.TestCase):
    def test_rate_uses_timestamps_bracketing_the_job_totals(self):
        times = iter((10.0, 10.02, 11.5, 11.52))
        totals = iter(((10_000_000, 5_000_000), (11_500_000, 6_500_000)))
        calls = []

        def clock():
            calls.append("clock")
            return next(times)

        def query_job(handle, info_class, buffer, size, returned):
            calls.append("query")
            self.assertEqual((handle, info_class, size), (123, 1, ctypes.sizeof(runner.JobAccounting)))
            accounting = ctypes.cast(buffer, ctypes.POINTER(runner.JobAccounting)).contents
            accounting.total_user, accounting.total_kernel = next(totals)
            return True

        job = runner.Job.__new__(runner.Job)
        job.handle = 123
        job.api = SimpleNamespace(query_job=query_job)
        with patch.object(runner.time, "perf_counter", side_effect=clock):
            baseline = job.cpu_sample()
            current = job.cpu_sample()

        self.assertEqual(calls, ["clock", "query", "clock"] * 2)
        self.assertAlmostEqual(baseline.at, 10.01)
        self.assertAlmostEqual(current.at, 11.51)
        self.assertAlmostEqual(current.total_seconds - baseline.total_seconds, 0.3)
        self.assertAlmostEqual(current.percent_since(baseline, logical_cpus=8), 2.5)

    def test_standalone_probes_keep_the_cumulative_seconds_api(self):
        job = runner.Job.__new__(runner.Job)
        with patch.object(job, "cpu_sample", return_value=runner.JobCpuSample(42.0, 3.75)) as sample:
            self.assertEqual(job.cpu_seconds(), 3.75)
            sample.assert_called_once_with()

    def test_idle_job_reports_zero_and_duplicate_clock_reports_no_rate(self):
        previous = runner.JobCpuSample(10.0, 3.0)
        current = runner.JobCpuSample(11.0, 3.0)
        self.assertEqual(current.percent_since(previous, logical_cpus=8), 0.0)
        self.assertIsNone(previous.percent_since(previous, logical_cpus=8))


if __name__ == "__main__":
    unittest.main()
