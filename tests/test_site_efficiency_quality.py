"""Offline checks for the public YouTube runner's native quality observation."""

import unittest

from site_efficiency import parse_statistics, progress, quality_window


START = "Keep playing in this tab and reopen statistics within 2 minutes for buffer health, resolution changes and rebuffering"
WINDOW = (
    "5.0 s observed · Resolution changes 0 · Rebuffers 0 (0 ms total, 0 ms longest)"
    " · Dropped 2/302 frames during observation"
)
HD = (1920, 1080)


def point(at_seconds, size, counters, position, observation, *, requested_page=True):
    width, height = size
    dropped, total = counters
    return {
        "at_seconds": at_seconds,
        "requested_page": requested_page,
        **parse_statistics(
            f"Playing · {width}×{height} · {dropped}/{total} frames dropped · "
            f"{position} / 4:00 · {observation}"
        ),
    }


class SiteEfficiencyQualityTests(unittest.TestCase):
    def quality(self, *, size=HD, counters=(3, 402), position="0:15", before=START,
                window=WINDOW, requested_page=True, at_seconds=15.0):
        first = point(10.0, size, (1, 100), "0:10", before)
        last = point(at_seconds, size, counters, position, window, requested_page=requested_page)
        return quality_window(first, last, progress(first, last), HD)

    def test_native_counter_window_matches_target(self):
        result = self.quality()
        self.assertEqual(result["status"], "target_observed")
        self.assertEqual(result["endpoint_sizes"], [HD, HD])
        self.assertEqual(result["frame_counts"], [2, 302])
        self.assertEqual(result["non_dropped_fps"], 60)

    def test_dimensions_and_counter_rate_are_independent(self):
        self.assertEqual(self.quality(size=(1280, 720))["status"], "unconfirmed")
        result = self.quality(counters=(3, 252), window=WINDOW.replace("2/302", "2/152"))
        self.assertEqual(result["status"], "unconfirmed")
        self.assertEqual(result["non_dropped_fps"], 30)

    def test_incomplete_or_discontinuous_observations_are_unconfirmed(self):
        for changes in (
            {"requested_page": False},
            {"before": WINDOW},
            {"window": START},
            {"window": WINDOW.replace("5.0", "4.9")},
            {"window": WINDOW.replace("5.0", "8.0")},
            {"window": WINDOW.replace("changes 0", "changes 2")},
            {"window": WINDOW.replace("Rebuffers 0 (0 ms", "Rebuffers 1 (100 ms")},
            {"window": WINDOW.replace("2/302", "2/301")},
            {"window": WINDOW.partition(" · Dropped")[0]},
            {"position": "0:20"},
            {"counters": (0, 5)},
            {"at_seconds": 10.0},
        ):
            with self.subTest(changes=changes):
                self.assertEqual(self.quality(**changes)["status"], "unconfirmed")


if __name__ == "__main__":
    unittest.main()
