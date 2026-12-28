"""Check Astra's notification permission, native banner and web click callback.

    python -B tests/notifications.py --exe target/release/astra.exe --out out/notifications

The page creates one silent notification after an explicit grant in a fresh
profile. Only the launched Astra process receives UI messages.
"""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from features import FeatureRun, IDOK, LB_SETCURSEL, WM_COMMAND
from site_information import click_site_action, site_panel
from smoke import SmokeFailure, WM_GETTEXT, bind, loopback_fixture, win_error


PAGE = rb"""<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">
<title>Local notification test</title>
<h1>Notification fixture</h1>
<script>
const signal = key => fetch('/smoke/ready/' + key, {cache:'no-store', credentials:'omit'});
try {
    if (location.hostname !== '127.0.0.1' || Notification.permission !== 'granted')
        throw Error();
    // Native labels must discard directional formatting and preserve literal '&'.
    window.notice = new Notification('Local test update\u202e', {
        body: 'Notes & reminders are ready.\u2069', silent: true
    });
    notice.onclick = () => signal('three');
    notice.onerror = () => signal('four');
    signal('two');
} catch { signal('four'); }
</script>"""


class Notifications(FeatureRun):
    def choose(self, title, label):
        dialog = self.dialog(title)
        control, rows = self.list_rows(dialog)
        if rows.count(label) != 1:
            raise SmokeFailure(f"Expected a unique {label!r} row in {title}")
        index = rows.index(label)
        if self.scalar(control, LB_SETCURSEL, index) != index:
            raise SmokeFailure("Could not select the requested permission")
        self.browser.post(dialog, WM_COMMAND, IDOK)

    def set_permission(self, origin, page, label, previous, choice):
        user = ctypes.WinDLL("user32", use_last_error=True)
        client = bind(user, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        edit = self.browser.address(self.frame)
        rect = w.RECT()
        if not edit or not self.native.window_rect(edit, ctypes.byref(rect)):
            raise SmokeFailure("Missing address control")
        # The Site information button sits one edit-height left of the text box.
        point = w.POINT(
            rect.left - (rect.bottom - rect.top), (rect.top + rect.bottom) // 2
        )
        self.browser.require_owned(self.frame)
        if not client(self.frame, ctypes.byref(point)):
            raise win_error("ScreenToClient")
        where = point.x | (point.y << 16)
        self.browser.post(self.frame, 0x0201, 1, where)
        self.browser.post(self.frame, 0x0202, 0, where)
        click_site_action(self, site_panel(self), "Site permissions")
        self.choose(f"Site permissions · {origin}", f"{label} · {previous}")
        if self.browser.state(self.frame)[1] != self.fixture.url(page):
            raise SmokeFailure("The active page changed before updating permission")
        self.choose(f"{label} permission", f"{choice} · {origin}")
        result = self.dialog("Site permissions")
        field = self.wait("permission status", lambda: self.child(result, "Edit"))
        message = ctypes.create_unicode_buffer(512)
        self.browser.send(field, WM_GETTEXT, len(message), message)
        if message.value.splitlines() != [origin, "", f"{label} · {choice}"]:
            raise SmokeFailure(f"Expected {label} {choice}, got {message.value!r}")
        self.close_dialog(result)

    def banner(self):
        if self.fixture.beacons("four"):
            raise SmokeFailure("Page could not create its granted notification")
        if self.fixture.beacons("two") != 1:
            return None
        return next(
            (
                hwnd
                for hwnd in self.windows()
                if self.class_name(hwnd) == "AstraSiteNotification"
                and self.title(hwnd) == "Astra site notification"
            ),
            None,
        )

    def verify(self, checks):
        origin = f"http://127.0.0.1:{self.fixture.server_port}"
        with self.session("loopback"):
            self.set_permission(origin, "one", "Notifications", "Ask", "Allow")
            checks.append("Allowed notifications only for the fixture origin")
            # Navigate after the grant so the page sees the new permission.
            self.fixture.html = PAGE
            self.browser.navigate(self.frame, self.fixture.url("two"))
            popup = self.wait("Astra site notification", self.banner)
            item = bind(
                ctypes.WinDLL("user32"), "GetDlgItem", w.HWND, w.HWND, ctypes.c_int
            )

            def control(identifier, cls, expected):
                self.browser.require_owned(popup)
                child = item(popup, identifier)
                if (
                    not child
                    or self.class_name(child) != cls
                    or not self.native.visible(child)
                ):
                    raise SmokeFailure(
                        f"Missing visible notification control {identifier}"
                    )
                value = ctypes.create_unicode_buffer(1024)
                self.browser.send(child, WM_GETTEXT, len(value), value)
                if value.value != expected:
                    raise SmokeFailure(
                        f"Unexpected notification text for control {identifier}"
                    )
                return child

            control(100, "Static", origin)
            control(101, "Static", "Local test update")
            control(102, "Static", "Notes & reminders are ready.")
            button = control(1001, "Button", "Open")
            self.capture(popup, self.args.out / "banner.png")
            checks.append("Native banner showed the exact origin, title and body")
            if self.fixture.beacons("three"):
                raise SmokeFailure("Page received a click before Open")
            self.browser.post(button, 0x00F5)  # BM_CLICK
            self.wait(
                "web notification click and banner dismissal",
                lambda: self.fixture.beacons("three") == 1
                and popup not in self.windows(),
            )
            if self.fixture.beacons("four"):
                raise SmokeFailure("Page reported a notification error")
            checks.append(
                "Open dismissed the banner and delivered the page click event"
            )
            # Read each setting back through WebView2. Never grant or request
            # hardware, location or clipboard access. No device is opened.
            for label in ("Camera", "Microphone", "Location", "Clipboard reads"):
                self.set_permission(origin, "two", label, "Ask", "Block")
                self.set_permission(origin, "two", label, "Block", "Ask")
                checks.append(f"{label} confirmed Ask, Block and reset to Ask")
            for page, target, previous, choice, expected in (
                ("two", "three", "Allow", "Block", "denied"),
                ("three", "four", "Block", "Ask", "default"),
            ):
                self.set_permission(origin, page, "Notifications", previous, choice)
                before = self.fixture.beacons("one")
                self.fixture.html = f"""<!doctype html><title>Read notification state</title>
                <script>
                const success = Notification.permission === '{expected}';
                fetch('/smoke/ready/' + (success ? 'one' : 'four'), {{cache:'no-store'}});
                </script>""".encode()
                self.browser.navigate(self.frame, self.fixture.url(target))
                self.wait(
                    "notification permission on a fresh document",
                    lambda: self.fixture.beacons("one") > before
                    or self.fixture.beacons("four"),
                )
                if self.fixture.beacons("four"):
                    raise SmokeFailure(
                        f"Page did not observe {expected} notification permission"
                    )
                checks.append(f"Fresh document confirmed {choice} as {expected}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/notifications"))
    parser.add_argument("--timeout", type=float, default=15)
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
        "checks": [],
    }
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-notify-", ignore_cleanup_errors=True
            ) as temp,
            loopback_fixture() as server,
        ):
            Notifications(args, server, Path(temp)).verify(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
