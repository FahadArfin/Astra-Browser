"""Check the page motion evidence contract without launching Windows fixtures."""

import unittest

from hosted_display import matches_case
from web_motion_live import HOSTED_INPUT_DESKTOP, ISOLATED_DESKTOP, SmokeFailure, verify_observation
from wheel_live import WEBVIEW_RENDER_CLASS


REDUCED = {
    "reduce": True,
    "no_preference": False,
    "css_branch": "reduced",
    "adaptive_animation": "none",
    "adaptive_animation_count": 0,
    "control_animation_count": 1,
}
NORMAL = {
    **REDUCED,
    "reduce": False,
    "no_preference": True,
    "css_branch": "normal",
    "adaptive_animation": "fixture-motion",
    "adaptive_animation_count": 1,
}


class WebMotionEvidenceTests(unittest.TestCase):
    def test_accepts_both_matching_browser_modes(self):
        verify_observation(REDUCED, reduced=True)
        verify_observation(NORMAL, reduced=False)

    def test_rejects_web_preference_opposite_to_windows(self):
        with self.assertRaisesRegex(SmokeFailure, "reduce"):
            verify_observation(NORMAL, reduced=True)

    def test_rejects_noncomplementary_media_queries(self):
        with self.assertRaisesRegex(SmokeFailure, "no_preference"):
            verify_observation({**REDUCED, "no_preference": True}, reduced=True)

    def test_requires_css_to_apply_the_matching_branch(self):
        with self.assertRaisesRegex(SmokeFailure, "css_branch"):
            verify_observation({**REDUCED, "css_branch": ""}, reduced=True)

    def test_requires_css_to_omit_adaptive_animation_in_reduced_mode(self):
        with self.assertRaisesRegex(SmokeFailure, "adaptive_animation was"):
            verify_observation({**REDUCED, "adaptive_animation": "fixture-motion"}, reduced=True)

    def test_requires_actual_adaptive_animation_in_normal_mode(self):
        with self.assertRaisesRegex(SmokeFailure, "adaptive_animation_count"):
            verify_observation({**NORMAL, "adaptive_animation_count": 0}, reduced=False)

    def test_requires_unconditional_animation_to_exist(self):
        with self.assertRaisesRegex(SmokeFailure, "control_animation_count"):
            verify_observation({**REDUCED, "control_animation_count": 0}, reduced=True)

    def test_rejects_number_in_place_of_boolean_or_missing_property(self):
        with self.assertRaisesRegex(SmokeFailure, "reduce"):
            verify_observation({**REDUCED, "reduce": 1}, reduced=True)
        with self.assertRaisesRegex(SmokeFailure, "no_preference"):
            verify_observation({"reduce": True}, reduced=True)

    def test_hosted_proof_requires_input_desktop_and_complete_renderer_evidence(self):
        digest = "a" * 64
        preference = {"animation_effects": False, "high_contrast": False}
        report = {
            "status": "passed",
            "sha256": digest,
            "desktop": HOSTED_INPUT_DESKTOP,
            "stage": "complete",
            "mode": "reduced",
            "require_reduced": True,
            "webview_profile_policy_checked": True,
            "renderer_window_class": WEBVIEW_RENDER_CLASS,
            "document_requests": 1,
            "observation_posts": 1,
            "astra_exit": 0,
            "page_observations": [REDUCED],
            "preference_before": preference,
            "preference_before_navigation": preference,
            "preference_after_observation": preference,
            "preference_after_exit": preference,
        }
        self.assertTrue(matches_case("web_motion_reduced", report, digest))
        for field, bad in (
            ("sha256", "b" * 64),
            ("desktop", ISOLATED_DESKTOP),
            ("stage", "navigation"),
            ("webview_profile_policy_checked", False),
            ("renderer_window_class", ""),
            ("document_requests", 0),
            ("observation_posts", 2),
            ("astra_exit", 1),
        ):
            with self.subTest(field=field):
                self.assertFalse(matches_case("web_motion_reduced", {**report, field: bad}, digest))


if __name__ == "__main__":
    unittest.main()
