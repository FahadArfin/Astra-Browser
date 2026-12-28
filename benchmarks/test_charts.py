"""Tests for report generation using temporary, synthetic CSV fixtures."""

import csv
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from benchmarks import charts


def row(browser, index, **overrides):
    defaults = {
        "scenario": "ten_mixed_tabs",
        "browser": browser,
        "version": "1.0",
        "run_id": f"{browser}-{index}",
        "condition_id": "fixture-viewport-1280-warm",
        "status": "ok",
        "metric": "private_working_set",
        "unit": "MiB",
        "median": index * 10,
        "peak": index * 15,
        "notes": "",
    }
    return {**defaults, **overrides}


class ChartTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.source = self.directory / "run_metrics.csv"
        self.report = self.directory / "report.html"
        self.summary = self.directory / "summary.csv"

    def write_runs(self, rows):
        with self.source.open("w", encoding="utf-8-sig", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=charts.RUN_FIELDS)
            writer.writeheader()
            writer.writerows(rows)

    def generate(self):
        charts.generate_report(self.source, self.report, self.summary)
        with self.summary.open(encoding="utf-8", newline="") as stream:
            summary = list(csv.DictReader(stream))
        return self.report.read_text(encoding="utf-8"), summary

    def test_cli_reports_median_of_run_medians_and_largest_peak(self):
        rows = [
            row("Edge", 1, median=10, peak=25),
            row("Edge", 2, median=50, peak=100),
            row("Edge", 3, median=100, peak=101),
        ]
        rows += [row("Astra", index) for index in range(1, 4)]
        self.write_runs(rows)

        process = subprocess.run(
            [
                sys.executable,
                str(Path(charts.__file__)),
                str(self.source),
                "--summary",
                str(self.summary),
            ],
            capture_output=True,
            text=True,
            check=False,
        )

        self.assertEqual(process.returncode, 0, process.stderr)
        with self.summary.open(encoding="utf-8", newline="") as stream:
            stats = {series["browser"]: series for series in csv.DictReader(stream)}
        self.assertEqual(stats["Edge"]["median_of_run_medians"], "50.0")
        self.assertEqual(stats["Edge"]["maximum_run_peak"], "101.0")
        self.assertEqual(stats["Astra"]["valid_runs"], "3")
        self.assertEqual(stats["Astra"]["comparison_status"], "Compared")
        html = self.report.read_text(encoding="utf-8")
        self.assertIn("Browser comparison", html)
        self.assertIn("Median of run medians", html)
        self.assertIn("Highest run peak", html)

    def test_different_conditions_units_and_versions_do_not_pool(self):
        self.write_runs(
            [row("Astra", index) for index in range(1, 4)]
            + [
                row("Edge", index, condition_id="different-duration")
                for index in range(1, 4)
            ]
            + [
                row("Chrome", index, version="2.0" if index == 3 else "1.0")
                for index in range(1, 4)
            ]
            + [row("Firefox", index, unit="bytes") for index in range(1, 4)]
        )

        html, stats = self.generate()

        self.assertNotIn("Browser comparison &middot;", html)
        self.assertIn(
            "No cross-browser comparison meets the evidence requirements.", html
        )
        self.assertIn("different-duration", html)
        self.assertEqual(
            {series["comparison_status"] for series in stats},
            {"Fewer than 3 valid runs", "Single-browser observations"},
        )
        self.assertEqual(
            [series["valid_runs"] for series in stats if series["browser"] == "Chrome"],
            ["2", "1"],
        )

    def test_noncomparable_runs_and_invalid_rows_cannot_inflate_evidence(self):
        test_rows = [row("Astra", 1), row("Astra", 2), row("Astra", 2)]
        test_rows.extend(
            [
                row("Astra", 3, status="incomplete", median=90_000, peak=100_000),
                row("Astra", 4, status="unsupported", median="", peak=""),
                row("Astra", 5, status="error", median="", peak=""),
                row("Astra", 6, median="nan"),
                row("Astra", 7, median=55, peak=10),
                row("Astra", 8, status="unverified"),
                row("Astra", 9, run_id="other-browser-run"),
                row("Edge", 1, run_id="other-browser-run"),
                row("Astra", 10, condition_id=""),
                row("Astra", 11, version=""),
            ]
        )
        self.write_runs(test_rows)

        html, stats = self.generate()

        self.assertIn("Insufficient benchmark evidence", html)
        self.assertIn("Excluded or insufficient measurements", html)
        self.assertNotIn("100,000", html)
        self.assertEqual(
            [series["valid_runs"] for series in stats if series["valid_runs"] != "0"],
            ["1"],
        )
        evidence = " ".join(series["exclusion_reasons"] for series in stats)
        self.assertIn("Duplicate measurement for the same run (2)", evidence)
        self.assertIn("Incomplete (1)", evidence)
        self.assertIn("Unsupported (1)", evidence)
        self.assertIn("Error (1)", evidence)
        self.assertIn("Unrecognized run status (1)", evidence)
        self.assertIn("Invalid median or peak (2)", evidence)
        self.assertIn("Missing condition ID (1)", evidence)
        self.assertIn("Missing browser version (1)", evidence)
        self.assertIn(
            "Run ID reused across browsers, scenarios, or conditions (1)", evidence
        )

    def test_same_run_can_provide_multiple_metrics(self):
        self.write_runs(
            [
                row("Astra", 1, notes="<script>injected</script>"),
                row(
                    "Astra",
                    1,
                    metric="idle_cpu",
                    unit="%",
                    notes="<script>injected</script>",
                ),
            ]
        )

        html, stats = self.generate()

        self.assertEqual([series["valid_runs"] for series in stats], ["1", "1"])
        self.assertIn("&lt;script&gt;injected&lt;/script&gt;", html)
        self.assertNotIn("<script>", html)
        self.assertIn("Recorded run notes (1)", html)

    def test_negative_and_zero_measurements_have_valid_charts(self):
        rows = [row("Astra", index, median=-4, peak=-2) for index in range(1, 4)]
        rows += [row("Edge", index, median=0, peak=0) for index in range(1, 4)]
        self.write_runs(rows)

        html, stats = self.generate()

        self.assertIn('style="left:0.0000%;width:100.0000%"', html)
        self.assertIn('class="peak" style="left:50.0000%"', html)
        self.assertEqual(stats[0]["median_of_run_medians"], "-4.0")
        self.assertEqual(stats[1]["maximum_run_peak"], "0.0")

    def test_empty_csv_produces_an_evidence_notice_and_no_chart(self):
        self.write_runs([])

        html, stats = self.generate()

        self.assertIn("Insufficient benchmark evidence", html)
        self.assertNotIn("<figure>", html)
        self.assertEqual(stats, [])

    def test_memory_chart_displays_mib_and_summary_retains_bytes(self):
        self.write_runs(
            [
                row(
                    "Astra",
                    index,
                    metric="private_ws_bytes",
                    unit="bytes",
                    median=64 * 1024**2,
                    peak=72 * 1024**2,
                )
                for index in range(1, 4)
            ]
        )

        html, stats = self.generate()

        self.assertIn("Private working set (MiB)", html)
        self.assertIn('<td class="num">64</td><td class="num">72</td>', html)
        self.assertEqual(stats[0]["unit"], "bytes")
        self.assertEqual(stats[0]["median_of_run_medians"], "67108864.0")

    def test_malformed_csv_and_overlapping_paths_fail(self):
        self.source.write_text("browser,scenario\nEdge,empty\n", encoding="utf-8")

        with self.assertRaisesRegex(ValueError, "Missing CSV columns"):
            charts.generate_report(self.source, self.report)
        with self.assertRaisesRegex(ValueError, "must use distinct paths"):
            charts.generate_report(self.source, self.source)
        self.assertFalse(self.report.exists())


if __name__ == "__main__":
    unittest.main()
