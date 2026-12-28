"""Check contrast restoration readbacks without changing Windows preferences."""

import unittest

from hosted_display import Contrast, HCF_HIGHCONTRASTON, HCF_HOTKEYAVAILABLE, restored_contrast_matches


class ContrastRestorationTests(unittest.TestCase):
    FLAGS = 0x7E
    INSTALLED_SCHEME = "High Contrast Black"

    def test_verified_runner_readback(self):
        original = Contrast(self.FLAGS, None)
        for current in (
            original,
            Contrast(self.FLAGS, self.INSTALLED_SCHEME),
            Contrast(self.FLAGS & ~HCF_HOTKEYAVAILABLE, None),
            Contrast(self.FLAGS & ~HCF_HOTKEYAVAILABLE, self.INSTALLED_SCHEME),
        ):
            with self.subTest(current=current):
                self.assertTrue(restored_contrast_matches(original, current, self.INSTALLED_SCHEME))

    def test_rejects_unrestored_mode_writable_flags_or_unexpected_scheme(self):
        original = Contrast(self.FLAGS, None)
        for current in (
            Contrast(self.FLAGS | HCF_HIGHCONTRASTON, None),
            Contrast(self.FLAGS & ~0x04, None),
            Contrast(self.FLAGS, "High Contrast White"),
        ):
            with self.subTest(current=current):
                self.assertFalse(restored_contrast_matches(original, current, self.INSTALLED_SCHEME))

    def test_rejects_change_to_named_scheme(self):
        original = Contrast(self.FLAGS, "Custom scheme")
        current = Contrast(self.FLAGS, self.INSTALLED_SCHEME)
        self.assertFalse(restored_contrast_matches(original, current, self.INSTALLED_SCHEME))

    def test_rejects_unexpected_hotkey_availability(self):
        original = Contrast(self.FLAGS & ~HCF_HOTKEYAVAILABLE, None)
        current = Contrast(self.FLAGS, None)
        self.assertFalse(restored_contrast_matches(original, current, self.INSTALLED_SCHEME))
