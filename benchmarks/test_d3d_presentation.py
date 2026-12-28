import unittest

from d3d_presentation import presentation_passes


class PresentationTests(unittest.TestCase):
    def test_requires_visible_render_progress_and_matching_sink_adapter(self):
        luid = -76302

        def observation(rendered, **changes):
            return {
                "adapter_luid": luid, "client_size_px": [1920, 1080],
                "dropped": 0, "rendered": rendered, **changes,
            }

        samples = [observation(60), observation(120), observation(180), observation(240)]
        final = observation(300)
        self.assertTrue(presentation_passes(samples, final, luid, 300))
        for bad in (
            observation(120, adapter_luid=luid + 1),
            observation(120, adapter_luid=None),
            observation(120, client_size_px=None),
            observation(120, client_size_px=[1280, 720]),
            observation(120, dropped=1),
            observation(120, dropped=None),
            observation(None),
            observation(50),
        ):
            with self.subTest(bad=bad):
                self.assertFalse(presentation_passes([samples[0], bad, *samples[2:]], final, luid, 300))

        self.assertFalse(presentation_passes(samples, observation(299), luid, 300))
        self.assertFalse(presentation_passes(samples, observation(300, client_size_px=None), luid, 300))
        self.assertFalse(presentation_passes(samples, final, luid + 1, 300))
        self.assertFalse(presentation_passes([samples[0], samples[0]], final, luid, 300))
        self.assertFalse(presentation_passes(samples[:1], final, luid, 300))


if __name__ == "__main__":
    unittest.main()
