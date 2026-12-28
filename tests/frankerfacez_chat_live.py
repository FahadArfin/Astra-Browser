"""Verify the pinned FrankerFaceZ publisher extension in signed-out Astra chat."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
from urllib.parse import urlsplit
from zipfile import BadZipFile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "benchmarks"))

import runner
from decoder import DiagnosticError
from extension_panel_live import (
    EMPTY, INSTALL, INSTALL_TITLE, MANAGER, SETTINGS_KEY, PanelBrowser, WM_COMMAND,
)
from isolated_desktop import run_on_desktop
from publisher_packages import MAX_ZIP_BYTES, PACKAGES, unpack
from smoke import SmokeFailure, WM_CLOSE, bind, loopback_fixture
from twitch_chat_reclaim_live import expect, owned_page
from wheel_live import IsolatedWheel
from wizard import disposable_workspace


PACKAGE = PACKAGES["frankerfacez"]
MANIFEST_SHA256 = "93de548c840c1a7d633bf6ba56220074833137e27493fccf5d3437c41e1ecb6f"
NAME = "FrankerFaceZ"
CHOICE = "Copy a FrankerFaceZ emote from this chat…"
PICKER = "Select a FrankerFaceZ chat emote to copy"
CHAT_SCAN = (ROOT / "crates/app/src/extension_ui/frankerfacez_chat.js").read_text(encoding="utf-8")
CHANNEL = re.compile(r"[A-Za-z0-9_]{1,25}")
CODE = re.compile(r"[a-zA-Z0-9_][a-zA-Z0-9_+.-]{0,63}")


class OwnedPanelBrowser(PanelBrowser):
    """Reuse native extension dialogs with a job-owned process and no proxy override."""

    def __init__(self, job, desktop):
        self.job = job
        # IsolatedWheel verifies the current thread's desktop and uses explicit
        # EnumDesktopWindows instead of the foreground-oriented benchmark poll.
        previous = os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP")
        os.environ["ASTRA_DIAGNOSTIC_DESKTOP"] = desktop
        try:
            self.native = IsolatedWheel().native()
        finally:
            if previous is None:
                os.environ.pop("ASTRA_DIAGNOSTIC_DESKTOP", None)
            else:
                os.environ["ASTRA_DIAGNOSTIC_DESKTOP"] = previous
        self.timeout = 8
        user = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, uint = wintypes.HWND, wintypes.UINT
        self.get_window = bind(user, "GetWindow", hwnd, hwnd, uint)
        self.get_parent = bind(user, "GetParent", hwnd, hwnd)
        self.control_id = bind(user, "GetDlgCtrlID", ctypes.c_int, hwnd)
        self.is_enabled = bind(user, "IsWindowEnabled", wintypes.BOOL, hwnd)
        self.enum_children = bind(user, "EnumChildWindows", wintypes.BOOL, hwnd,
                                  self.native.enumerator, wintypes.LPARAM)

    def ensure_running(self):
        if self.job.process.pid not in self.job.pids():
            raise SmokeFailure("The disposable Astra process exited")

    def owns(self, hwnd):
        return (self.native.pid(hwnd) == self.job.process.pid
                and self.job.process.pid in self.job.pids())


def stage_local_archive(archive, folder):
    snapshot = folder.parent / PACKAGE.asset
    with archive.open("rb") as source, snapshot.open("xb") as output:
        remaining = MAX_ZIP_BYTES
        digest = hashlib.sha256()
        while chunk := source.read(64 * 1024):
            remaining -= len(chunk)
            if remaining < 0:
                raise DiagnosticError("The publisher ZIP exceeds the staging limit")
            digest.update(chunk)
            output.write(chunk)
        if remaining == MAX_ZIP_BYTES:
            raise DiagnosticError("The publisher ZIP exceeds the staging limit")
        if digest.hexdigest() != PACKAGE.sha256:
            raise DiagnosticError("The ZIP did not match the pinned publisher build")
    unpack(snapshot, folder, PACKAGE)
    manifest = (folder / "manifest.json").read_bytes()
    if hashlib.sha256(manifest).hexdigest() != MANIFEST_SHA256:
        raise DiagnosticError("The extracted publisher manifest did not match its pin")


def enable_extensions(profile):
    database = profile / "profiles/Default/session.sqlite3"
    with closing(sqlite3.connect(database)) as db, db:
        row = db.execute(f"SELECT payload FROM session_rows {SETTINGS_KEY}").fetchone()
        if row is None:
            raise DiagnosticError("The disposable profile has no saved settings")
        settings = json.loads(row[0])
        if settings.get("extensions") is not False:
            raise DiagnosticError("The disposable profile was not initialized with extensions off")
        settings["extensions"] = True
        db.execute(f"UPDATE session_rows SET payload=? {SETTINGS_KEY}", (json.dumps(settings),))


def initialize_profile(browser, profile, desktop, checks):
    # Initialize on Astra's native Start page, without starting WebView2 or
    # relying on a website or proxy to open the browser frame.
    args, env = runner.browser_command(browser, profile, [], "fresh")
    args.append("--no-address-menu-clipboard")
    with runner.Job(runner.Windows(), args, env, desktop=desktop) as job:
        native = OwnedPanelBrowser(job, desktop)
        try:
            frame = native.first_frame()
        except SmokeFailure as error:
            checks["startup_profile_created"] = (profile / ".astra-data-v1").is_file()
            checks["startup_process_running"] = job.process.pid in job.pids()
            for dialog in native.owned_windows():
                if native.class_of(dialog) == "#32770" and native.caption(dialog) == "Astra Browser":
                    detail = native.edit_text(native.control(dialog, 100))
                    for prefix, reason in (
                        ("Could not open the browser window", "native frame creation failed"),
                        ("Unable to set the Astra application identity", "application identity failed"),
                        ("Choose a local drive for Astra data", "disposable data root was rejected"),
                        ("Choose a dedicated Astra data folder", "disposable data root was rejected"),
                        ("Cannot access the Astra data folder", "disposable data root was inaccessible"),
                    ):
                        if detail.startswith(prefix):
                            raise DiagnosticError(f"Astra startup failed: {reason}") from error
                    raise DiagnosticError("Astra startup showed an unrecognized error dialog") from error
            raise DiagnosticError("The disposable Astra process did not open a browser frame on the test desktop") from error
        checks["isolated_astra_window_observed"] = True
        native.post(frame, WM_CLOSE)
        if not runner.wait_for(lambda: not job.pids(), 6):
            raise DiagnosticError("The disposable profile could not be initialized and closed")
    enable_extensions(profile)
    checks["disposable_profile_initialized"] = True


def manage(browser, frame, state, listing=None):
    if listing is None:
        listing = browser.open_manager(frame, MANAGER)
    row = browser.choose(listing, f"{NAME}  ·  {state}  ·  ", prefix=True)
    extension_id = re.fullmatch(rf"{NAME}  ·  {state}  ·  ([a-p]{{32}})", row)
    if extension_id is None:
        raise DiagnosticError("The manager did not report the installed publisher ID")
    return browser.owned_dialog(frame, f"Manage {NAME} · {state}"), extension_id[1]


def close_manage(browser, frame, dialog):
    browser.close_dialog(dialog)
    browser.close_dialog(browser.owned_dialog(frame, MANAGER))


def evaluate_after_navigation(page, expression):
    try:
        return page.evaluate(expression)
    except DiagnosticError as error:
        # The target can publish its new URL just before Chromium makes the new
        # document's default script context available. Retry that scoped read.
        if str(error) != "The page rejected a diagnostic request":
            raise
        return None


def see_chat(job, port, url, extension_id, *, enabled, seconds, checks):
    route = urlsplit(url)
    args = json.dumps([f"{route.scheme}://{route.netloc}", route.path, extension_id])
    source = f"{CHAT_SCAN}(...{args})"
    with owned_page(job, port, url) as page:
        committed = f"location.href === {json.dumps(url)} && document.readyState === 'complete'"
        expect("the committed public chat document", lambda: evaluate_after_navigation(page, committed), min(seconds, 8))
        if enabled:
            expect("Twitch's public chat list", lambda: page.evaluate(
                "!!document.querySelector('.chat-scrollable-area__message-container')"), min(seconds, 8))
            checks["public_chat_list_observed"] = True
            bootstrap = """((expectedId) => {
                const entry = document.getElementById('ffz-script');
                if (document.body?.dataset.ffzSource !== 'extension' ||
                    document.body.dataset.ffzExtension !== expectedId ||
                    !(entry instanceof HTMLScriptElement)) return false;
                const src = new URL(entry.src);
                const instance = window.FrankerFaceZ?.get?.();
                return src.protocol === 'chrome-extension:' && src.hostname === expectedId &&
                    src.pathname === '/web/avalon.js' && !!instance && instance === window.ffz &&
                    instance.settings?.definitions?.has('chat.emotes.animated') === true;
            })"""
            expect("publisher bootstrap in public chat", lambda: page.evaluate(
                f"{bootstrap}({json.dumps(extension_id)})"), min(seconds, 8))
            checks["publisher_bootstrap_observed"] = True
            values = runner.wait_for(lambda: page.evaluate(source), seconds, 0.1)
            if values is None:
                return set()
            if not isinstance(values, list) or len(values) > 48 or any(
                not isinstance(code, str) or CODE.fullmatch(code) is None for code in values
            ):
                raise DiagnosticError("Publisher chat did not produce bounded emote codes")
            return set(values)

        no_publisher = """(() => {
            const navigation = performance.getEntriesByType('navigation')[0];
            const message = document.querySelector('.chat-scrollable-area__message-container '
                + ':is(.chat-line__message, [data-a-target="chat-line-message"])');
            return document.readyState === 'complete' && !!navigation?.loadEventEnd &&
                performance.now() - navigation.loadEventEnd > 1000 && !!message &&
                !document.getElementById('ffz-script') && !document.body?.dataset.ffzExtension &&
                !document.querySelector('img.ffz-emote[data-provider="ffz"]');
        })()"""
        expect("public chat messages with FrankerFaceZ disabled",
               lambda: evaluate_after_navigation(page, no_publisher), seconds)
        if page.evaluate(source) is not None:
            raise DiagnosticError("The disabled publisher still matched the emote scan")
        return set()


def exercise(job, desktop, port, folder, landing, chat_url, seconds, checks):
    browser = OwnedPanelBrowser(job, desktop)
    frame = browser.first_frame()
    checks["extension_session_window_observed"] = True
    with owned_page(job, port, landing) as page:
        expect("committed loopback landing page", lambda: page.evaluate("document.readyState === 'complete'"))
    checks["extension_session_loopback_loaded"] = True
    listing = browser.open_manager(frame, EMPTY)
    checks["empty_extension_manager_observed"] = True
    browser.choose(listing, INSTALL)
    browser.choose_folder(frame, folder)
    browser.confirm(frame, INSTALL_TITLE, (str(folder), NAME, f"Version {PACKAGE.version}"))
    checks["native_install_confirmed"] = True
    installed = browser.owned_dialog(frame, f"Manage {NAME} · Enabled")
    if CHOICE in browser.rows(installed)[1]:
        raise DiagnosticError("The chat action appeared on the loopback landing page")
    browser.close_dialog(installed)
    installed, extension_id = manage(browser, frame, "Enabled", browser.owned_dialog(frame, MANAGER))
    close_manage(browser, frame, installed)
    checks["native_review_and_offsite_guard"] = True

    job.astra_navigate(frame, chat_url)
    checks["public_chat_navigation_requested"] = True
    observed = see_chat(job, port, chat_url, extension_id, enabled=True, seconds=seconds, checks=checks)
    checks["publisher_emote_image_observed"] = bool(observed)
    if observed:
        installed, active_id = manage(browser, frame, "Enabled")
        if active_id != extension_id:
            raise DiagnosticError("The selected publisher identity changed during the check")
        browser.choose(installed, CHOICE)
        picker = browser.owned_dialog(frame, PICKER)
        rows = browser.rows(picker)[1]
        if not rows or len(rows) > 48 or not observed.intersection(rows) or any(CODE.fullmatch(row) is None for row in rows):
            raise DiagnosticError("The native picker did not list an independently observed emote")
        browser.close_dialog(picker)
        browser.wait("the browser frame to resume after canceling the picker", lambda: browser.is_enabled(frame))
        checks["native_picker_observed_and_canceled"] = True

    installed, _ = manage(browser, frame, "Enabled")
    checks["native_enabled_entry_reopened"] = True
    browser.choose(installed, "Disable")
    checks["native_disable_requested"] = True
    disabled, disabled_id = manage(browser, frame, "Disabled", browser.owned_dialog(frame, MANAGER))
    if disabled_id != extension_id or CHOICE in browser.rows(disabled)[1]:
        raise DiagnosticError("The disabled extension was still eligible for the chat action")
    close_manage(browser, frame, disabled)
    checks["native_disabled_action_absent"] = True
    job.astra_navigate(frame, landing)
    browser.wait("loaded loopback control before the fresh public chat",
                 lambda: browser.state(frame) == ("Astra Fixture One — Astra", landing))
    checks["loopback_control_between_chat_visits"] = True
    job.astra_navigate(frame, chat_url)
    see_chat(job, port, chat_url, extension_id, enabled=False, seconds=seconds, checks=checks)
    checks["disabled_fresh_chat_control"] = True
    if not observed:
        raise DiagnosticError("No publisher-rendered chat emote passed the scan during the observation window")


def run(exe, archive, desktop, channel, seconds, checks):
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    with disposable_workspace() as workspace, loopback_fixture() as server:
        folder = workspace / "publisher"
        stage_local_archive(archive, folder)
        landing = server.url("one")
        # Astra admits its loopback debugger only for the existing benchmark /
        # decoder disposable roots directly under the system temporary directory.
        profile = runner.disposable_profile()
        try:
            initialize_profile(browser, profile, desktop, checks)
            port = runner.debug_port()
            args, env = runner.browser_command(browser, profile, [landing], "fresh", port)
            args.append("--no-address-menu-clipboard")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            with runner.Job(runner.Windows(), args, env, desktop=desktop) as job:
                chat_url = f"https://www.twitch.tv/popout/{channel}/chat?popout="
                exercise(job, desktop, port, folder, landing, chat_url, seconds, checks)
        finally:
            checks["disposable_profile_removed"] = runner.remove_profile(profile, seconds=15)
            if not checks["disposable_profile_removed"]:
                raise DiagnosticError("Could not remove the disposable profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True, help="Original publisher ZIP from publisher_packages.py")
    parser.add_argument("--channel", required=True, help="An active public Twitch channel with FFZ emotes in chat")
    parser.add_argument("--seconds", type=int, choices=range(5, 61), default=25, metavar="5..60")
    parser.add_argument("--report", type=Path, help="Optional JSON output containing only provenance and check flags")
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or not exe.is_file() or exe.name.lower() != "astra.exe":
        parser.error("Use Windows and an Astra executable")
    if CHANNEL.fullmatch(args.channel) is None:
        parser.error("Use a Twitch login without a URL or query")
    with exe.open("rb") as stream:
        report = {"exe_sha256": hashlib.file_digest(stream, "sha256").hexdigest(),
                  "publisher_zip_sha256": PACKAGE.sha256, "status": "inconclusive", "checks": {}}
    try:
        run_on_desktop(lambda desktop: run(exe, args.archive, desktop, args.channel.lower(), args.seconds, report["checks"]))
        report["status"] = "passed"
    except DiagnosticError as error:
        report["reason"] = str(error)
    except (BadZipFile, OSError, RuntimeError, ValueError, sqlite3.Error) as error:
        # Native control exceptions can include window captions and response data.
        report["error_type"] = type(error).__name__
    result = json.dumps(report, indent=2) + "\n"
    if args.report:
        with args.report.open("x", encoding="utf-8") as stream:
            stream.write(result)
    print(result, end="")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
