"""Check overlay evidence attribution with synthetic PresentMon CSV rows."""

from io import StringIO
import unittest

from overlay_presentation import (
    OVERLAY_MODE,
    SmokeFailure,
    playback_correlated_chains,
    read_presents,
)


HEADER = "Application,ProcessID,PresentMode,SwapChainAddress\n"


def presents(*, pid="42", address="0x04", mode=OVERLAY_MODE, count=15):
    row = f"msedgewebview2.exe,{pid},{mode},{address}\n"
    return read_presents(StringIO(HEADER + row * count), "42")


class OverlayEvidenceTests(unittest.TestCase):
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
