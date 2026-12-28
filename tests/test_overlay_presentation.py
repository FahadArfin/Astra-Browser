"""Check phase bounds and overlay attribution with synthetic observations."""

from io import StringIO
import unittest

from overlay_presentation import (
    OVERLAY_MODE,
    SmokeFailure,
    assess_phase_samples,
    playback_correlated_chains,
    read_presents,
)


HEADER = "Application,ProcessID,PresentMode,SwapChainAddress\n"


def presents(*, pid="42", address="0x04", mode=OVERLAY_MODE, count=15):
    row = f"msedgewebview2.exe,{pid},{mode},{address}\n"
    return read_presents(StringIO(HEADER + row * count), "42")


def renderer_samples(*, paused=False):
    return [
        {
            "sequence": index + 1, "recordedMs": 1000 + 200 * index, "visibility": "visible",
            "paused": paused, "position": 0 if paused else index / 5, "width": 1920, "height": 1080,
            "rendered": 1 if paused else 1 + 12 * index, "frameMediaTime": 0 if paused else index / 5,
            "domFullscreen": "none", "viewport": [1920, 1080],
        }
        for index in range(17)
    ]


class OverlayEvidenceTests(unittest.TestCase):
    def test_renderer_samples_bracket_the_capture_and_track_frame_media_time(self):
        samples = renderer_samples()
        phase = assess_phase_samples(samples, 1100, 4100, "playback", False)
        self.assertEqual(phase["presented_media_seconds_advanced"], 3.2)
        self.assertEqual(phase["rendered_frames_advanced"], 192)
        paused = assess_phase_samples(renderer_samples(paused=True), 1100, 4100, "paused", True)
        self.assertEqual(paused["presented_media_seconds_advanced"], 0)

    def test_rejects_incomplete_sampling_and_unstable_playback(self):
        samples = renderer_samples()
        failing = {
            "stale final sample": samples[:-1],
            "missed heartbeat": samples[:7] + samples[8:],
            "delayed heartbeat": samples[:7] + [{**samples[7], "recordedMs": 3400}] + samples[8:],
            "temporarily hidden": samples[:7] + [{**samples[7], "visibility": "hidden"}] + samples[8:],
            "fullscreen transition": samples[:7] + [{**samples[7], "domFullscreen": "video"}] + samples[8:],
            "unadvanced content": [{**sample, "frameMediaTime": 0} for sample in samples],
        }
        for reason, observations in failing.items():
            with self.subTest(reason=reason), self.assertRaises(SmokeFailure):
                assess_phase_samples(observations, 1100, 4100, "playback", False)

    def test_rejects_a_paused_capture_that_ended_early(self):
        with self.assertRaises(SmokeFailure):
            assess_phase_samples(renderer_samples(paused=True)[:3], 1100, 1300, "paused", True)

    def test_rejects_paused_control_with_an_updated_frame(self):
        samples = renderer_samples(paused=True)
        samples[-1]["frameMediaTime"] = 0.017
        with self.assertRaises(SmokeFailure):
            assess_phase_samples(samples, 1100, 4100, "paused", True)

    def test_correlates_a_swap_chain_that_is_idle_during_pause(self):
        modes, playback = presents()
        _, resumed = presents(address="0x0000000004")
        _, paused = presents(address="0x05", mode="Composed: Flip")
        self.assertEqual(modes[OVERLAY_MODE], 15)
        self.assertEqual(playback_correlated_chains(playback, paused, resumed), 1)

    def test_rejects_a_chain_seen_in_pause_or_changed_after_resume(self):
        _, playback = presents()
        _, paused = presents(mode="Composed: Flip")
        _, replaced = presents(address="0x09")
        _, brief = presents(count=14)
        self.assertEqual(playback_correlated_chains(playback, paused, playback), 0)
        self.assertEqual(playback_correlated_chains(playback, {}, replaced), 0)
        self.assertEqual(playback_correlated_chains(playback, {}, brief), 0)

    def test_unidentified_addresses_still_count_as_process_presents(self):
        for address in ("", "0x00", "invalid"):
            with self.subTest(address=address):
                modes, chains = presents(address=address)
                self.assertEqual(modes[OVERLAY_MODE], 15)
                self.assertEqual(chains, {})

    def test_rejects_incomplete_or_foreign_process_rows(self):
        with self.assertRaises(SmokeFailure):
            presents(pid="43")
        with self.assertRaises(SmokeFailure):
            presents(mode="")
        with self.assertRaises(SmokeFailure):
            read_presents(StringIO(HEADER.removesuffix(",SwapChainAddress\n")), "42")


if __name__ == "__main__":
    unittest.main()
