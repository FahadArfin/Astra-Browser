"""Offline report-format checks plus a local recorded-evidence regression."""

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


def unit_data():
    """Small deterministic inputs for parser and rendering tests only."""
    fixtures = {}
    runs = []
    for index, (codec, (_, software)) in enumerate(codec_report.CODECS.items(), 1):
        fixtures[codec] = {
            "sha256": str(index) * 64,
            "stream": {"codec_name": codec, "width": 3840, "height": 2160,
                       "avg_frame_rate": "60/1", "pix_fmt": "yuv420p"},
        }
        for number in range(1, 5):
            for hardware in (True, False):
                check = "stable_d3d11_platform_decoder" if hardware else "stable_software_decoder"
                samples = [
                    {"seconds_after_begin": second,
                     "private_ws_bytes": ((128 if hardware else 256) + offset) * 1048576,
                     "dedicated_vram_bytes": (192 if hardware else 32) * 1048576,
                     "shared_gpu_memory_bytes": (8 if hardware else 40) * 1048576,
                     "video_decode_percent": 5 if hardware else 0}
                    for second, offset in enumerate((-1, 0, 0, 1), 1)
                ]
                runs.append({
                    "run": number, "codec": codec, "mode": "auto" if hardware else "software-control",
                    "passed": True, "graceful_exit": True, "visible": True,
                    "size": [3840, 2160], "height": 2160, "frame_intervals": 4,
                    "checks": {"frames": True, check: True, "decode_or_codec_activity": hardware},
                    "players": [{"kVideoDecoderName": "D3D11VideoDecoder" if hardware else software,
                                 "kIsPlatformVideoDecoder": hardware}],
                    "foreground": {"wall_seconds": 4, "speed": 1, "total_frames": 240,
                                   "dropped_frames": int(number == 1),
                                   "non_dropped_fps": 59.75 if number == 1 else 60.0},
                    "startup_drops": 0, "system_cpu_percent": 1.25 if hardware else 8.5,
                    "samples": samples,
                })
    return {"utc": "2020-01-01T00:00:00Z", "exe_sha256": "0" * 64,
            "fixtures": fixtures, "runs": runs}


class CodecReportTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)
        self.data = unit_data()
        self.source = self.work / "unit-input.json"
        self.source.write_text(json.dumps(self.data), encoding="utf-8")

    def write_source(self):
        path = self.work / "results.json"
        path.write_text(json.dumps(self.data), encoding="utf-8")
        return path

    def test_good_evidence_yields_four_named_pairs_per_codec(self):
        report = codec_report.load_report(self.source)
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
            [sys.executable, str(script), str(self.source), "--output", str(destination)],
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
        self.assertIn("<td>134217728</td>", html)
        self.assertIn("<td>1 / 960</td>", html)
        self.assertNotIn("<script src=", html)
        self.assertNotIn("<link ", html)

    def test_reported_medians_match_evidence_and_share_codec_scale(self):
        report = codec_report.load_report(self.source)
        cpu, private, dedicated, shared = codec_report.METRICS
        pairs = report.pairs["av1"]
        private_medians = codec_report.render_medians(pairs, private)
        for text in ("128.0", "256.0", "−128.0 MiB (−50.0%)", "4 of 4 measured pairs"):
            self.assertIn(text, private_medians)
        for text in ("1.25", "8.50", "−7.25 pp"):
            self.assertIn(text, codec_report.render_medians(pairs, cpu))
        self.assertIn("+160.0 MiB", codec_report.render_medians(pairs, dedicated))
        self.assertIn("−32.0 MiB", codec_report.render_medians(pairs, shared))
        html = codec_report.render(report, self.source.name)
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

    def test_shared_gpu_lower_bound_is_reported_separately_from_exact_readings(self):
        samples = self.data["runs"][0]["samples"]
        for sample, lower_bound in zip(samples, (4, 6, None, None), strict=True):
            sample["shared_gpu_memory_bytes"] = None
            if lower_bound is not None:
                sample["shared_gpu_memory_lower_bound_bytes"] = lower_bound * 1048576

        report = codec_report.load_report(self.write_source())
        pairs = report.pairs["av1"]
        table = codec_report.render_trial_table(pairs)
        self.assertIn("Shared GPU lower bound (MiB)", table)
        self.assertIn(
            "<td>Unavailable<small>0/4 samples</small></td><td>5.0<small>2/4 samples</small></td>",
            table,
        )
        self.assertIn(
            "3 of 4 measured pairs",
            codec_report.render_medians(pairs, codec_report.METRICS[-1]),
        )
        self.assertNotIn(
            "Shared GPU lower bound (MiB)", codec_report.render_trial_table(report.pairs["h264"])
        )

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
        report = codec_report.load_report(self.source)
        html = codec_report.render(report, "<sample>.json")
        self.assertIn("&lt;sample&gt;.json", html)
        self.assertNotIn("<sample>", html)
        with self.assertRaisesRegex(ValueError, "paths must be distinct"):
            codec_report.generate_report(self.source, self.source)


@unittest.skipUnless(SOURCE.is_file(), "Recorded playback counters are kept in the private checkout")
class RecordedPlaybackTests(unittest.TestCase):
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

if __name__ == "__main__":
    unittest.main()
