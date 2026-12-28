"""Check Astra's passkey, screen sharing, and translation dialogs on Windows.

    python -B tests/native_tools.py --exe target/release/astra.exe --out out/native-tools

Uses a disposable profile, a loopback fixture, and process-owned window messages.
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

from features import FeatureRun, IDOK, WM_COMMAND
from smoke import (
    SmokeFailure,
    VK_CONTROL,
    VK_SHIFT,
    WM_GETTEXT,
    WM_SETTEXT,
    bind,
    loopback_fixture,
    win_error,
)


PASSKEYS = "Passkeys and Windows Hello"
SETTINGS_PROMPT = "Open Windows Settings to manage passkeys for all sites?"
SELECTION = "Le navigateur affiche un texte local."
IDCANCEL = 2
CB_GETCOUNT = 0x0146
CB_GETCURSEL = 0x0147
GWL_STYLE = -16
ES_READONLY = 0x0800

PAGE = b"""<!doctype html><html lang="fr"><meta charset="utf-8"><link rel="icon" href="data:,">
<title>Astra Fixture One</title>
<p id="sample">Le navigateur affiche un texte local.</p>
<script>
const signal = name => fetch('/smoke/ready/' + name, {cache:'no-store'});
const range = document.createRange();
range.selectNodeContents(document.getElementById('sample'));
window.getSelection().addRange(range);
(async () => {
    if (!isSecureContext || window.getSelection().toString() !== range.toString()) return;
    const credential = window.PublicKeyCredential;
    if (typeof credential !== 'function' || !navigator.credentials?.create ||
        !navigator.credentials?.get) {
        await signal('four');
    } else if (typeof credential.isUserVerifyingPlatformAuthenticatorAvailable !== 'function') {
        await Promise.all([signal('two'), signal('four')]);
    } else {
        const available = await credential.isUserVerifyingPlatformAuthenticatorAvailable();
        await signal(available ? 'two' : 'three');
    }
    await signal('one');
})();
</script>"""

PASSKEY_STATES = {
    ("two",): "A built-in authenticator such as Windows Hello is available.",
    ("three",): "WebAuthn is supported, but no built-in authenticator is available.",
    ("four",): "WebView2 does not expose WebAuthn on this page.",
    (
        "two",
        "four",
    ): "WebAuthn is supported, but this runtime cannot check for a built-in authenticator.",
}


class NativeToolsRun(FeatureRun):
    def __init__(self, args, fixture, profile):
        super().__init__(args, fixture, profile)
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.screen_to_client = bind(
            user32, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT)
        )
        self.get_item = bind(user32, "GetDlgItem", w.HWND, w.HWND, ctypes.c_int)
        self.get_style = bind(user32, "GetWindowLongW", w.LONG, w.HWND, ctypes.c_int)

    def item(self, dialog, control_id, required=True):
        self.browser.require_owned(dialog)
        control = self.get_item(dialog, control_id)
        if control:
            self.browser.require_owned(control)
        elif required:
            raise SmokeFailure(f"Native control {control_id} is missing")
        return control

    def text(self, control):
        value = ctypes.create_unicode_buffer(2048)
        self.browser.send(control, WM_GETTEXT, len(value), value)
        return value.value

    def open_site_information(self):
        # Locate the native toolbar glyph immediately left of the address edit.
        edit = self.browser.address(self.frame)
        rect = w.RECT()
        if not edit or not self.native.window_rect(edit, ctypes.byref(rect)):
            raise SmokeFailure("Astra's address control is unavailable")
        point = w.POINT(
            rect.left - (rect.bottom - rect.top), (rect.top + rect.bottom) // 2
        )
        self.browser.require_owned(self.frame)
        if not self.screen_to_client(self.frame, ctypes.byref(point)):
            raise win_error("ScreenToClient")
        if not (0 < point.x < 32768 and 0 < point.y < 32768):
            raise SmokeFailure("Site information button is outside the toolbar")
        where = point.x | (point.y << 16)
        self.browser.post(self.frame, 0x0201, 1, where)  # WM_LBUTTONDOWN
        self.browser.post(self.frame, 0x0202, 0, where)  # WM_LBUTTONUP
        return self.dialog("Site information")

    def check_passkeys(self, evidence):
        # The fixture sends its readiness beacon after recording the outcome.
        state = tuple(
            name for name in ("two", "three", "four") if self.fixture.beacons(name)
        )
        expected = PASSKEY_STATES.get(state)
        if not expected:
            raise SmokeFailure(
                "The fixture did not report a recognized WebAuthn capability"
            )
        self.select_row(self.open_site_information(), PASSKEYS)
        dialog = self.dialog(PASSKEYS)
        detail = self.wait(
            "passkey dialog text control", lambda: self.child(dialog, "Edit")
        )
        message = self.text(detail)
        evidence["passkeys_dialog"] = message
        paragraphs = message.splitlines()
        origin = self.fixture.url("one").rsplit("/smoke/", 1)[0]
        if not paragraphs or paragraphs[0] != origin:
            raise SmokeFailure("The passkey dialog did not identify the fixture origin")
        if expected not in message:
            raise SmokeFailure("The passkey dialog disagreed with the page capability")
        if "This check does not look for saved passkeys." not in message:
            raise SmokeFailure(
                "The dialog did not describe the scope of the passkey check"
            )

        cancel = self.item(dialog, IDCANCEL, required=False)
        if SETTINGS_PROMPT in message:
            if not cancel or self.text(cancel) != "No":
                raise SmokeFailure(
                    "Windows Settings confirmation is missing its No button"
                )
            if self.text(self.item(dialog, IDOK)) != "Yes":
                raise SmokeFailure(
                    "Windows Settings confirmation is missing its Yes button"
                )
            self.cancel(dialog)
            evidence["windows_settings"] = "Declined the Windows Settings launch"
        else:
            if cancel or self.text(self.item(dialog, IDOK)) != "Close":
                raise SmokeFailure("The passkey information dialog should offer Close")
            self.close_dialog(dialog)
            evidence["windows_settings"] = (
                "The dialog offered no Windows Settings launch"
            )

    def cancel(self, dialog):
        self.item(dialog, IDCANCEL)
        self.browser.post(dialog, WM_COMMAND, IDCANCEL)
        self.wait(
            "dialog to close after cancellation", lambda: dialog not in self.windows()
        )

    def check_screen_sharing(self, evidence):
        origin = self.fixture.url("one").rsplit("/smoke/", 1)[0]
        states = []
        evidence["screen_sharing"] = states
        for before, after in (("Ask", "Block"), ("Block", "Ask"), ("Ask", None)):
            self.select_row(self.open_site_information(), "Site permissions")
            permissions = self.dialog(f"Site permissions · {origin}")
            _, rows = self.list_rows(permissions)
            sharing = [row for row in rows if row.startswith("Screen sharing · ")]
            states.extend(sharing)
            expected = f"Screen sharing · {before}"
            if sharing != [expected]:
                raise SmokeFailure(f"Expected {expected!r}, got {sharing!r}")
            if after is None:
                self.cancel(permissions)
                return

            self.select_row(permissions, expected)
            settings = self.dialog("Screen sharing permission")
            self.select_row(settings, f"{after} · {origin}")
            self.wait(
                "screen sharing settings to close",
                lambda: settings not in self.windows(),
            )

    def check_translation(self, evidence):
        self.press(ord("Y"), VK_CONTROL, VK_SHIFT)
        dialog = self.dialog("Translate text")
        source, from_language, to_language, result = (
            self.item(dialog, control_id) for control_id in (100, 101, 102, 103)
        )
        if self.text(source) != SELECTION:
            raise SmokeFailure(
                "Translate text did not prefill the fixture's selected text"
            )
        evidence["translation_selection"] = SELECTION
        for combo in (from_language, to_language):
            size = self.scalar(combo, CB_GETCOUNT)
            selected = self.scalar(combo, CB_GETCURSEL)
            if size < 2 or not 0 <= selected < size:
                raise SmokeFailure(
                    "A language combo did not have a valid default selection"
                )
        self.browser.require_owned(source)
        if self.get_style(source, GWL_STYLE) & ES_READONLY:
            raise SmokeFailure("The translation input is read-only")
        self.browser.require_owned(result)
        if not self.get_style(result, GWL_STYLE) & ES_READONLY:
            raise SmokeFailure("The translation result is editable")

        if not self.browser.send(
            source, WM_SETTEXT, 0, ctypes.create_unicode_buffer("")
        ):
            raise SmokeFailure("The translation input could not be cleared")
        if self.text(source):
            raise SmokeFailure(
                "The input must be empty before submitting the blank-text check"
            )
        self.browser.post(dialog, WM_COMMAND, IDOK)
        expected = "Enter text to translate."
        self.wait("the local empty-text guard", lambda: self.text(result) == expected)
        evidence["translation_empty_guard"] = expected
        if self.args.live_translation:
            # Only the fixed public dictionary query is sent. Never submit page text.
            self.scalar(from_language, 0x014E, 0)
            self.scalar(to_language, 0x014E, 1)
            self.browser.send(
                source, WM_SETTEXT, 0, ctypes.create_unicode_buffer("Hello")
            )
            if (
                self.text(source) != "Hello"
                or self.scalar(from_language, CB_GETCURSEL) != 0
                or self.scalar(to_language, CB_GETCURSEL) != 1
            ):
                raise SmokeFailure("Could not prepare the public dictionary query")
            self.browser.post(dialog, WM_COMMAND, IDOK)

            def response():
                current = self.text(result)
                if current and current not in (expected, "Translating…"):
                    return current
                return None

            answer = self.wait("the MyMemory response", response)
            evidence["translation_answer"] = answer
            if self.text(self.item(dialog, 106)) != "5 / 500 bytes":
                raise SmokeFailure("Translation byte counter did not update")
            self.capture(dialog, self.args.out / "translation.png")
            if "hola" not in answer.casefold():
                raise SmokeFailure("No verified Spanish greeting returned")
        self.cancel(dialog)

    def verify(self, evidence):
        with self.session("loopback"):
            self.check_passkeys(evidence)
            self.check_translation(evidence)
            self.check_screen_sharing(evidence)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--live-translation",
        action="store_true",
        help="Send only the fixed dictionary query Hello from English to Spanish to MyMemory",
    )
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/native-tools"))
    parser.add_argument("--timeout", type=float, default=20)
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
        "checks": {},
    }
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-native-tools-", ignore_cleanup_errors=True
            ) as temp,
            loopback_fixture() as server,
        ):
            server.html = PAGE
            NativeToolsRun(args, server, Path(temp)).verify(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
