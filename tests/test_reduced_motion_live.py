"""Exercise the reduced-motion evidence rules without Win32 or Astra."""

import unittest

from reduced_motion_live import immediate_change


UNFOCUSED = ((56, 62, 78), (56, 62, 78), (34, 38, 49))
FOCUSED = ((138, 158, 232), (138, 158, 232), (34, 38, 49))
PARTIAL = ((91, 105, 146), (91, 105, 146), (34, 38, 49))


def samples(paint, times=(12, 34, 56, 78, 100, 116)):
    return [(ms, paint) for ms in times]


class ReducedMotionEvidenceTests(unittest.TestCase):
    def test_focus_and_blur_at_the_first_capture(self):
        self.assertIsNone(immediate_change(UNFOCUSED, FOCUSED, samples(FOCUSED)))
        self.assertIsNone(immediate_change(FOCUSED, UNFOCUSED, samples(UNFOCUSED)))

    def test_intermediate_paint_after_trigger(self):
        trajectory = samples(FOCUSED)
        trajectory[0] = (12, PARTIAL)
        self.assertIn("differed", immediate_change(UNFOCUSED, FOCUSED, trajectory))

    def test_intermediate_paint_after_a_sample_at_the_endpoint(self):
        trajectory = samples(FOCUSED)
        trajectory[2] = (56, PARTIAL)
        self.assertIn("differed", immediate_change(UNFOCUSED, FOCUSED, trajectory))

    def test_missing_repaint_and_single_pixel_noise(self):
        self.assertIn("distinct", immediate_change(UNFOCUSED, UNFOCUSED, samples(UNFOCUSED)))
        one_pixel = (FOCUSED[0], *UNFOCUSED[1:])
        self.assertIn("distinct", immediate_change(UNFOCUSED, one_pixel, samples(one_pixel)))

    def test_first_capture_arriving_after_deadline(self):
        trajectory = samples(FOCUSED, (36, 55, 77, 99, 116))
        self.assertIn("deadline", immediate_change(UNFOCUSED, FOCUSED, trajectory))

    def test_capture_ending_before_animation_interval(self):
        trajectory = samples(FOCUSED, (12, 27, 45, 62, 90))
        self.assertIn("span", immediate_change(UNFOCUSED, FOCUSED, trajectory))

    def test_capture_with_too_few_samples(self):
        trajectory = samples(FOCUSED, (31, 70, 110))
        self.assertIn("four samples", immediate_change(UNFOCUSED, FOCUSED, trajectory))

    def test_capture_with_a_gap_during_the_animation_interval(self):
        trajectory = samples(FOCUSED, (12, 25, 82, 101, 112))
        self.assertIn("Consecutive", immediate_change(UNFOCUSED, FOCUSED, trajectory))


if __name__ == "__main__":
    unittest.main()
