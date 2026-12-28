"""Verify the evidence contract between the hosted frame and isolated Settings probes."""

import json
from pathlib import Path
import unittest
from unittest.mock import call, patch

import hosted_dpi


class HostedDpiEvidenceTests(unittest.TestCase):
    def test_compares_the_live_frame_tuple_and_the_serialized_settings_list(self):
        for dpi in (96, 120, 144):
            with self.subTest(dpi=dpi):
                self.check_candidate(dpi, (0, 0, 1920, 1080), dpi)

    def test_rejects_a_disagreement_in_display_bounds_or_effective_dpi(self):
        for bounds, reported_dpi in (((0, 0, 1024, 768), 144), ((0, 0, 1920, 1080), 96)):
            with self.subTest(bounds=bounds, reported_dpi=reported_dpi):
                with self.assertRaisesRegex(RuntimeError, "Windows did not corroborate the expected display"):
                    self.check_candidate(144, bounds, reported_dpi)

    def check_candidate(self, dpi, frame_bounds, frame_dpi):
        bounds = (0, 0, 1920, 1080)
        frame = {
            "desktop": "hosted-input-desktop",
            "fixture_document_requests": 1,
            "fixture_ready_callbacks": 1,
            "dpi": {
                "status": "verified",
                "initial_layout": {"on_monitor": True, "dpi": dpi},
                "initial_viewport": {"scale": dpi / 96},
                "mixed_dpi": {
                    "status": "unverified",
                    "references": [{"monitor_rect": frame_bounds, "effective_dpi": frame_dpi, "origin": True}],
                    "moves": [],
                },
            },
        }
        settings = json.loads(json.dumps({
            "status": "unverified",
            "initial": {"settled": {"on_monitor": True, "dpi": dpi, "controls_usable": True}},
            "monitors": [{"rect": bounds, "effective_dpi": dpi, "origin": True}],
            "moves": [],
            "reset_and_closed": True,
        }))
        with (
            patch.object(hosted_dpi, "wait_for_display") as display,
            patch.object(hosted_dpi, "run_frame", return_value=frame),
            patch.object(hosted_dpi, "run_settings", return_value=settings),
        ):
            result = hosted_dpi.run_candidate(Path("astra.exe"), "digest", Path("fixture"), bounds, dpi)
        self.assertEqual(display.call_args_list, [call(bounds, dpi), call(bounds, dpi)])
        self.assertEqual(result["settings"], settings["initial"]["settled"])
        self.assertEqual(result["dpi"], dpi)


if __name__ == "__main__":
    unittest.main()
