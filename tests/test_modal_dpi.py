"""Exercise native Settings DPI evidence acceptance without opening a window."""

import unittest
from types import SimpleNamespace
from unittest.mock import Mock

from modal_dpi_live import SettingsProbe, has_returned, has_scaled


BASELINE = {
    "dpi": 96,
    "client_size": (612, 420),
    "controls": {
        "category": (12, 12, 584, 344),
        "search": (12, 60, 192, 34),
        "zoom_jump": (35, 132, 535, 22),
        "save": (404, 373, 84, 24),
        "reset": (504, 373, 85, 24),
    },
}


def scaled_fixture(dpi):
    scale = dpi / BASELINE["dpi"]
    return {
        "dpi": dpi,
        "client_size": tuple(round(px * scale) for px in BASELINE["client_size"]),
        "controls": {
            name: tuple(round(px * scale) for px in rect)
            for name, rect in BASELINE["controls"].items()
        },
    }


class SettingsGeometryTests(unittest.TestCase):
    def test_accepts_larger_and_smaller_pixel_layouts(self):
        for dpi in (120, 144, 192):
            with self.subTest(dpi=dpi):
                high = scaled_fixture(dpi)
                self.assertTrue(has_scaled(BASELINE, high))
                self.assertTrue(has_scaled(high, BASELINE))

    def test_dpi_readback_alone_does_not_accept_a_stale_layout(self):
        self.assertFalse(has_scaled(BASELINE, {**BASELINE, "dpi": 120}))
        high = scaled_fixture(144)
        high["controls"]["category"] = BASELINE["controls"]["category"]
        self.assertFalse(has_scaled(BASELINE, high))

    def test_reset_position_is_part_of_the_scaled_layout(self):
        high = scaled_fixture(144)
        high["controls"]["reset"] = BASELINE["controls"]["reset"]
        self.assertFalse(has_scaled(BASELINE, high))

    def test_return_accepts_native_rounding_and_rejects_drift(self):
        returned = scaled_fixture(96)
        returned["controls"]["reset"] = (506, 373, 85, 24)
        self.assertTrue(has_returned(BASELINE, returned))
        returned["controls"]["reset"] = (507, 373, 85, 24)
        self.assertFalse(has_returned(BASELINE, returned))


class SettingsReadbackTests(unittest.TestCase):
    def test_requires_actual_monitor_dpi_usable_controls_and_two_stable_reads(self):
        accepted = []

        def poll(_description, read):
            accepted.extend(read() for _ in range(6))
            return accepted[-1]

        probe = SettingsProbe.__new__(SettingsProbe)
        probe.browser = SimpleNamespace(wait=poll)
        probe.dialog = 11
        probe.frame = 12
        probe.require_native_tab = Mock()
        probe.monitor = Mock(side_effect=(1, 2, 2, 2, 2, 2))
        probe.dpi = Mock(side_effect=(144, 96, 144, 144, 144, 144))
        probe.bounds = Mock(return_value=(-600, 50, -10, 600))
        probe.measure_controls = Mock(side_effect=lambda row: row.update(
            controls_usable=probe.measure_controls.call_count > 2))
        row = {}
        settled = probe.wait_for(2, 144, row, lambda _sample: True)
        self.assertIs(settled, row["last_observed"])
        self.assertIs(settled, row["settled"])
        self.assertEqual(accepted[:-1], [None] * 5)
        self.assertEqual(probe.require_native_tab.call_count, 6)
        self.assertEqual(probe.measure_controls.call_count, 4)


if __name__ == "__main__":
    unittest.main()
