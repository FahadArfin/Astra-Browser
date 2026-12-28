"""Exercise the offline benchmark gate with generated input contracts."""

from contextlib import redirect_stderr, redirect_stdout
import csv
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest

from benchmarks.charts import RUN_FIELDS
from benchmarks.regression import main


class RegressionTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.baseline = self.batch("baseline", [110, 90, 100])

    def batch(self, name, values, *, seconds=10, incomplete=False, mismatch=False):
        directory = self.root / name
        directory.mkdir()
        version = f"build-{name}"
        rows = []
        for index, value in enumerate(values):
            rows.append({
                "scenario": "empty", "condition_id": "desktop", "browser": "Astra",
                "version": version, "run_id": f"{name}-{index}",
                "status": "incomplete" if incomplete and index == 2 else "ok",
                "metric": "private_ws_bytes", "unit": "bytes", "median": value,
                "peak": value + 50, "notes": "",
            })
        manifest = {
            "batch_id": name, "browsers": {"Astra": {"version": version}},
            "ended_utc": "2026-12-28T00:00:00Z", "interrupted": False,
            "conditions": {"desktop": {"scenario": "empty", "seconds": seconds}},
            "host": {"os": "Windows", "cpu": ["CPU"], "gpu": [{"Name": "GPU"}],
                     "logical_cpus": 8, "ram_bytes": 16 * 1024**3},
            "runs": [{**row, "status": "error"} if mismatch else row for row in rows],
        }
        (directory / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
        with (directory / "run_metrics.csv").open("w", newline="", encoding="utf-8") as stream:
            writer = csv.DictWriter(stream, fieldnames=RUN_FIELDS)
            writer.writeheader()
            writer.writerows(rows)
        return directory

    def check(self, candidate):
        output = StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            status = main([
                str(self.baseline), str(candidate), "--scenario", "empty", "--condition",
                "desktop", "--metric", "private_ws_bytes", "--unit", "bytes",
                "--max-increase", "5",
            ])
        return status, output.getvalue()

    def test_median_increase_equal_to_budget_passes(self):
        status, output = self.check(self.batch("candidate", [130, 105, 95]))
        self.assertEqual(status, 0)
        self.assertIn("Change +5 bytes", output)

    def test_median_increase_above_budget_fails(self):
        status, output = self.check(self.batch("candidate", [130, 106, 95]))
        self.assertEqual(status, 1)
        self.assertIn("Regression", output)

    def test_reused_batch_is_inconclusive(self):
        status, output = self.check(self.baseline)
        self.assertEqual(status, 2)
        self.assertIn("independent runs", output)

    def test_changed_recipe_under_same_id_is_inconclusive(self):
        status, output = self.check(self.batch("candidate", [90, 100, 110], seconds=20))
        self.assertEqual(status, 2)
        self.assertIn("Recorded conditions or host details differ", output)

    def test_incomplete_run_cannot_meet_minimum(self):
        status, output = self.check(self.batch("candidate", [90, 100, 110], incomplete=True))
        self.assertEqual(status, 2)
        self.assertIn("2 valid runs, 3 required", output)

    def test_csv_which_disagrees_with_manifest_is_inconclusive(self):
        status, output = self.check(self.batch("candidate", [90, 100, 110], mismatch=True))
        self.assertEqual(status, 2)
        self.assertIn("selected CSV runs disagree", output)
