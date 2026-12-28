"""Offline checks for the report built from recorded codec evidence."""

import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from benchmarks import codec_report


SOURCE = (
    Path(__file__).resolve().parents[1] / "docs/results/release/paired/results.json"
)


class CodecReportTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)
        self.data = json.loads(SOURCE.read_text(encoding="utf-8"))

    def write_source(self):
        path = self.work / "results.json"
        path.write_text(json.dumps(self.data), encoding="utf-8")
        return path

    def test_good_evidence_yields_four_named_pairs_per_codec(self):
        report = codec_report.load_report(SOURCE)
        self.assertEqual(list(report.pairs), ["av1", "vp9", "h264"])
        for codec, pairs in report.pairs.items():
            self.assertEqual([pair.hardware.number for pair in pairs], [1, 2, 3, 4])
            for pair in pairs:
                self.assertEqual(pair.hardware.number, pair.software.number)
                self.assertEqual(pair.hardware.decoder, "D3D11VideoDecoder")
                self.assertEqual(pair.software.decoder, codec_report.CODECS[codec][1])

    def test_cli_renders_static_panels_radio_selection_and_raw_data(self):
        destination = self.work / "nested" / "report.html"
        script = Path(codec_report.__file__)
        result = subprocess.run(
            [sys.executable, str(script), str(SOURCE), "--output", str(destination)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        html = destination.read_text(encoding="utf-8")
        for codec in codec_report.CODECS:
            self.assertIn(f'href="#codec-{codec}"', html)
            self.assertIn(f'<label for="select-{codec}">', html)
            self.assertIn(
                f'data-codec="{codec}" aria-labelledby="heading-{codec}"', html
            )
        self.assertEqual(html.count('type="radio"'), 3)
        self.assertEqual(html.count("<strong>Trial 4</strong>"), 12)
        self.assertIn("<summary>Raw counter samples</summary>", html)
        self.assertIn("<td>157470720</td>", html)
        self.assertIn("<td>1 / 960</td>", html)
        self.assertNotIn("<script src=", html)
        self.assertNotIn("<link ", html)

    def test_reported_medians_match_evidence_and_share_codec_scale(self):
        report = codec_report.load_report(SOURCE)
        cpu, private, dedicated, shared = codec_report.METRICS
        pairs = report.pairs["av1"]
        private_medians = codec_report.render_medians(pairs, private)
        for text in ("131.6", "398.0", "−266.4 MiB (−66.9%)", "4 of 4 measured pairs"):
            self.assertIn(text, private_medians)
        for text in ("1.11", "8.13", "−7.02 pp"):
            self.assertIn(text, codec_report.render_medians(pairs, cpu))
        self.assertIn("+157.8 MiB", codec_report.render_medians(pairs, dedicated))
        self.assertIn("−32.3 MiB", codec_report.render_medians(pairs, shared))
        html = codec_report.render(report, SOURCE.name)
        maximum = codec_report.axis_limit(report, private)
        axis = f"<span>0</span><span>{maximum / 2:g}</span><span>{maximum:g}</span>"
        self.assertEqual(html.count(axis), 3)

    def test_missing_counter_remains_unavailable_and_uses_paired_medians(self):
        run = self.data["runs"][0]
        for sample in run["samples"]:
            sample["private_ws_bytes"] = None
        run["system_cpu_percent"] = None
        run["startup_drops"] = None
        report = codec_report.load_report(self.write_source())
        cpu, private, *_ = codec_report.METRICS
        pairs = report.pairs["av1"]
        self.assertIsNone(pairs[0].hardware.value(private))
        self.assertIsNone(pairs[0].hardware.value(cpu))
        self.assertIn(
            "3 of 4 measured pairs", codec_report.render_medians(pairs, private)
        )
        self.assertIn("Unavailable", codec_report.render_bars(pairs[0], private, 600))
        self.assertIn("0/4 samples", codec_report.render_trial_table(pairs))
        self.assertIn("3 of 4 trials", codec_report.render_drops(pairs))

    def test_rejects_unmatched_and_duplicate_trials(self):
        trial = self.data["runs"].pop()
        with self.assertRaisesRegex(
            ValueError, "H.264 trial 4 requires both decoder modes"
        ):
            codec_report.load_report(self.write_source())
        self.data["runs"].extend((trial, trial))
        with self.assertRaisesRegex(ValueError, "Duplicate trial"):
            codec_report.load_report(self.write_source())

    def test_rejects_wrong_codec_decoder_and_unvalidated_playback(self):
        control = self.data["runs"][1]
        control["players"][0]["kVideoDecoderName"] = "VpxVideoDecoder"
        with self.assertRaisesRegex(ValueError, "identified Dav1dVideoDecoder"):
            codec_report.load_report(self.write_source())
        control["players"][0]["kVideoDecoderName"] = "Dav1dVideoDecoder"
        hardware = self.data["runs"][0]
        hardware["checks"]["frames"] = False
        with self.assertRaisesRegex(ValueError, "foreground frame check"):
            codec_report.load_report(self.write_source())
        hardware["checks"]["frames"] = True
        hardware["size"] = [1280, 800]
        with self.assertRaisesRegex(ValueError, "verified fixture dimensions"):
            codec_report.load_report(self.write_source())

    def test_source_name_is_escaped_and_source_path_is_protected(self):
        report = codec_report.load_report(SOURCE)
        html = codec_report.render(report, "<sample>.json")
        self.assertIn("&lt;sample&gt;.json", html)
        self.assertNotIn("<sample>", html)
        with self.assertRaisesRegex(ValueError, "paths must be distinct"):
            codec_report.generate_report(SOURCE, SOURCE)


if __name__ == "__main__":
    unittest.main()
