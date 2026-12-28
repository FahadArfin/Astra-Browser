"""Exercise clipboard action admission without invoking UI Automation or Windows."""

import json
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

import video_link_live as link


class ClipboardGuardTest(unittest.TestCase):
    def test_clean_copy_checks_the_selected_scope_before_invoking(self):
        steps = []

        def admit():
            steps.append("admit")
            return "WinSta0"

        def inspect(_script):
            steps.append("invoke")
            return json.dumps({"invoked": True})

        with patch.object(link, "powershell", side_effect=inspect):
            self.assertEqual(link.inspect_link_menu([10], link.CLEAN_COPY, admit), {"invoked": True})
        self.assertEqual(steps, ["admit", "invoke"])

    def test_refused_clipboard_scope_never_invokes_the_menu(self):
        admit = Mock(side_effect=link.SmokeFailure("unadmitted clipboard station"))
        with patch.object(link, "powershell") as inspect:
            with self.assertRaisesRegex(link.SmokeFailure, "unadmitted clipboard station"):
                link.inspect_link_menu([10], link.CLEAN_COPY, admit)
        admit.assert_called_once_with()
        inspect.assert_not_called()

    def test_read_only_menu_inspection_never_needs_clipboard_access(self):
        admit = Mock(side_effect=AssertionError("read-only inspection touched clipboard access"))
        with patch.object(link, "powershell", return_value='{"invoked": false}'):
            self.assertEqual(link.inspect_link_menu([10], None, admit), {"invoked": False})
        admit.assert_not_called()

    def test_choose_rechecks_the_owned_frame_at_the_point_of_invocation(self):
        check = object.__new__(link.LinkCheck)
        check.require_clipboard_station = Mock(side_effect=[None, None, link.SmokeFailure("frame was replaced")])
        check.browser = SimpleNamespace(process=SimpleNamespace(pid=100))
        check.isolated = SimpleNamespace(target=Mock(return_value=(20, object())), window_thread=Mock(), user=None)
        check.native = SimpleNamespace(pid=Mock(return_value=200))
        check.fixture = SimpleNamespace(beacons=Mock(side_effect=[0, 1]))
        check.windows = Mock(side_effect=[{}, {30: "#32768"}])
        check.right_click = Mock()
        check.wait = lambda _description, condition: condition()
        check.deadline = 0

        with (patch.object(link, "bind", return_value=lambda: 1),
              patch.object(link, "powershell") as inspect):
            with self.assertRaisesRegex(link.SmokeFailure, "frame was replaced"):
                check.choose(10, "/ordinary", invoke=link.CLEAN_COPY)
        self.assertEqual([call.args for call in check.require_clipboard_station.call_args_list], [(10,)] * 3)
        inspect.assert_not_called()

    def test_hosted_foreground_requires_the_exact_fixture_family(self):
        check = object.__new__(link.HostedLinkCheck)
        check.browser = SimpleNamespace(process=SimpleNamespace(pid=100), require_owned=Mock())
        check.isolated = SimpleNamespace(
            foreground=Mock(side_effect=[30, 31, 32, 10]),
            root_owner=Mock(side_effect=lambda window, _flags: {30: 10, 31: 40, 32: 41}[window]),
            window_thread=Mock(),
        )
        check.native = SimpleNamespace(pid=lambda window: {10: 100, 30: 200, 31: 200, 32: 100}[window])
        check.renderer_pid = 200
        check.require_clipboard_station(10)
        with self.assertRaisesRegex(link.SmokeFailure, "lost the foreground"):
            check.require_clipboard_station(10)
        with self.assertRaisesRegex(link.SmokeFailure, "lost the foreground"):
            check.require_clipboard_station(10)
        check.require_clipboard_station(10)

    def test_hosted_menu_filters_other_windows_in_the_renderer_process(self):
        check = object.__new__(link.HostedLinkCheck)
        check.browser = SimpleNamespace(process=SimpleNamespace(pid=100))
        check.native = SimpleNamespace(pid=lambda window: {10: 100, 20: 200, 30: 200, 40: 200}[window])
        check.isolated = SimpleNamespace(root_owner=lambda window, _flags: 10 if window != 40 else 50)
        check.renderer_pid = 200
        with patch.object(link, "inspect_link_menu") as inspect:
            check.inspect_menu(10, 20, [40, 30, 20, 10], link.CLEAN_COPY)
        self.assertEqual(list(inspect.call_args.args[0]), [30, 20, 10])
        self.assertEqual(inspect.call_args.kwargs["hosted_scope"], (10, {30: 200, 20: 200, 10: 100}))

    def test_hosted_uia_checks_the_window_again_after_fetching_the_pattern(self):
        with patch.object(link, "powershell", return_value='{"invoked": true}') as inspect:
            link.inspect_link_menu([10], link.CLEAN_COPY, Mock(), hosted_scope=(10, {10: 100}))
        script = inspect.call_args.args[0]
        pattern = script.index("$pattern = $matches[0].GetCurrentPattern(")
        action = script.index("$pattern.Invoke()", pattern)
        self.assertIn("$matches[0].Current.ProcessId -notin $windowPids.Values", script[pattern:action])
        self.assertIn("Assert-LinkScope ([IntPtr]$hwnd)", script[pattern:action])


if __name__ == "__main__":
    unittest.main()
