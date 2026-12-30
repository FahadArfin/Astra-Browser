"""Check Astra's passkey, screen sharing, and translation dialogs on Windows.

    python -B tests/native_tools.py --exe target/release/astra.exe --out out/native-tools

Uses a disposable profile, a loopback fixture, and process-owned window messages.
Use --passkeys-only to run the Windows Hello and WebAuthn capability checks alone.
"""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch

from features import FeatureRun, GW_OWNER, IDOK, WM_COMMAND
from site_information import MORE_SITE_INFORMATION, SITE_INFORMATION, click_site_action, open_site_subpanel, site_panel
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
INSECURE_HOST = "passkeys-availability.test"
INSECURE_TITLE = "Astra Insecure Passkey Fixture"
INSECURE_CAPABILITY = (
    "Passkeys require a secure context. Try opening the HTTPS version of this page."
)
RELOAD_TITLE = "Astra Passkey Fixture Before Reload"
RELOADED_TITLE = "Astra Passkey Fixture After Reload"
SITE_CHANGED = "The site changed. Open Site information again."
SHARING = "Screen sharing permission"
PAUSED = "Paused for all sites"
PAUSE_ROW = "Pause new requests for all sites until exit…"
RESUME_ROW = "Resume using site settings for all sites…"
PAUSE_PROMPT = "Pause new screen sharing requests for all sites until you resume or exit Astra?"
RESUME_PROMPT = "Resume using saved site settings in this Astra session?"
SELECTION = "Le navigateur affiche un texte local."
IDCANCEL = 2
DM_GETDEFID = 0x0400
DC_HASDEFID = 0x534B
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

async function passkeyCapability() {
    const credential = window.PublicKeyCredential;
    if (typeof credential !== 'function' ||
        typeof navigator.credentials?.create !== 'function' ||
        typeof navigator.credentials?.get !== 'function') return 'unsupported';
    if (typeof credential.isUserVerifyingPlatformAuthenticatorAvailable !== 'function') {
        return 'unknown';
    }
    try {
        const available = await credential.isUserVerifyingPlatformAuthenticatorAvailable();
        return available ? 'available' : 'unavailable';
    } catch {
        return 'failed';
    }
}

async function passkeyAutofill() {
    try {
        const available = await window.PublicKeyCredential?.isConditionalMediationAvailable?.();
        return typeof available === 'boolean' ? available : null;
    } catch {
        return null;
    }
}

(async () => {
    if (location.hostname === 'passkeys-availability.test') {
        if (location.protocol !== 'http:' || isSecureContext) return;
        document.title = 'Astra Insecure Passkey Fixture';
        await signal('one');
        return;
    }
    if (!isSecureContext || window.getSelection().toString() !== range.toString()) return;
    const real = await passkeyCapability();
    const autofill = real === 'unsupported' ? null : await passkeyAutofill();
    const replacementAvailable = real !== 'available';
    const replacementAutofill = autofill !== true;
    class FixtureCredential {
        static async isUserVerifyingPlatformAuthenticatorAvailable() {
            return replacementAvailable;
        }
        static async isConditionalMediationAvailable() {
            return replacementAutofill;
        }
    }
    Object.defineProperty(window, 'PublicKeyCredential', {value: FixtureCredential});
    Object.defineProperty(navigator, 'credentials', {
        value: {
            create() { throw new Error('Fixture has no credential creation'); },
            get() { throw new Error('Fixture has no credential retrieval'); },
        },
    });
    // Signal readiness only after the page's replacement gives a different result.
    const replacement = await passkeyCapability();
    if (replacement !== (replacementAvailable ? 'available' : 'unavailable') ||
        await passkeyAutofill() !== replacementAutofill) return;
    // The fixture server exposes four beacon counters. Use 'two' and 'three'
    // to record platform and autofill independently before signaling 'one'.
    const platformSignals = {available: 1, unavailable: 2, unsupported: 3, unknown: 4, failed: 5};
    for (let sent = 0; sent < platformSignals[real]; sent++) await signal('two');
    const autofillSignals = autofill === null ? 0 : autofill ? 2 : 1;
    for (let sent = 0; sent < autofillSignals; sent++) await signal('three');
    await signal('one');
})();
</script>"""

PASSKEY_RELOAD_PAGE = b"""<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">
<title>Astra Passkey Fixture Before Reload</title>
<script>
async function waitForReload() {
    const response = await fetch('/smoke/four', {cache:'no-store', credentials:'omit'});
    const armed = response.ok && (await response.text()).startsWith('<!doctype html><!--astra-reloaded-->');
    if (armed) {
        location.reload();
    } else {
        setTimeout(waitForReload, 150);
    }
}
addEventListener('load', async () => {
    await fetch('/smoke/ready/three', {cache:'no-store', credentials:'omit'});
    await waitForReload();
});
</script>"""

PASSKEY_RELOADED_PAGE = b"""<!doctype html><!--astra-reloaded-->
<meta charset="utf-8"><link rel="icon" href="data:,">
<title>Astra Passkey Fixture After Reload</title>
<script>
addEventListener('load', () => fetch('/smoke/ready/four', {cache:'no-store', credentials:'omit'}));
</script>"""

PASSKEY_STATES = {
    1: "A built-in authenticator such as Windows Hello is available.",
    2: (
        "WebAuthn is supported, but no built-in authenticator is available. "
        "The site may still let you use a phone or a security key."
    ),
    3: "WebView2 does not expose WebAuthn on this page.",
    4: "WebAuthn is supported, but this runtime cannot check for a built-in authenticator.",
    5: (
        "Could not check WebAuthn availability in this page's WebView2 context."
    ),
}
PASSKEY_AUTOFILL = {
    True: "Available on compatible sign-in forms.",
    False: "The browser reports that passkey suggestions are unavailable in this context.",
}


def windows_authenticator_capability():
    # Search System32 only. This API queries capability without opening a prompt.
    load_library_search_system32 = 0x00000800
    try:
        webauthn = ctypes.WinDLL("webauthn.dll", winmode=load_library_search_system32)
        available = bind(
            webauthn,
            "WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable",
            ctypes.c_long,
            ctypes.POINTER(w.BOOL),
        )
    except (OSError, AttributeError):
        return "The Windows authenticator availability API could not be loaded."

    present = w.BOOL()
    if available(ctypes.byref(present)) != 0:
        return "Windows could not check built-in authenticator availability."
    if present.value:
        return "Windows reports an available built-in authenticator."
    return (
        "Windows reports no available built-in authenticator. To check Windows Hello setup, "
        "go to Windows Settings → Accounts → Sign-in options."
    )


def windows_build():
    import winreg

    key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"
    access = winreg.KEY_QUERY_VALUE | winreg.KEY_WOW64_64KEY
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, key, 0, access) as current:
        build, build_type = winreg.QueryValueEx(current, "CurrentBuildNumber")
        revision, revision_type = winreg.QueryValueEx(current, "UBR")
    if (
        build_type != winreg.REG_SZ
        or revision_type != winreg.REG_DWORD
        or not build.isascii()
        or not build.isdecimal()
    ):
        raise SmokeFailure("Could not establish the Windows build for the Settings check")
    return int(build), revision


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
        return site_panel(self)

    def check_passkeys(self, evidence):
        # The fixture records the genuine result before replacing its own API.
        state = self.fixture.beacons("two")
        expected = PASSKEY_STATES.get(state)
        if not expected:
            raise SmokeFailure(
                "The fixture did not report a recognized WebAuthn capability"
            )
        autofill_state = self.fixture.beacons("three")
        if autofill_state > 2:
            raise SmokeFailure(
                "The fixture did not report a recognized passkey autofill capability"
            )
        autofill = (None, False, True)[autofill_state]
        evidence["passkeys_fixture"] = {
            "browser_capability": expected,
            "page_replacement_reports_available": state != 1,
            "passkey_autofill": autofill,
            "page_replacement_reports_autofill": autofill is not True,
            "windows_capability": windows_authenticator_capability(),
        }
        origin = self.fixture.url("one").rsplit("/smoke/", 1)[0]
        self.check_passkey_dialog(origin, evidence["passkeys_fixture"], evidence)

    def check_insecure_passkeys(self, evidence):
        origin = f"http://{INSECURE_HOST}:{self.fixture.server_port}"
        url = f"{origin}/smoke/two"
        before = self.fixture.beacons("one")
        self.browser.navigate(self.frame, url)
        self.wait(
            "insecure fixture beacon and native page title",
            lambda: self.fixture.beacons("one") > before
            and self.browser.state(self.frame) == (f"{INSECURE_TITLE} — Astra", url),
        )
        evidence["passkeys_fixture"] = {
            "origin": origin,
            "secure_context": False,
            "browser_capability": INSECURE_CAPABILITY,
            "windows_capability": windows_authenticator_capability(),
        }
        self.check_passkey_dialog(origin, evidence["passkeys_fixture"], evidence)

    def check_passkeys_after_same_url_reload(self, evidence):
        origin = f"http://{INSECURE_HOST}:{self.fixture.server_port}"
        url = f"{origin}/smoke/three"
        self.fixture.html = PASSKEY_RELOAD_PAGE
        before = self.fixture.beacons("three")
        self.browser.navigate(self.frame, url)
        self.wait(
            "the initial document before opening Site information",
            lambda: self.fixture.beacons("three") > before
            and self.browser.state(self.frame) == (f"{RELOAD_TITLE} — Astra", url),
        )
        menu = open_site_subpanel(self, self.open_site_information(), "More", MORE_SITE_INFORMATION)
        before = self.fixture.beacons("four")
        # Only arm the reload once Site information holds the old document.
        self.fixture.html = PASSKEY_RELOADED_PAGE
        self.wait(
            "the replacement document's load beacon",
            lambda: self.fixture.beacons("four") > before,
        )
        click_site_action(self, menu, PASSKEYS)

        def outcome():
            for dialog in self.windows():
                title = self.title(dialog)
                if title not in (SITE_INFORMATION, PASSKEYS):
                    continue
                if detail := self.child(dialog, "Edit"):
                    return dialog, title, self.text(detail)
            return None

        dialog, title, message = self.wait("passkey reload outcome", outcome)
        evidence.update(url=url, stale_dialog_title=title, stale_dialog_message=message)
        if (
            self.class_name(dialog) != "#32770"
            or self.get_window(dialog, GW_OWNER) != self.frame
        ):
            raise SmokeFailure("The stale-document dialog was not owned by the fixture frame")
        if title != SITE_INFORMATION or message != SITE_CHANGED:
            raise SmokeFailure("The same-URL reload did not invalidate the stale passkey check")
        self.close_dialog(dialog)
        self.wait(
            "the replacement document's native title and unchanged URL",
            lambda: self.browser.state(self.frame) == (f"{RELOADED_TITLE} — Astra", url),
        )
        evidence["reloaded_title"] = RELOADED_TITLE
        fixture = {
            "browser_capability": INSECURE_CAPABILITY,
            "windows_capability": windows_authenticator_capability(),
        }
        self.check_passkey_dialog(origin, fixture, evidence.setdefault("fresh_menu", {}))

    def check_passkey_dialog(self, origin, fixture, evidence):
        expected = fixture["browser_capability"]
        windows = fixture["windows_capability"]
        build = windows_build()
        evidence["windows_build"] = list(build)
        # Windows 11 22H2 added the Settings passkey manager at this build.
        settings_supported = build >= (22621, 2361)
        menu = open_site_subpanel(self, self.open_site_information(), "More", MORE_SITE_INFORMATION)
        click_site_action(self, menu, PASSKEYS)
        dialog = self.dialog(PASSKEYS)
        if (
            self.class_name(dialog) != "#32770"
            or self.get_window(dialog, GW_OWNER) != self.frame
        ):
            raise SmokeFailure("The passkey dialog was not owned by the fixture frame")
        detail = self.wait(
            "passkey dialog text control", lambda: self.child(dialog, "Edit")
        )
        message = self.text(detail)
        evidence["passkeys_dialog"] = message
        normalized = "\n".join(message.splitlines())
        if not normalized.startswith(f"{origin}\nWebView2 runtime · "):
            raise SmokeFailure("The passkey dialog did not identify the fixture origin and runtime")
        if f"\n\nBrowser capability\n{expected}\n\n" not in normalized:
            raise SmokeFailure(
                "The browser capability disagreed with the genuine WebAuthn result"
            )
        if f"\n\nWindows capability\n{windows}\n\n" not in normalized:
            raise SmokeFailure("The Windows capability disagreed with the system API")
        autofill = PASSKEY_AUTOFILL.get(fixture.get("passkey_autofill"))
        if autofill is None:
            if expected in (INSECURE_CAPABILITY, PASSKEY_STATES[3]):
                autofill = "This page cannot use passkey suggestions through WebAuthn."
            else:
                autofill = "The browser could not confirm support for passkey suggestions."
        if f"\n\nPasskey autofill\n{autofill}\n\n" not in normalized:
            raise SmokeFailure("Passkey autofill disagreed with the genuine WebAuthn result")
        website_guidance = (
            "\n\nWebsite sign-in\n"
            "If a saved passkey suggestion fails, cancel the prompt and try the site's passkey "
            "button or another sign-in option. "
            "This check does not look for saved passkeys."
        )
        if website_guidance not in normalized:
            raise SmokeFailure(
                "The dialog did not describe the scope of the passkey check"
            )

        cancel = self.item(dialog, IDCANCEL, required=False)
        default_button = self.scalar(dialog, DM_GETDEFID)
        if (SETTINGS_PROMPT in message) != settings_supported:
            raise SmokeFailure("Windows Settings prompt did not match the system build")
        if settings_supported:
            if default_button != ((DC_HASDEFID << 16) | IDCANCEL):
                raise SmokeFailure(
                    "Windows Settings confirmation must default to No"
                )
            evidence["passkeys_default_button"] = "No"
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
            if default_button != ((DC_HASDEFID << 16) | IDOK):
                raise SmokeFailure("Passkey information must default to Close")
            evidence["passkeys_default_button"] = "Close"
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

    def sharing_permissions(self, origin, expected_state):
        click_site_action(self, self.open_site_information(), "Site permissions")
        permissions = self.dialog(f"Site permissions · {origin}")
        _, rows = self.list_rows(permissions)
        sharing = [row for row in rows if row.startswith("Screen sharing · ")]
        expected = f"Screen sharing · {expected_state}"
        if sharing != [expected]:
            raise SmokeFailure(f"Expected {expected!r}, got {sharing!r}")
        return permissions, expected

    def sharing_choice(self, origin, state, choice):
        permissions, label = self.sharing_permissions(origin, state)
        self.select_row(permissions, label)
        settings = self.dialog(SHARING)
        target = f"{choice} · {origin}"
        if target not in self.list_rows(settings)[1]:
            raise SmokeFailure(f"Missing screen sharing choice {target!r}")
        self.select_row(settings, target)
        self.wait(
            "screen sharing settings to close", lambda: settings not in self.windows()
        )
        return label

    def check_screen_sharing(self, evidence):
        origin = self.fixture.url("one").rsplit("/smoke/", 1)[0]
        block = self.sharing_choice(origin, "Ask", "Block")
        restore = self.sharing_choice(origin, "Block", "Ask")
        permissions, restored = self.sharing_permissions(origin, "Ask")
        self.cancel(permissions)
        evidence["screen_sharing"] = [block, restore, restored]

    def sharing_override(self, origin, saved, *, paused, approve):
        permissions, label = self.sharing_permissions(origin, PAUSED if paused else saved)
        self.select_row(permissions, label)
        settings = self.dialog(SHARING)
        _, rows = self.list_rows(settings)
        suffix = " (when resumed)" if paused else ""
        if not rows or rows[0] != f"{saved} · {origin}{suffix}":
            raise SmokeFailure(f"Picker did not identify the saved {saved} rule for {origin}")
        action = RESUME_ROW if paused else PAUSE_ROW
        if action not in rows:
            raise SmokeFailure(f"Missing screen sharing choice {action!r}")
        self.select_row(settings, action)

        prompt = RESUME_PROMPT if paused else PAUSE_PROMPT

        def find_confirmation():
            for hwnd in self.windows():
                if (
                    self.title(hwnd) != SHARING
                    or self.class_name(hwnd) != "#32770"
                    or self.get_window(hwnd, GW_OWNER) != self.frame
                ):
                    continue
                detail = self.item(hwnd, 100, required=False)
                if detail and prompt in self.text(detail):
                    return hwnd
            return None

        confirmation = self.wait("the owned screen sharing confirmation", find_confirmation)
        if (
            self.text(self.item(confirmation, IDOK)) != "Yes"
            or self.text(self.item(confirmation, IDCANCEL)) != "No"
        ):
            raise SmokeFailure("Screen sharing confirmation must offer Yes and No")
        self.browser.post(confirmation, WM_COMMAND, IDOK if approve else IDCANCEL)
        self.wait(
            "screen sharing confirmation to close", lambda: confirmation not in self.windows()
        )

    def check_screen_sharing_pause(self, evidence):
        first_url = self.fixture.url("one")
        first_origin = first_url.rsplit("/smoke/", 1)[0]
        self.sharing_override(first_origin, "Ask", paused=False, approve=False)
        declined_pause = self.sharing_choice(first_origin, "Ask", "Block")
        self.sharing_override(first_origin, "Block", paused=False, approve=True)
        permissions, paused_first = self.sharing_permissions(first_origin, PAUSED)
        self.cancel(permissions)

        with loopback_fixture() as second:
            second.html = PAGE
            second_url = second.url("one")
            second_origin = second_url.rsplit("/smoke/", 1)[0]
            self.press(ord("T"), VK_CONTROL)
            self.wait(
                "a new tab after pausing sharing",
                lambda: self.browser.state(self.frame) == ("New tab — Astra", ""),
            )
            self.browser.navigate(self.frame, second_url)
            self.wait(
                "the second loopback origin",
                lambda: second.beacons("one")
                and self.browser.state(self.frame) == ("Astra Fixture One — Astra", second_url),
            )

            self.sharing_override(second_origin, "Ask", paused=True, approve=False)
            permissions, paused_second = self.sharing_permissions(second_origin, PAUSED)
            self.cancel(permissions)
            self.sharing_override(second_origin, "Ask", paused=True, approve=True)
            permissions, resumed_second = self.sharing_permissions(second_origin, "Ask")
            self.cancel(permissions)

            self.press(ord("W"), VK_CONTROL)
            self.wait(
                "the original loopback tab after closing the second",
                lambda: self.browser.state(self.frame) == ("Astra Fixture One — Astra", first_url),
            )

        resumed_first = self.sharing_choice(first_origin, "Block", "Ask")
        permissions, _ = self.sharing_permissions(first_origin, "Ask")
        self.cancel(permissions)
        evidence["screen_sharing_session_pause"] = {
            "declined_pause": declined_pause,
            "first_origin": {
                "origin": first_origin, "paused": paused_first, "resumed": resumed_first,
            },
            "second_origin": {
                "origin": second_origin, "declined_resume": paused_second, "resumed": resumed_second,
            },
        }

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
        if self.args.passkeys_only:
            # The loopback fixture handles requests itself and never forwards
            # them. WebView2 sees an ordinary non-loopback HTTP origin.
            env = {
                key: value
                for key, value in os.environ.items()
                if not key.upper().startswith("WEBVIEW2_")
            }
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                "--disable-background-networking "
                f"--proxy-server=http://127.0.0.1:{self.fixture.server_port}"
            )
            with patch.dict(os.environ, env, clear=True), self.session("loopback"):
                self.check_passkeys(evidence)
                self.check_insecure_passkeys(evidence.setdefault("insecure_origin", {}))
                self.check_passkeys_after_same_url_reload(
                    evidence.setdefault("same_url_reload", {})
                )
            return
        with self.session("loopback"):
            self.check_passkeys(evidence)
            self.check_translation(evidence)
            self.check_screen_sharing(evidence)
            self.check_screen_sharing_pause(evidence)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--live-translation",
        action="store_true",
        help="Send only the fixed dictionary query Hello from English to Spanish to MyMemory",
    )
    mode.add_argument(
        "--passkeys-only",
        action="store_true",
        help="Check only the Windows Hello and WebAuthn capability dialog",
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
