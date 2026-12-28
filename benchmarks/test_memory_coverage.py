"""Verify private-memory summaries require complete process coverage."""

import csv
import io
import unittest

import runner


class MemoryCoverageTests(unittest.TestCase):
    def rows(self, values, status="ok", notes=()):
        output = io.StringIO()
        writer = csv.DictWriter(output, runner.RUN_FIELDS)
        writer.writeheader()
        runner.record_run(writer, {}, values, status, notes, sample_count=3)
        output.seek(0)
        return {row["metric"]: row for row in csv.DictReader(output)}

    def test_partial_memory_series_keeps_values_but_cannot_enter_comparisons(self):
        rows = self.rows({
            "private_ws_bytes": [100, 300],
            "private_commit_bytes": [500, 600, 700],
            "cpu_percent": [1, 2, 3],
        })
        working_set = rows["private_ws_bytes"]
        self.assertEqual((working_set["status"], working_set["median"], working_set["peak"]),
                         ("incomplete", "200.0", "300"))
        self.assertIn("2/3 samples", working_set["notes"])
        self.assertEqual(rows["private_commit_bytes"]["status"], "ok")
        self.assertEqual(rows["cpu_percent"]["status"], "ok")

    def test_commit_coverage_is_independent_and_empty_series_is_unavailable(self):
        rows = self.rows({"private_commit_bytes": [600]})
        self.assertEqual(rows["private_commit_bytes"]["status"], "incomplete")
        self.assertEqual(rows["private_ws_bytes"]["status"], "unsupported")
        self.assertEqual(rows["private_ws_bytes"]["median"], "")

    def test_failed_run_preserves_workload_status_and_reason(self):
        rows = self.rows({"private_ws_bytes": [100]}, "error", ["Window exited"])
        self.assertEqual(rows["private_ws_bytes"]["status"], "error")
        self.assertEqual(rows["private_ws_bytes"]["notes"], "Window exited")


if __name__ == "__main__":
    unittest.main()
