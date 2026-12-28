"""Check live address edit Unicode and IME message routing on the isolated desktop.

    python tests/isolated_checks.py --exe target/release/astra.exe --out out/ime ime_live

The messages exercise the Astra edit and keyboard handlers. A read-only IMM
inventory reports the runner's loaded keyboard layouts without activating them.
"""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

from features import FeatureRun
from isolated_checks import check_desktop
from keyboard_nav import GuiThreadInfo, VK_F6
from smoke import (
    FixtureHandler, SmokeFailure, VK_CONTROL, VK_RETURN, WM_SETTEXT, bind, loopback_fixture, win_error,
)
from wheel_live import IsolatedWheel
from wizard import assert_equal, disposable_workspace


WM_UNICHAR = 0x0109
UNICODE_NOCHAR = 0xFFFF
WM_IME_STARTCOMPOSITION = 0x010D
WM_IME_ENDCOMPOSITION = 0x010E
WM_IME_COMPOSITION = 0x010F
WM_IME_NOTIFY = 0x0282
WM_IME_CHAR = 0x0286
IMN_CLOSECANDIDATE = 0x0004
IMN_OPENCANDIDATE = 0x0005
EM_SETSEL = 0x00B1
SUGGESTIONS_CLASS = "Astra.NavigationSuggestions"
INITIAL_TITLE = "Astra Fixture One \u2014 Astra"
TARGET_TITLE = "Astra Fixture Two \u2014 Astra"
QUERY = "\u6c34\u00e9\U0001f680"
CANDIDATE_CHARACTER = "\u9375"


def summarize_layouts(handles, is_ime):
    rows = {}
    for handle in dict.fromkeys(handles):
        language = f"{handle & 0xFFFF:04x}"
        counts = rows.setdefault(language, {"layouts": 0, "imm_layouts": 0})
        counts["layouts"] += 1
        counts["imm_layouts"] += bool(is_ime(handle))
    return dict(sorted(rows.items()))


def input_layout_inventory():
    user = ctypes.WinDLL("user32", use_last_error=True)
    imm = ctypes.WinDLL("imm32", use_last_error=True)
    keyboard_layouts = bind(
        user, "GetKeyboardLayoutList", ctypes.c_int, ctypes.c_int, ctypes.POINTER(wintypes.HANDLE),
    )
    is_ime = bind(imm, "ImmIsIME", wintypes.BOOL, wintypes.HANDLE)
    count = keyboard_layouts(0, None)
    if count <= 0:
        raise win_error("GetKeyboardLayoutList count")
    layouts = (wintypes.HANDLE * count)()
    copied = keyboard_layouts(count, layouts)
    if copied <= 0:
        raise win_error("GetKeyboardLayoutList layouts")
    return summarize_layouts((layout for layout in layouts[:copied] if layout), is_ime)


class ImeFixture(FixtureHandler):
    def do_GET(self):
        # The same listener is a rejecting proxy for any nonfixture traffic.
        if not self.path.startswith("/smoke/"):
            self.send_error(403)
            return
        request = urlsplit(self.path)
        if request.path == "/smoke/two":
            values = parse_qs(request.query).get("ime", [])
            with self.server.lock:
                self.server.ime_queries[tuple(values)] += 1
        super().do_GET()

    def do_CONNECT(self):
        self.send_error(403)


class ImeRun(FeatureRun):
    def __init__(self, args, fixture, profile, isolated):
        super().__init__(args, fixture, profile)
        self.isolated = isolated
        self.native = isolated.native()

    def suggestions(self):
        return any(self.class_name(hwnd) == SUGGESTIONS_CLASS for hwnd in self.windows())

    def queries(self):
        with self.fixture.lock:
            return dict(self.fixture.ime_queries)

    def ime(self, message, wparam=0, lparam=0):
        self.scalar(self.edit, message, wparam, lparam)

    def post_character(self, character):
        self.browser.post(self.edit, WM_UNICHAR, ord(character), 1)

    def expect_edit(self, description, value):
        self.wait(description, lambda: (
            self.browser.state(self.frame) == (INITIAL_TITLE, value)
            and self.isolated.active_edit(self.thread, self.frame, self.edit)
        ))

    def guarded_enter(self, description, character, expected):
        self.browser.key(self.edit, VK_RETURN)
        # A posted edit on the same queue confirms the prior Enter was processed.
        self.post_character(character)
        self.expect_edit(description, expected)
        assert_equal(self.suggestions(), False, f"Suggestions during {description}")
        assert_equal(self.queries(), {}, f"Loopback navigation during {description}")
        self.report[description] = {
            "address": expected, "suggestions_visible": False, "loopback_requests": 0,
        }

    def set_prefix(self, prefix):
        if not self.browser.send(self.edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(prefix)):
            raise SmokeFailure("The native address edit rejected the ASCII fixture prefix")
        self.browser.post(self.edit, EM_SETSEL, len(prefix), len(prefix))

    def frame_has_focus(self):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not self.isolated.gui(self.thread, ctypes.byref(info)):
            raise win_error("GetGUIThreadInfo Astra frame")
        return info.focus == self.frame

    def exercise_focus_loss(self, prefix):
        self.ime(WM_IME_STARTCOMPOSITION)
        self.ime(WM_IME_NOTIFY, IMN_OPENCANDIDATE, 0b100)
        self.wait("suggestions to hide before edit focus changes", lambda: not self.suggestions())
        scratch = "\u96ea"
        self.guarded_enter("preedit and candidate before focus loss", scratch, prefix + QUERY + scratch)

        # Target the isolated frame shortcut while the edit owns its composition keys.
        # The fixture leaves both composition and the candidate list open during this move.
        self.press(VK_F6)
        self.wait("native keyboard focus moves from the address edit to the owned frame", self.frame_has_focus)
        self.press(ord("L"), VK_CONTROL)
        self.wait("native keyboard focus returns to the same edit", lambda: (
            self.isolated.active_edit(self.thread, self.frame, self.edit)
        ))
        self.set_prefix(prefix)
        for character in QUERY:
            self.post_character(character)
        self.expect_edit("refocused address accepts a new Unicode draft", prefix + QUERY)
        self.wait("refocused address exposes suggestions", self.suggestions)
        assert_equal(self.queries(), {}, "Loopback navigation during focus transition")
        self.report["focus_loss"] = {
            "focus_moved_to_frame": True, "focus_returned_to_edit": True,
            "suggestions_restored": True, "loopback_requests": 0,
        }

    def exercise_candidate_commit(self, prefix):
        candidate_mask = 0b1000
        self.ime(WM_IME_NOTIFY, IMN_OPENCANDIDATE, candidate_mask)
        self.wait("suggestions to hide for a candidate without preedit", lambda: not self.suggestions())

        self.browser.key(self.edit, VK_F6)
        # Both messages use the same owned queue. Inspect focus after the edit
        # has processed the candidate character, which follows the shortcut.
        self.browser.post(self.edit, WM_IME_CHAR, ord(CANDIDATE_CHARACTER), 1)
        committed_query = QUERY + CANDIDATE_CHARACTER
        self.expect_edit("native IME character with edit focus retained", prefix + committed_query)
        assert_equal(self.suggestions(), False, "Suggestions while the candidate is still open")
        assert_equal(self.queries(), {}, "Loopback navigation while the candidate is still open")

        self.ime(WM_IME_NOTIFY, IMN_CLOSECANDIDATE, candidate_mask)
        self.wait("suggestions to return after the committed candidate closes", self.suggestions)
        self.expect_edit("committed candidate retained after close", prefix + committed_query)
        assert_equal(self.queries(), {}, "Loopback navigation after candidate close and before Enter")
        self.report["synthetic_candidate_commit"] = {
            "ordinary_edit_f6_moves_focus": True,
            "candidate_edit_f6_retains_focus": True,
            "address_after_close": prefix + committed_query,
            "suggestions_restored": True,
            "loopback_requests_before_enter": 0,
        }
        return committed_query

    def exercise(self):
        self.edit = self.browser.address(self.frame)
        self.thread = self.isolated.window_thread(self.browser, self.edit)
        self.press(ord("L"), VK_CONTROL)
        self.expect_edit("address focus", self.fixture.url("one"))
        assert_equal(self.scalar(self.edit, WM_UNICHAR, UNICODE_NOCHAR), 1, "Unicode input support")

        # Use the same edit HWND as the candidate shortcut check below.
        self.browser.key(self.edit, VK_F6)
        self.wait("ordinary F6 from the address edit moves focus to the frame", self.frame_has_focus)
        self.press(ord("L"), VK_CONTROL)
        self.expect_edit("ordinary F6 control returns to the address edit", self.fixture.url("one"))

        prefix = self.fixture.url("two") + "?ime="
        self.set_prefix(prefix)
        self.post_character(QUERY[0])
        self.expect_edit("first Unicode character", prefix + QUERY[:1])
        self.wait("initial address suggestions", self.suggestions)

        self.ime(WM_IME_STARTCOMPOSITION)
        self.wait("suggestions to hide during preedit", lambda: not self.suggestions())
        self.guarded_enter("preedit", QUERY[1], prefix + QUERY[:2])

        self.ime(WM_IME_NOTIFY, IMN_OPENCANDIDATE, 0b01)
        self.ime(WM_IME_NOTIFY, IMN_OPENCANDIDATE, 0b10)
        self.ime(WM_IME_ENDCOMPOSITION)
        self.ime(WM_IME_NOTIFY, IMN_CLOSECANDIDATE, 0b10)
        self.guarded_enter("remaining candidate list", QUERY[2], prefix + QUERY)
        self.ime(WM_IME_NOTIFY, IMN_CLOSECANDIDATE, 0b01)
        self.wait("suggestions to return after the last candidate closes", self.suggestions)
        self.report["suggestions_after_candidate_close"] = True

        self.ime(WM_IME_STARTCOMPOSITION)
        self.wait("suggestions to hide again during preedit", lambda: not self.suggestions())
        self.ime(WM_IME_COMPOSITION)  # A zero lParam signals composition cancellation.
        self.wait("suggestions to return after cancellation", self.suggestions)
        self.expect_edit("Unicode text retained after cancellation", prefix + QUERY)
        self.report["suggestions_after_composition_cancel"] = True

        self.exercise_focus_loss(prefix)
        committed_query = self.exercise_candidate_commit(prefix)
        self.browser.key(self.edit, VK_RETURN)
        self.wait("restored Enter routing to render the Unicode URL", lambda: (
            self.fixture.beacons("two") > 0 and self.browser.state(self.frame)[0] == TARGET_TITLE
        ))
        assert_equal(self.queries(), {(committed_query,): 1}, "Unicode query received by the loopback server")
        self.report["submitted_unicode_query"] = committed_query


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.timeout = 4
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=False)
    with args.exe.open("rb") as executable:
        report = {"exe": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    report["scope"] = "Native address edit Unicode and synthetic Win32 IME message routing"
    report["installed_ime_provider"] = "unverified"
    try:
        report["input_layout_inventory"] = input_layout_inventory()
        with disposable_workspace() as profile, loopback_fixture() as fixture:
            fixture.ime_queries = Counter()
            fixture.RequestHandlerClass = ImeFixture
            case = ImeRun(args, fixture, profile, isolated)
            report["checks"] = case.report
            env = {
                key: value for key, value in os.environ.items()
                if not key.upper().startswith("WEBVIEW2_")
            }
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server=http://127.0.0.1:{fixture.server_port}"
            )
            with patch.dict(os.environ, env, clear=True), case.session("address"):
                case.exercise()
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
