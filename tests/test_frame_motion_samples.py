"""Regression tests for interpreting the owned frame's sampled paint colors."""

import unittest

from frame_motion_samples import classify_transition, solid_color


class FrameMotionSamples(unittest.TestCase):
    dark = (10, 20, 30)
    light = (40, 60, 90)
    first = (19, 32, 48)
    second = (31, 48, 72)

    def classify(self, rgb_sequence, *, reduced=False, elapsed=None, reverse=False):
        baseline, endpoint = self.dark, self.light
        if reverse:
            baseline, endpoint = endpoint, baseline
        if elapsed is None:
            elapsed = [12 + 15 * index for index in range(len(rgb_sequence))]
        return classify_transition([baseline] * 2, list(zip(elapsed, rgb_sequence)), [endpoint] * 2,
                                   reduced=reduced)

    def test_solid_strip_ignores_two_outliers(self):
        self.assertEqual(solid_color([self.dark, self.light, self.dark, self.first, self.dark]), self.dark)
        self.assertIsNone(solid_color([self.dark, self.light, self.first, self.dark, self.light]))
        self.assertIsNone(solid_color([]))

    def test_two_way_fade_has_distinct_intermediate_colors(self):
        gain = self.classify([self.dark, self.first, self.first, self.second, self.light])
        loss = self.classify([self.light, self.second, self.first, self.dark], reverse=True)
        self.assertEqual(gain["intermediate_samples"], [(27, 0.3), (57, 0.7)])
        self.assertEqual(loss["intermediate_samples"], [(27, 0.3), (42, 0.7)])

    def test_single_intermediate_hold_and_direct_jump_do_not_prove_smoothness(self):
        for trace in ([self.dark, self.first, self.first, self.light], [self.dark, self.light]):
            with self.subTest(trace=trace):
                result = self.classify(trace)
                self.assertIn("Fewer than two", result["reason"])

    def test_off_path_color_and_reversal_do_not_prove_smoothness(self):
        off_path = self.classify([self.dark, (38, 20, 47), self.second, self.light])
        reversal = self.classify([self.dark, self.second, self.first, self.light])
        self.assertIn("outside", off_path["reason"])
        self.assertIn("reversed", reversal["reason"])

    def test_flat_or_unstable_endpoints_do_not_prove_a_transition(self):
        flat = classify_transition([self.dark] * 2, [(20, self.dark)], [self.dark] * 2, reduced=False)
        unstable = classify_transition([self.dark] * 2, [(20, self.first)], [self.light, self.second],
                                       reduced=False)
        self.assertIn("No distinct", flat["reason"])
        self.assertIn("were not stable", unstable["reason"])

    def test_reduced_motion_requires_immediate_persistent_endpoint(self):
        stamps = [12, 50, 80]
        settled = self.classify([self.light] * 3, reduced=True, elapsed=stamps)
        self.assertEqual(settled, {"endpoint_ms": 12})
        self.assertIn("reason", self.classify([self.dark, self.light, self.light], reduced=True, elapsed=stamps))
        self.assertIn("reason", self.classify([self.light, self.dark, self.light], reduced=True, elapsed=stamps))
        self.assertIn("reason", self.classify([self.light] * 3, reduced=True, elapsed=[36, 50, 80]))
        self.assertIn("reason", self.classify([self.light] * 3, reduced=True, elapsed=[12, 48, 74]))
