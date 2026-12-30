"""Check Astra's notification permission, native banner and web click callback.

    python -B tests/notifications.py --exe target/release/astra.exe --out out/notifications

The page creates silent notifications after an explicit grant in a fresh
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
import time

from features import FeatureRun, GW_OWNER, IDOK, LB_SETCURSEL, WM_COMMAND
from msaa_live import ROLE_PUSH_BUTTON, client_for
from site_information import BM_CLICK, SITE_INFORMATION, click_site_action, site_panel
from smoke import SmokeFailure, WM_CLOSE, WM_GETTEXT, bind, loopback_fixture

WM_SYSCOMMAND = 0x0112
SC_MINIMIZE = 0xF020
SC_RESTORE = 0xF120


PAGE = rb"""<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">
<title>Local notification test</title>
<h1>Notification fixture</h1>
<script>
const signal = key => fetch('/smoke/ready/' + key, {cache:'no-store', credentials:'omit'});
const background = new URLSearchParams(location.search).has('background');
function notify() { try {
    if (location.hostname !== '127.0.0.1' || Notification.permission !== 'granted')
        throw Error();
    // Native labels must discard directional formatting and preserve literal '&'.
    window.notice = new Notification('Local test update\u202e', {
        body: 'Notes & reminders are ready.\u2069', silent: true
    });
    notice.onclick = () => signal('three');
    notice.onerror = () => signal('four');
    if (background) notice.onshow = () => signal('one');
    signal('two');
} catch { signal('four'); } }
if (background) {
    document.addEventListener('visibilitychange', () => {
        if (document.hidden && !window.notice) notify();
    });
    document.title = 'Background notification ready';
} else { notify(); }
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
        with client_for(self, self.frame) as client:
            button = client.find(client.children(), SITE_INFORMATION, ROLE_PUSH_BUTTON)
            client.invoke(button)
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
        return self.banner_window()

    def banner_window(self):
        return next(
            (
                hwnd
                for hwnd in self.windows()
                if self.class_name(hwnd) == "AstraSiteNotification"
                and self.title(hwnd) == "Astra site notification"
            ),
            None,
        )

    def verify_minimized(self, checks):
        user = ctypes.WinDLL("user32")
        is_iconic = bind(user, "IsIconic", w.BOOL, w.HWND)
        foreground = bind(user, "GetForegroundWindow", w.HWND)
        url = self.fixture.url("two") + "?background=1"
        shown_before = self.fixture.beacons("one")
        created_before = self.fixture.beacons("two")
        self.browser.navigate(self.frame, url)
        self.wait(
            "background notification fixture",
            lambda: self.browser.state(self.frame)
            == ("Background notification ready — Astra", url),
        )
        self.browser.post(self.frame, WM_SYSCOMMAND, SC_MINIMIZE)
        try:
            self.wait("minimized Astra frame", lambda: is_iconic(self.frame))
            self.wait(
                "notification created while minimized",
                lambda: self.fixture.beacons("two") > created_before,
            )
            until = time.monotonic() + 1.0

            def stays_minimized():
                if (
                    not is_iconic(self.frame)
                    or foreground() == self.frame
                    or self.banner_window()
                    or self.fixture.beacons("one") != shown_before
                ):
                    raise SmokeFailure(
                        "A background notification was shown before the owner was restored"
                    )
                return time.monotonic() >= until

            self.wait("notification deferred without foreground activation", stays_minimized)
        finally:
            self.browser.post(self.frame, WM_SYSCOMMAND, SC_RESTORE)
        popup = self.wait("deferred banner after restore", self.banner_window)
        if self.get_window(popup, GW_OWNER) != self.frame or is_iconic(self.frame):
            raise SmokeFailure("The deferred banner was not shown in the restored owner")
        self.browser.post(popup, WM_CLOSE)
        self.wait("deferred banner dismissal", lambda: popup not in self.windows())
        checks.append("The minimized owner displayed the deferred banner on restore")
        self.fixture.html = b"<!doctype html><title>Notification fixture returned</title>"
        self.browser.navigate(self.frame, self.fixture.url("two"))
        self.wait(
            "permission fixture returned",
            lambda: self.browser.state(self.frame)
            == ("Notification fixture returned — Astra", self.fixture.url("two")),
        )

    def verify_permission(self, fixture, page, expected):
        url = fixture.url(page)
        title = f"Read notification permission ({expected})"
        success_before = fixture.beacons("one")
        failure_before = fixture.beacons("four")
        fixture.html = f"""<!doctype html><title>{title}</title>
        <script>
        const success = globalThis.Notification?.permission === '{expected}';
        fetch('/smoke/ready/' + (success ? 'one' : 'four'), {{cache:'no-store', credentials:'omit'}});
        </script>""".encode()
        self.browser.navigate(self.frame, url)

        def readback():
            if fixture.beacons("four") > failure_before:
                raise SmokeFailure(f"{url} did not observe {expected} notification permission")
            return (
                fixture.beacons("one") > success_before
                and self.browser.state(self.frame) == (f"{title} — Astra", url)
            )

        self.wait(f"{expected} notification permission at {url}", readback)

    def verify(self, checks):
        origin = f"http://127.0.0.1:{self.fixture.server_port}"
        with self.session("loopback"):
            self.set_permission(origin, "one", "Notifications", "Ask", "Allow")
            with loopback_fixture() as other_origin:
                self.verify_permission(other_origin, "one", "default")
            checks.append("Allow left the separate loopback origin at Ask")
            # Navigate after the grant so the page sees the new permission.
            self.fixture.html = PAGE
            self.browser.navigate(self.frame, self.fixture.url("two"))
            popup = self.wait("Astra site notification", self.banner)
            if self.get_window(popup, GW_OWNER) != self.frame:
                raise SmokeFailure("The notification banner is not owned by the fixture frame")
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
            self.browser.post(button, BM_CLICK)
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
            self.verify_minimized(checks)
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
                self.verify_permission(self.fixture, target, expected)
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
