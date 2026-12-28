"""Test Astra's native close confirmation against a live loopback form.

    python tests/closing.py --exe target/release/astra.exe --out out/closing

Each case has its own disposable --data-dir. The fixture changes a textarea's
live value without changing its HTML default. No global keyboard input is used.
"""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from smoke import (
    Smoke,
    SmokeFailure,
    VK_CONTROL,
    WM_CLOSE,
    WM_GETTEXT,
    loopback_fixture,
    win_error,
)


WM_COMMAND = 0x0111
IDOK, IDCANCEL = 1, 2
FORM = b"""<!doctype html>
<meta charset="utf-8"><link rel="icon" href="data:,">
<form><label>Notes <textarea>Initial text</textarea></label></form>
<script>
addEventListener('pageshow', () => {
    const field = document.querySelector('textarea');
    const edited = location.pathname === '/smoke/two';
    if (edited) field.value = 'Local test draft';
    if ((field.value !== field.defaultValue) !== edited) return;
    document.title = edited ? 'Astra Fixture Two' : 'Astra Fixture One';
    const signal = key => fetch('/smoke/ready/' + key, {cache:'no-store'});
    signal(edited ? 'two' : 'one');
    if (edited) setInterval(() => {
        if (field.isConnected && field.value === 'Local test draft') signal('three');
    }, 250);
}, {once: true});
</script>"""


class Closing(Smoke):
    def prompt(self):
        found = []

        @self.native.enumerator
        def visit(hwnd, unused):
            if self.browser.owns(hwnd) and self.native.visible(hwnd):
                name = ctypes.create_unicode_buffer(64)
                self.native.class_name(hwnd, name, len(name))
                if name.value == "#32770":
                    self.native.window_title(hwnd, name, len(name))
                    if name.value == "Close pages?":
                        found.append(hwnd)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        if len(found) > 1:
            raise SmokeFailure("Multiple close prompts for one request")
        return found[0] if found else None

    def answer(self, started, choice):
        dialog = self.wait("unsaved changes prompt", self.prompt)
        # An unavailable probe also prompts after a three-second timeout.
        if time.monotonic() - started >= 3:
            raise SmokeFailure("Prompt too late to distinguish from a probe timeout")
        self.browser.require_owned(dialog)
        edit = self.native.find_child(dialog, None, "Edit", None)
        if not edit:
            raise SmokeFailure("Close prompt had no message")
        text = ctypes.create_unicode_buffer(512)
        self.browser.send(edit, WM_GETTEXT, len(text), text)
        if "unsaved changes" not in text.value:
            raise SmokeFailure("Unexpected close prompt message")
        self.browser.post(dialog, WM_COMMAND, choice)
        deadline = time.monotonic() + self.args.timeout
        while self.prompt() == dialog:
            if time.monotonic() >= deadline:
                raise SmokeFailure("Close prompt did not dismiss")
            time.sleep(0.05)

    def expect_exit(self):
        deadline = time.monotonic() + self.args.timeout
        while self.browser.process.poll() is None:
            if self.prompt():
                raise SmokeFailure("Unexpected close prompt")
            if time.monotonic() >= deadline:
                raise SmokeFailure("Astra did not exit after close")
            time.sleep(0.05)
        if self.browser.process.returncode != 0:
            raise SmokeFailure(
                f"Astra exited with code {self.browser.process.returncode}"
            )

    def run_case(self, edited):
        self.start(restore=False)
        try:
            (frame,) = self.wait("one Astra frame", lambda: self.window_count(1))
            self.blank_tab(frame)
            self.navigate(frame, "two" if edited else "one")
            if edited:
                loads = self.server.beacons("two")
                started = time.monotonic()
                self.browser.key(frame, ord("W"), VK_CONTROL)
                self.answer(started, IDCANCEL)
                before = self.server.beacons("three")
                self.wait(
                    "live draft after No",
                    lambda: self.server.beacons("three") >= before + 2,
                )
                if (
                    not self.has_page(frame, "two")
                    or self.server.beacons("two") != loads
                ):
                    raise SmokeFailure("Cancel replaced or reloaded the edited page")
                self.passed("Ctrl+W prompted and No preserved the live draft")
            started = time.monotonic()
            self.browser.post(frame, WM_CLOSE)
            if edited:
                self.answer(started, IDOK)
            self.expect_exit()
            self.passed(
                "Yes closed the edited window"
                if edited
                else "Unchanged form closed without a prompt"
            )
        finally:
            self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/closing"))
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
    }
    with loopback_fixture() as server:
        server.html = FORM
        for case in ("edited", "clean"):
            output = args.out / case
            output.mkdir(exist_ok=True)
            options = argparse.Namespace(**{**vars(args), "out": output})
            with tempfile.TemporaryDirectory(
                prefix="astra-close-", ignore_cleanup_errors=True
            ) as temp:
                test = Closing(options, Path(temp), server)
                report[case] = {"checks": test.checks, "status": "passed"}
                try:
                    test.run_case(case == "edited")
                except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
                    report[case].update(status="failed", failure=str(error))
                    print(f"FAIL  {case} - {error}", file=sys.stderr)
    failed = any(report[case]["status"] == "failed" for case in ("edited", "clean"))
    report["status"] = "failed" if failed else "passed"
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
