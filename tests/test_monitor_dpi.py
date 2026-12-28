"""Exercise DPI evidence acceptance without opening a window."""

from threading import Lock
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

from monitor_dpi_live import PER_MONITOR_V2, WS_POPUP, read_viewport, reference_dpis, viewport_at_dpi
from smoke import SmokeFailure


class MonitorReferenceTests(unittest.TestCase):
    def setUp(self):
        self.user = SimpleNamespace(
            CreateWindowExW=Mock(side_effect=(101, 102)),
            DestroyWindow=Mock(return_value=True),
            IsWindowVisible=Mock(return_value=False),
            MonitorFromWindow=Mock(side_effect=(1, 2)),
            GetWindowDpiAwarenessContext=Mock(return_value=PER_MONITOR_V2),
            AreDpiAwarenessContextsEqual=Mock(return_value=True),
            GetDpiForWindow=Mock(side_effect=(144, 96)),
        )
        self.monitors = {1: (-1920, -100, 0, 980), 2: (0, 0, 1920, 1080)}

    def test_each_monitor_uses_its_own_hidden_reference_and_cleans_up(self):
        self.assertEqual(reference_dpis(self.user, self.monitors), {1: 144, 2: 96})
        self.assertEqual(self.user.CreateWindowExW.call_args_list, [
            call(0, "STATIC", None, WS_POPUP, -960, 440, 1, 1, None, None, None, None),
            call(0, "STATIC", None, WS_POPUP, 960, 540, 1, 1, None, None, None, None),
        ])
        self.assertEqual(self.user.MonitorFromWindow.call_args_list, [call(101, 0), call(102, 0)])
        self.assertEqual(self.user.GetDpiForWindow.call_args_list, [call(101), call(102)])
        self.assertEqual(self.user.DestroyWindow.call_args_list, [call(101), call(102)])

    def test_wrong_monitor_is_failure_even_if_dpi_is_readable(self):
        self.user.MonitorFromWindow.side_effect = (2,)
        with self.assertRaises(SmokeFailure):
            reference_dpis(self.user, self.monitors)
        self.user.GetDpiForWindow.assert_not_called()
        self.user.DestroyWindow.assert_called_once_with(101)

    def test_dpi_virtualized_reference_is_rejected(self):
        self.user.AreDpiAwarenessContextsEqual.return_value = False
        with self.assertRaises(SmokeFailure):
            reference_dpis(self.user, self.monitors)
        self.user.GetDpiForWindow.assert_not_called()
        self.user.DestroyWindow.assert_called_once_with(101)

    def test_visible_reference_is_rejected(self):
        self.user.IsWindowVisible.return_value = True
        with self.assertRaises(SmokeFailure):
            reference_dpis(self.user, self.monitors)
        self.user.DestroyWindow.assert_called_once_with(101)


class ViewportEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.sample = {"sequence": 3, "size": [800, 506], "scale": 1.5, "visible": True}

    def test_fresh_scale_matches_physical_webview_pixels_with_rounding(self):
        self.assertTrue(viewport_at_dpi(self.sample, (1201, 760), 144, 2))
        returned = {**self.sample, "sequence": 4, "scale": 1.0}
        self.assertTrue(viewport_at_dpi(returned, (800, 506), 96, 3))

    def test_rejects_stale_scale_and_geometry_even_when_only_one_is_wrong(self):
        self.assertFalse(viewport_at_dpi(self.sample, (1200, 759), 144, 3))
        self.assertFalse(viewport_at_dpi(self.sample, (1200, 759), 96, 2))
        self.assertFalse(viewport_at_dpi(self.sample, (1209, 759), 144, 2))
        self.assertFalse(viewport_at_dpi({**self.sample, "visible": False}, (1200, 759), 144, 2))
        self.assertFalse(viewport_at_dpi(None, (1200, 759), 144, 2))

    def test_readback_uses_latest_beacon_and_only_the_visible_owned_host(self):
        server = SimpleNamespace(lock=Lock(), viewport_samples={"one": {3: self.sample}})
        probe = SimpleNamespace(smoke=SimpleNamespace(server=server), title=Mock())
        probe.title.bounds.return_value = (-1200, 50, 0, 809)
        with patch("monitor_dpi_live.webview_hosts", return_value=iter(((1, False), (2, True)))):
            self.assertEqual(read_viewport(probe, 144, 2)["native_size"], (1200, 759))
            probe.title.bounds.assert_called_once_with(2)
        server.viewport_samples["one"][4] = {**self.sample, "sequence": 4, "scale": 1.0}
        with patch("monitor_dpi_live.webview_hosts", return_value=iter(((2, True),))):
            self.assertIsNone(read_viewport(probe, 144, 2))
        with patch("monitor_dpi_live.webview_hosts", return_value=iter(((2, True), (3, True)))):
            self.assertIsNone(read_viewport(probe, 144, 2))


if __name__ == "__main__":
    unittest.main()
