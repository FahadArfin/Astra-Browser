"""Verify Astra closes a live loopback form without a generic warning.

    python tests/closing.py --exe target/release/astra.exe --out out/closing

Each case has its own disposable --data-dir. The fixture changes a textarea's
live value without changing its HTML default. No global keyboard input is used.
"""

import argparse
import ctypes
import hashlib
import json
import os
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
    loopback_fixture,
    win_error,
)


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
    fetch('/smoke/ready/' + (edited ? 'two' : 'one'), {cache:'no-store'});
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

    def expect_no_prompt(self):
        if self.prompt():
            raise SmokeFailure("Unexpected Astra close warning")

    def returned_to_original(self, frame):
        self.expect_no_prompt()
        return self.has_page(frame, "one")

    def expect_exit(self):
        deadline = time.monotonic() + self.args.timeout
        while self.browser.process.poll() is None:
            self.expect_no_prompt()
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
            self.navigate(frame, "one")
            if edited:
                self.browser.key(frame, ord("T"), VK_CONTROL)
                self.blank_tab(frame)
                self.navigate(frame, "two")
                self.browser.key(frame, ord("W"), VK_CONTROL)
                self.wait(
                    "Ctrl+W to close the edited tab and select the original tab",
                    lambda: self.returned_to_original(frame),
                )
                self.passed("Ctrl+W closed the edited form without a prompt")
                self.navigate(frame, "two")
            self.browser.post(frame, WM_CLOSE)
            self.expect_exit()
            self.passed(
                "Window close exited with an edited form and no prompt"
                if edited
                else "Window close exited with an unchanged form and no prompt"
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
    native = None
    if os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP"):
        from wheel_live import IsolatedWheel

        native = IsolatedWheel().native()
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
                if native is not None:
                    test.native = native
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
