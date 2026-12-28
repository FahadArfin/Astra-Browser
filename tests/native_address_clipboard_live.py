"""Verify native address clipboard operations on an admitted hosted Windows VM."""

import argparse
import ctypes
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from address_ops_live import ADDRESS_CONTROL, EM_GETSEL, EM_SETSEL, PROFILE_ENV
from address_ops_live import WM_COPY, WM_CUT, WM_PASTE, AddressRun, StationBrowser
from address_ops_live import job_exit_code, launch_desktop_job
from hosted_clipboard import HOSTED_CLIPBOARD, require_hosted_candidate
from isolated_desktop import run_on_desktop
from smoke import SmokeFailure, VK_CONTROL, bind, win_error
from wheel_live import IsolatedWheel
from wizard import assert_equal


CF_UNICODETEXT = 13
PREFIX = "\U0001f9ed [start]"
SUFFIX = "[end]"
PLACEHOLDER = "[replace]"


def utf16_length(value):
    return len(value.encode("utf-16-le")) // 2


class NativeAddressClipboardRun(AddressRun):
    def require_exact_clipboard(self, expected):
        user = self.isolated.user
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        open_clipboard = bind(user, "OpenClipboard", w.BOOL, w.HWND)
        close_clipboard = bind(user, "CloseClipboard", w.BOOL)
        get_data = bind(user, "GetClipboardData", w.HANDLE, w.UINT)
        size = bind(kernel, "GlobalSize", ctypes.c_size_t, w.HANDLE)
        lock = bind(kernel, "GlobalLock", ctypes.c_void_p, w.HANDLE)
        unlock = bind(kernel, "GlobalUnlock", w.BOOL, w.HANDLE)
        expected_bytes = (expected + "\0").encode("utf-16-le")

        def try_open():
            self.authorize_clipboard(reading=True)
            return open_clipboard(None)

        self.wait("the fixture clipboard to be available for exact Unicode readback", try_open)
        try:
            # Recheck the owner while the clipboard is open so a competing
            # writer cannot replace the fixture before we read the payload.
            self.authorize_clipboard(reading=True)
            memory = get_data(CF_UNICODETEXT)
            if not memory or size(memory) < len(expected_bytes):
                raise SmokeFailure("The fixture clipboard lacks Unicode text of the expected length")
            pointer = lock(memory)
            if not pointer:
                raise win_error("GlobalLock(fixture Unicode clipboard)")
            try:
                if ctypes.string_at(pointer, len(expected_bytes)) != expected_bytes:
                    raise SmokeFailure("The fixture clipboard has different Unicode text")
            finally:
                unlock(memory)
        finally:
            if not close_clipboard():
                raise win_error("CloseClipboard(fixture Unicode readback)")

    def assert_selection(self, start, end):
        assert_equal(self.scalar(self.edit, EM_GETSEL), (end << 16) | start,
                     "Native address selection in UTF-16 units")

    def prepare_selection(self, token, start, end):
        self.edit_text(PREFIX + token + SUFFIX)
        self.scalar(self.edit, EM_SETSEL, start, end)
        self.assert_selection(start, end)

    def check_roundtrip(self, name, text, message, menu_label=None):
        start = utf16_length(PREFIX)
        end = start + utf16_length(text)
        original = PREFIX + text + SUFFIX
        before = self.clipboard_sequence()
        if menu_label is None:
            self.prepare_selection(text, start, end)
            self.clipboard_message(message)
        else:
            self.address_clipboard_menu_command(original, text, menu_label)
        self.wait(f"a new fixture clipboard value after {name}",
                  lambda: self.clipboard_sequence() not in (0, before))

        after_edit = original if message == WM_COPY else PREFIX + SUFFIX
        after_selection = end if message == WM_COPY else start
        self.wait(f"address text after {name}", lambda: self.address_text() == after_edit)
        self.assert_selection(start, after_selection)
        self.require_exact_clipboard(text)
        copied_sequence = self.clipboard_sequence()

        # Replace only the placeholder, preserving both neighbors and the
        # supplementary character before the selection in the address edit.
        if menu_label is None:
            self.prepare_selection(PLACEHOLDER, start, start + utf16_length(PLACEHOLDER))
            self.clipboard_message(WM_PASTE)
        else:
            self.address_clipboard_menu_command(PREFIX + PLACEHOLDER + SUFFIX, PLACEHOLDER, "&Paste")
        self.wait(f"exact native address text after {name} and paste",
                  lambda: self.address_text() == original)
        self.assert_selection(end, end)
        assert_equal(self.clipboard_sequence(), copied_sequence, "Clipboard sequence after paste")
        return {
            "clipboard_text": text,
            "address_after_copy_or_cut": after_edit,
            "selection_after_copy_or_cut_utf16": [start, after_selection],
            "address_after_paste": original,
            "caret_after_paste_utf16": end,
            "clipboard_sequence_changed": True,
            "paste_preserved_clipboard_sequence": True,
        }

    def run(self):
        # A fresh profile with no URL opens Astra's native blank tab. Remove
        # inherited WebView2 overrides even though this probe never navigates.
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        self.browser = StationBrowser(self.native, self.args.exe, self.profile, env, self.isolated, hosted=True)
        try:
            self.frame = self.wait("an owned Astra frame with an address edit", self.first_frame)
            self.edit = self.control(self.frame, ADDRESS_CONTROL)
            assert_equal(self.class_name(self.edit), "Edit", "Native address control class")
            assert_equal(self.browser.address(self.frame), self.edit, "Frame address control handle")
            self.press(ord("L"), VK_CONTROL)
            thread = self.isolated.window_thread(self.browser, self.frame)
            self.wait("native address focus", lambda: self.isolated.active_edit(thread, self.frame, self.edit))
            assert_equal(self.address_text(), "", "Address text on the fresh blank tab")
            self.report["initial_address"] = ""
            for name, text, message, menu_label in (
                ("edit_copy", "\u03a9 \u6c34 \U0001f680", WM_COPY, None),
                ("edit_cut", "e\u0301 \u2603 \U0001f642", WM_CUT, None),
                ("menu_copy", "\u00df \u6c34 \U0001f9ea", WM_COPY, "&Copy"),
                ("menu_cut", "\u03bb a\u0308 \U0001f4a7", WM_CUT, "Cu&t"),
            ):
                self.report[name] = self.check_roundtrip(name, text, message, menu_label)
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def launch_worker(args, desktop, profile):
    env = {**os.environ, "ASTRA_DIAGNOSTIC_DESKTOP": desktop, PROFILE_ENV: profile}
    command = [sys.executable, "-B", str(Path(__file__).resolve()), "--worker",
               "--exe", str(args.exe), "--out", str(args.out)]
    with launch_desktop_job(command, env, f"WinSta0\\{desktop}") as job:
        status = job_exit_code(job, 35000)
        if status is None:
            raise SmokeFailure("The native address clipboard worker exceeded 35 seconds")
        return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.clipboard_ops, args.timeout = True, 6
    result_path = args.out / "results.json"
    if not args.worker:
        args.out.mkdir(parents=True, exist_ok=False)
    report = {"clipboard_scope": HOSTED_CLIPBOARD, "phase": "hosted admission"}
    try:
        require_hosted_candidate(args.exe)
        report["sha256"] = os.environ["ASTRA_BUILD_SHA256"]
        if not args.worker:
            report["phase"] = "worker setup"
            with tempfile.TemporaryDirectory(prefix="astra-native-clipboard-", ignore_cleanup_errors=True) as profile:
                status = run_on_desktop(lambda desktop: launch_worker(args, desktop, profile))
            if result_path.is_file():
                return status
            raise SmokeFailure(f"The worker exited with code {status} without reporting results")

        report["phase"] = "native address"
        isolated = IsolatedWheel()
        profile = Path(os.environ[PROFILE_ENV]).resolve(strict=True)
        if not profile.is_dir() or any(profile.iterdir()):
            raise SmokeFailure("The native clipboard worker requires an empty disposable profile")
        test = NativeAddressClipboardRun(args, None, profile, isolated)
        report["checks"] = {"L232": test.report}
        test.run()
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, KeyError) as error:
        report.update(status="failed", failure=str(error))
    result_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
