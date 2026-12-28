import csv
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import timeline


FIELDS = ("scenario", "browser", "version", "run_id", "condition_id", "utc",
          "elapsed_seconds", "phase", "metric", "unit", "value")


def row(at, key, value, **overrides):
    return {"scenario": "idle-30m", "browser": "Astra", "version": "candidate-04", "run_id": "idle-a",
            "condition_id": "idle-condition", "utc": "2026-12-27T07:10:05.190+00:00",
            "elapsed_seconds": at, "phase": "measure", "metric": key, "unit": "bytes", "value": value,
            **overrides}


class TimelineTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.csv_path = self.directory / "raw_samples.csv"
        self.manifest_path = self.directory / "manifest.json"
        self.html_path = self.directory / "timeline.html"

    def write_inputs(self, rows, runs=()):
        with self.csv_path.open("w", newline="", encoding="utf-8") as target:
            writer = csv.DictWriter(target, FIELDS)
            writer.writeheader()
            writer.writerows(rows)
        self.manifest_path.write_text(json.dumps({"runs": list(runs)}), encoding="utf-8")

    def test_merges_metric_rows_for_each_sample_and_preserves_gaps(self):
        self.write_inputs([
            row(2, "private_ws_bytes", 64),
            row(1, "private_ws_bytes", ""),
            row(1, "cpu_percent", 0, utc="2026-12-27T07:10:05.180+00:00"),
            row(0, "cpu_percent", "nan"),
            row(0, "private_ws_bytes", 32),
            row(1, "private_commit_bytes", 72, phase="post-close"),
            row(3, "private_ws_bytes", 123, phase="event"),
        ])
        [trial] = timeline.read_trials(self.csv_path, self.manifest_path)
        self.assertEqual(trial.status, "unrecorded")
        self.assertEqual(set(trial.samples), {(0.0, "measure"), (1.0, "measure"), (2.0, "measure"), (1.0, "post-close")})
        selected = trial.samples[(1.0, "measure")]
        self.assertEqual(selected.values, {"private_ws_bytes": None, "cpu_percent": 0.0})
        self.assertEqual(selected.utc, "2026-12-27T07:10:05.180+00:00")
        self.assertIsNone(trial.samples[(0.0, "measure")].values["cpu_percent"])

    def test_uses_observed_time_for_quartiles(self):
        metric = timeline.METRICS[0]
        samples = [timeline.Sample(at, "", "measure", {metric.key: value})
                   for at, value in ((0, 1), (1, 3), (2, None), (8, 8), (9, 10), (10, 50))]
        self.assertEqual(timeline.summarize(samples, metric), timeline.Summary(5, 8, 50, 2, 10))
        samples[0].values[metric.key] = samples[1].values[metric.key] = None
        self.assertIsNone(timeline.summarize(samples, metric).first_quartile)

    def test_chart_breaks_at_unavailable_samples(self):
        metric = timeline.METRICS[0]
        samples = [timeline.Sample(at, "", "measure", {metric.key: value})
                   for at, value in enumerate((5, 6, None, 12, 15))]
        result = timeline.draw_series(samples, metric, "gap")
        self.assertEqual(result.count("<polyline"), 2)
        self.assertIn('aria-labelledby="label-gap desc-gap"', result)
        self.assertIn("Unavailable", timeline.draw_series(samples, timeline.METRICS[1], "missing"))

    def test_standalone_html_shows_status_workloads_exact_times_and_unavailable_metrics(self):
        idle = {"run_id": "idle-a", "scenario": "idle-30m", "browser": "Astra", "status": "incomplete",
                "notes": ["Lost samples <script>untrusted</script>"]}
        skipped = {"run_id": "no-rows", "scenario": "endurance", "browser": "Firefox", "status": "unsupported"}
        self.write_inputs([
            row(1.23456, "private_ws_bytes", timeline.MIB),
            row(1.23456, "cpu_percent", 0),
            row(8, "process_count", 7, run_id="endurance-a", scenario="endurance"),
        ], [idle, skipped])
        self.assertEqual(timeline.main([str(self.directory)]), 0)
        html = self.html_path.read_text(encoding="utf-8")
        self.assertIn("<h2 id=", html)
        self.assertIn(">idle-30m</h2>", html)
        self.assertIn(">endurance</h2>", html)
        self.assertIn(">Incomplete</p>", html)
        self.assertIn(">Unsupported</p>", html)
        self.assertIn(">Status unrecorded</p>", html)
        self.assertIn("No time-series samples recorded", html)
        self.assertIn("1.23456", html)
        self.assertIn("2026-12-27T07:10:05.190+00:00", html)
        self.assertIn("First-quartile median", html)
        self.assertIn("Last-quartile median", html)
        self.assertIn("Dedicated GPU memory lower bound", html)
        self.assertIn("Unavailable", html)
        self.assertIn("&lt;script&gt;untrusted&lt;/script&gt;", html)
        self.assertNotIn("<script", html)
        self.assertNotIn("http://", html)
        self.assertNotIn("https://", html)

    def test_rejects_duplicate_reading_and_protects_input_files(self):
        rows = [row(1, "process_count", 5), row(1, "process_count", 5)]
        self.write_inputs(rows)
        with self.assertRaisesRegex(ValueError, "Duplicate sample"):
            timeline.read_trials(self.csv_path, self.manifest_path)
        with self.assertRaisesRegex(ValueError, "output must be separate"):
            timeline.generate_timeline(self.csv_path, self.manifest_path, self.csv_path)


if __name__ == "__main__":
    unittest.main()
