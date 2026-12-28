"""Offline regression checks for the local fixture's background verdict."""

import unittest

from playback import assess


def trial():
    events = {}
    for phase, seconds, position, frames in (
        ("seeked", 0, 2.375, 0),
        ("begin", 1, 3, 0),
        ("foreground", 5, 7, 240),
        ("hidden", 5.1, 7.1, 246),
        ("midpoint", 6.6, 8.6, 336),
        ("shown", 8.2, 10.2, 432),
        ("finish", 9.2, 11.2, 492),
    ):
        events[phase] = {
            "wall_ms": seconds * 1000, "position": position, "width": 1920, "height": 1080,
            "total": frames, "dropped": 0, "waiting": 0, "pauses": 1, "seeks": 1,
            "paused": phase == "seeked", "activated": True, "muted": False,
            "visibility": "hidden" if phase in {"hidden", "midpoint"} else "visible",
        }
    events["foreground"]["intervals_ms"] = [16.7] * 239
    return {"events": events, "height": 1080, "mode": "click-aac"}


class BackgroundPlaybackTest(unittest.TestCase):
    def test_continuous_playback_passes(self):
        result = trial()
        assess(result)
        self.assertTrue(result["passed"])
        self.assertEqual(2, len(result["hidden_segments"]))

    def test_endpoint_progress_does_not_hide_pause_seek_or_waiting(self):
        for counter in ("pauses", "seeks", "waiting"):
            with self.subTest(counter=counter):
                result = trial()
                for phase in ("shown", "finish"):
                    result["events"][phase][counter] += 1
                assess(result)
                self.assertTrue(result["checks"]["hidden_clock"])
                self.assertFalse(result["checks"]["hidden_continuity"])
                self.assertFalse(result["passed"])

    def test_catch_up_after_midpoint_fails(self):
        result = trial()
        result["events"]["midpoint"]["position"] -= 1
        assess(result)
        self.assertTrue(result["checks"]["hidden_clock"])
        self.assertFalse(result["checks"]["hidden_progress"])
        self.assertFalse(result["passed"])

    def test_missing_or_late_midpoint_fails(self):
        for wall_ms in (None, 8100):
            with self.subTest(wall_ms=wall_ms):
                result = trial()
                if wall_ms is None:
                    del result["events"]["midpoint"]
                else:
                    result["events"]["midpoint"].update(wall_ms=wall_ms, position=10.1)
                assess(result)
                self.assertTrue(result["checks"]["hidden_clock"])
                self.assertFalse(result["checks"]["hidden_progress"])
                self.assertFalse(result["passed"])


if __name__ == "__main__":
    unittest.main()
