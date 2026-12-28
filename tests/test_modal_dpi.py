"""Exercise native modal DPI evidence acceptance without opening a window."""

import unittest
from types import SimpleNamespace
from unittest.mock import Mock

from modal_dpi_live import ModalProbe, has_returned, has_scaled


BASELINE = {
    "dpi": 96,
    "client_size": (612, 420),
    "controls": {
        "tabs": (12, 12, 584, 344),
        "mica": (35, 132, 535, 22),
        "save": (404, 373, 84, 24),
        "cancel": (504, 373, 85, 24),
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


class ModalGeometryTests(unittest.TestCase):
    def test_accepts_larger_and_smaller_pixel_layouts(self):
        for dpi in (120, 144, 192):
            with self.subTest(dpi=dpi):
                high = scaled_fixture(dpi)
                self.assertTrue(has_scaled(BASELINE, high))
                self.assertTrue(has_scaled(high, BASELINE))

    def test_dpi_readback_alone_does_not_accept_a_stale_layout(self):
        self.assertFalse(has_scaled(BASELINE, {**BASELINE, "dpi": 120}))
        high = scaled_fixture(144)
        high["controls"]["tabs"] = BASELINE["controls"]["tabs"]
        self.assertFalse(has_scaled(BASELINE, high))

    def test_cancel_position_is_part_of_the_scaled_layout(self):
        high = scaled_fixture(144)
        high["controls"]["cancel"] = BASELINE["controls"]["cancel"]
        self.assertFalse(has_scaled(BASELINE, high))

    def test_return_accepts_native_rounding_and_rejects_drift(self):
        returned = scaled_fixture(96)
        returned["controls"]["cancel"] = (506, 373, 85, 24)
        self.assertTrue(has_returned(BASELINE, returned))
        returned["controls"]["cancel"] = (507, 373, 85, 24)
        self.assertFalse(has_returned(BASELINE, returned))


class ModalReadbackTests(unittest.TestCase):
    def test_requires_actual_monitor_dpi_usable_controls_and_two_stable_reads(self):
        accepted = []

        def poll(_description, read):
            accepted.extend(read() for _ in range(6))
            return accepted[-1]

        probe = ModalProbe.__new__(ModalProbe)
        probe.browser = SimpleNamespace(wait=poll)
        probe.dialog = 11
        probe.require_modal = Mock()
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
        self.assertEqual(probe.require_modal.call_count, 6)
        self.assertEqual(probe.measure_controls.call_count, 4)


if __name__ == "__main__":
    unittest.main()
