"""Exercise the native SponsorBlock panel against a public YouTube recording.

Use a video you have confirmed is public and has a sponsor segment at least
10 seconds long. The command needs explicit permission to contact YouTube and
to send the video ID's four-character hash prefix to SponsorBlock. The consent
dialog is exercised in a disposable, signed-out profile on an isolated desktop.
"""

import argparse
from contextlib import ExitStack
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import time
from types import SimpleNamespace
from unittest.mock import patch

from decoder import require_owned
from isolated_desktop import run_on_desktop
from media_controls import LB_GETCOUNT, LB_GETTEXT, LB_SETCURSEL, MediaBrowser
from migrate_live import MigrationBrowser
from mute_actions import MuteRun
from performance_settings import WM_COMMAND
from site_efficiency import runner
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, WM_CLOSE, bind, loopback_fixture
from twitch_chat_reclaim_live import owned_page
from wheel_live import IsolatedWheel
from wizard import IDOK, WM_CHAR, WM_CONTEXTMENU


TITLE = "SponsorBlock segments"
PROMPT = "Look up SponsorBlock segments?"
IDCANCEL = 2
STATUS, SEGMENTS, UNDO, AUTO_SKIP, JUMP_START = 101, 102, 104, 105, 106
BM_GETCHECK = 0x00F0
LBN_SELCHANGE = 1
GW_OWNER = 4
MINIMUM_SPAN = 10
TOLERANCE = 2
VIDEO_ID = re.compile(r"[a-zA-Z0-9_-]{11}")
SPONSOR_ROW = re.compile(r"Sponsor  ·  (\d+:[0-5]\d\.\d{2}) to (\d+:[0-5]\d\.\d{2})")
LOOKUP_READY = "Choose a segment to jump to its start or end, or skip the current segment."
LOOKUP_FAILURES = (
    "SponsorBlock has no matching segments for this video.",
    "Could not complete the secure connection to SponsorBlock.",
    "The SponsorBlock lookup timed out.",
    "SponsorBlock is rate limiting requests. Try again later.",
    "SponsorBlock returned an invalid or oversized response.",
    "SponsorBlock could not complete the lookup. Try again later.",
)
ASTRA_PLAYER_ROOT = "https://io.github.fahadarfin.astrabrowser/youtube/"
YOUTUBE_EMBED_ROOT = "https://www.youtube.com/embed/"
PLAYER_PREFLIGHT = r"""((id, pause = false) => {
    if (location.origin === 'https://accounts.google.com') return 'sign_in_required';
    if (location.origin === 'https://consent.youtube.com' ||
        location.origin === 'https://consent.google.com') return 'site_consent_required';
    if (location.origin !== 'https://www.youtube.com') return 'other_document';
    const watch = location.pathname === '/watch' &&
        new URLSearchParams(location.search).getAll('v').join(',') === id;
    if (!watch && location.pathname !== '/embed/' + id) return 'other_document';
    const visible = element => element.getClientRects().length > 0;
    const error = [...document.querySelectorAll(
        '#error-screen, yt-playability-error-supported-renderers, .ytp-error-content-wrap'
    )].filter(visible).map(element => element.innerText.slice(0, 400)).join(' ');
    if (/sign in|verify you.re|confirm you.re not a bot/i.test(error)) return 'sign_in_required';
    if (/video unavailable|video is private|not available|not available in your country/i.test(error)) {
        return 'video_unavailable';
    }
    const player = document.querySelector('#movie_player');
    const metadata = player?.getVideoData?.();
    const video = player?.querySelector('video.html5-main-video');
    if (player?.matches('.ad-showing, .ad-interrupting')) return 'ad_active';
    if (video?.error) return 'video_error';
    if (document.title.trim().length > 'YouTube'.length &&
        metadata?.video_id === id && metadata?.title && video?.readyState >= 1 &&
        video.videoWidth > 0 && video.seekable.length > 0 && Number.isFinite(video.duration)) {
        if (pause) video.pause();
        const button = player.querySelector('button.ytp-play-button');
        const bounds = button?.getBoundingClientRect();
        let point;
        if (bounds && bounds.width > 0 && bounds.height > 0) {
            const x = bounds.x + bounds.width / 2;
            const y = bounds.y + bounds.height / 2;
            if (button.contains(document.elementFromPoint(x, y))) point = {x, y};
        }
        return {position: video.currentTime, duration: video.duration, paused: video.paused,
            seeking: video.seeking, point, documentComplete: document.readyState === 'complete',
            documentGeneration: performance.timeOrigin};
    }
    return player ? 'player_not_ready' : 'document_not_ready';
})"""
PREFLIGHT_STATES = frozenset((
    "sign_in_required", "site_consent_required", "video_unavailable", "other_document",
    "video_ready", "player_not_ready", "document_not_ready", "ad_active", "video_error",
))
BLOCKING_STATES = frozenset(("sign_in_required", "site_consent_required", "video_unavailable"))


def seconds(clock):
    total = 0
    for part in clock.split(":"):
        total = total * 60 + float(part)
    return total


class SponsorBrowser(MediaBrowser, MigrationBrowser):
    """Use the existing native media controls and Job-owned window adapter."""

    def __init__(self, job, isolated):
        super().__init__(job)
        self.native = isolated.native()
        self.timeout = 12
        self.deadline = time.monotonic() + 52
        self.owner = bind(ctypes.WinDLL("user32", use_last_error=True),
                          "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)

    def wait(self, description, find, seconds=None):
        timeout = self.timeout
        self.timeout = min(timeout if seconds is None else seconds, self.deadline - time.monotonic())
        try:
            return super().wait(description, find)
        finally:
            self.timeout = timeout

    def tab_muted(self, frame):
        point = MuteRun.tab_anchor(SimpleNamespace(browser=self, frame=frame))
        self.post(frame, WM_CONTEXTMENU, frame, point)
        menu = self.wait("the tab context menu", lambda: next(iter(self.menus()), None))
        self.post(menu, WM_CHAR, ord("m"), 1)
        self.wait("the tab context menu to close", lambda: not self.menus())
        self.wait("native statistics to confirm the tab is muted", lambda: (
            "Tab muted" in self.shortcut_statistics(frame).partition("\n")[0].strip().split(" · ")
        ))

    def tab_picker(self, frame, report):
        report["native_picker_step"] = "browser_menu"
        self.post(frame, WM_CONTEXTMENU, frame, -1)
        main = self.wait("the browser menu", lambda: next(iter(self.menus()), None))
        self.post(main, WM_CHAR, ord("o"), 1)
        report["native_picker_step"] = "tools_menu"
        tools = self.wait("the Tools submenu", lambda: next(
            (menu for menu in self.menus() if menu != main), None,
        ))
        self.post(tools, WM_CHAR, ord("m"), 1)
        report["native_picker_step"] = "menus_dismissed"
        self.wait("the Tools menu to acknowledge Media controls", lambda: not self.menus())
        report["native_picker_step"] = "tab_picker"

        def ready():
            for window in self.owned_windows():
                if self.class_of(window) != "#32770" or self.owner(window, GW_OWNER) != frame:
                    continue
                title = self.caption(window)
                if title == "Control media on a tab":
                    return window
                if title == "Media controls":
                    detail = self.edit_text(self.control(window, 100))
                    report["native_picker_notice"] = (
                        "no_loaded_pages" if detail == "No loaded pages are ready for media controls."
                        else "other_media_controls_detail"
                    )
                    raise SmokeFailure("Astra opened a Media controls message instead of the picker")

        return self.wait("the native media tab picker", ready)

    def lookup_prompt(self, frame, report):
        report["consent_step"] = "select_tab"
        self.tab_picker(frame, report)
        self.choose("Control media on a tab", "", single=True)
        report["consent_step"] = "select_streaming_tools"
        self.choose("Media controls", "Streaming tools…")
        report["consent_step"] = "select_sponsorblock"
        self.choose("Streaming tools", "SponsorBlock segments…")
        report["consent_step"] = "read_permission"
        prompt = self.dialog(PROMPT)
        details = " ".join(self.edit_text(self.control(prompt, 100)).split())
        if self.owner(prompt, GW_OWNER) != frame or not all(phrase in details for phrase in (
            "four-character hash prefix", "https://sponsor.ajay.app", "network IP address",
            "personal, noncommercial purposes",
        )):
            raise SmokeFailure("The owned lookup consent prompt did not identify the service and data")
        return prompt

    def give_consent(self, prompt, allow):
        button_id = IDOK if allow else IDCANCEL
        button = self.control(prompt, button_id)
        if self.edit_text(button) != ("Yes" if allow else "No"):
            raise SmokeFailure("The lookup consent button had an unexpected label")
        self.post(prompt, WM_COMMAND, button_id, button)
        self.wait("the lookup prompt to close", lambda: not self.owns(prompt))

    def sponsor_row(self, panel, listing, count, duration, before):
        for index in range(count):
            buffer = ctypes.create_unicode_buffer(256)
            if self.send(listing, LB_GETTEXT, index, buffer) == ctypes.c_size_t(-1).value:
                raise SmokeFailure("A live segment row could not be read")
            match = SPONSOR_ROW.fullmatch(buffer.value)
            if not match:
                continue
            start, end = (seconds(value) for value in match.groups())
            if end - start < MINIMUM_SPAN or end >= duration - TOLERANCE or abs(before - end) < TOLERANCE:
                continue
            if self.scalar(listing, LB_SETCURSEL, index) != index:
                raise SmokeFailure("The native segment row could not be selected")
            self.post(panel, WM_COMMAND, (LBN_SELCHANGE << 16) | SEGMENTS, listing)
            return start, end
        raise SmokeFailure("No matching Sponsor row leaves enough room to observe the skip")

    def jump(self, panel, button_id, label, *expected):
        button = self.control(panel, button_id)
        self.wait(f"{label} to be enabled", lambda: self.is_enabled(button))
        if self.edit_text(button) != label:
            raise SmokeFailure("The native SponsorBlock action had an unexpected label")
        self.post(panel, WM_COMMAND, button_id, button)
        status = self.control(panel, STATUS)
        self.wait(f"the panel to report the {label} outcome", lambda: self.edit_text(status) in expected)


def runtime_version(job):
    versions = set()
    for pid in job.pids():
        handle = job.api.open_process(0x1000, False, pid)
        if not handle:
            continue
        try:
            path = ctypes.create_unicode_buffer(32768)
            size = wintypes.DWORD(len(path))
            if job.api.process_image(handle, 0, path, ctypes.byref(size)):
                executable = Path(path.value)
                if executable.name.lower() == "msedgewebview2.exe":
                    version = runner.browser_version(executable)
                    if re.fullmatch(r"\d+(?:\.\d+){3}", version):
                        versions.add(version)
        finally:
            job.api.close(handle)
    return next(iter(versions)) if len(versions) == 1 else None


class EmbedProbe:
    def __init__(self, probe, shell_url, video_id, report):
        self.probe = probe
        self.shell_url = shell_url
        self.embed_url = f"{YOUTUBE_EMBED_ROOT}{video_id}?playsinline=1&autoplay=1"
        self.report = report
        self.session = None

    def evaluate(self, expression):
        if not self.session:
            shell, embed = map(json.dumps, (self.shell_url, self.embed_url))
            if self.probe.evaluate(
                f"location.href === {shell} && document.querySelector('iframe[name=astra-player]')?.src === {embed}"
            ) is not True:
                self.report["embed_step"] = "waiting_for_official_frame"
                return None
            targets = self.probe.rpc("Target.getTargets", {}).get("targetInfos", ())
            matches = [target["targetId"] for target in targets
                       if target.get("type") == "iframe" and target.get("url") == self.embed_url]
            if len(matches) != 1:
                self.report["embed_step"] = "waiting_for_exact_diagnostic_target"
                return None
            self.session = self.probe.rpc("Target.attachToTarget", {
                "targetId": matches[0], "flatten": True,
            }).get("sessionId")
            if not self.session:
                return None
            self.report["embed_step"] = "observing_official_frame"
        return self.rpc("Runtime.evaluate", {
            "expression": expression, "returnByValue": True, "silent": True,
        }).get("result", {}).get("value")

    def rpc(self, method, params):
        if not self.session:
            raise SmokeFailure("The owned lightweight frame is unavailable")
        probe = self.probe
        require_owned(probe.job, probe.port)
        probe.request += 1
        probe.wire.send(json.dumps({
            "id": probe.request, "sessionId": self.session, "method": method, "params": params,
        }))
        deadline = time.monotonic() + 2
        while (remaining := deadline - time.monotonic()) > 0:
            reply = json.loads(probe.wire.recv(timeout=remaining))
            if reply.get("id") != probe.request:
                continue
            if "error" in reply:
                raise SmokeFailure("The owned lightweight frame rejected diagnostics")
            return reply.get("result", {})
        raise SmokeFailure("The owned lightweight frame did not answer")


def exercise(browser, fixture, url, video_id, probe, attach, report):
    report["stage"] = "muted_tab"
    frame = browser.wait("the owned Astra frame", lambda: next(iter(browser.frames()), None))
    fixture_url = fixture.url("one")
    browser.wait("the silent loopback fixture to load", lambda: (
        (browser.state(frame) or ("", ""))[1] == fixture_url and fixture.beacons("one")
    ))
    browser.tab_muted(frame)
    report["tab_muted_before_public_navigation"] = True
    report["stage"] = "loopback_native_picker"
    picker = browser.tab_picker(frame, report)
    browser.post(picker, WM_COMMAND, IDCANCEL)
    browser.wait("the local media picker to close", lambda: not browser.owns(picker))
    report["loopback_native_picker"] = True

    report["stage"] = "same_document_control"
    fragment = "#astra-document-test"
    if probe.evaluate(f"""(() => {{
        if (location.href !== {json.dumps(fixture_url)}) return false;
        history.pushState(null, '', {json.dumps(fragment)});
        return true;
    }})()""") is not True:
        raise SmokeFailure("The same-document loopback control could not update its history")
    browser.wait("the same-document address update", lambda: (
        (browser.state(frame) or ("", ""))[1] == fixture_url + fragment
    ))
    picker = browser.tab_picker(frame, report)
    browser.post(picker, WM_COMMAND, IDCANCEL)
    browser.wait("the same-document media picker to close", lambda: not browser.owns(picker))
    report["same_document_native_picker"] = True

    report["stage"] = "public_navigation"
    watch_url = f"https://www.youtube.com/watch?v={video_id}"
    browser.navigate(frame, watch_url)
    report["webview2_version"] = runtime_version(browser.job)
    if url.startswith(ASTRA_PLAYER_ROOT):
        report["stage"] = "switch_to_lightweight"
        report["lightweight_switch_step"] = "watch_document"
        watch = json.dumps(watch_url)

        def watch_complete():
            state = probe.evaluate(f"({PLAYER_PREFLIGHT})({json.dumps(video_id)})")
            if isinstance(state, str) and state in BLOCKING_STATES:
                report["player_preflight"] = state
                raise SmokeFailure("The public player reported a playback restriction")
            return probe.evaluate(f"location.href === {watch} && document.readyState === 'complete'") is True

        browser.wait("the public watch document to load", watch_complete)
        report["lightweight_switch_step"] = "native_confirmation"
        browser.key(frame, ord("K"), VK_CONTROL, VK_SHIFT)
        prompt = browser.dialog("Lightweight player")
        detail = browser.edit_text(browser.control(prompt, 100))
        if (browser.owner(prompt, GW_OWNER) != frame
                or not detail.startswith("Close the full page and play this video in the provider’s embedded player?")):
            raise SmokeFailure("Astra did not offer the official lightweight player")
        browser.give_consent(prompt, True)
        report["lightweight_switch_step"] = "official_address"
        browser.wait("Astra’s official lightweight address", lambda: (
            (browser.state(frame) or ("", ""))[1] == url
        ))
        probe = EmbedProbe(attach(url), url, video_id, report)

    report["stage"] = "public_player"
    def sample(*, pause=False):
        action = "true" if pause else "false"
        status = probe.evaluate(f"({PLAYER_PREFLIGHT})({json.dumps(video_id)}, {action})")
        if isinstance(status, dict):
            report["player_preflight"] = "video_ready"
            report["public_document_complete"] = status["documentComplete"]
            return status
        if isinstance(status, str) and status in PREFLIGHT_STATES:
            report["player_preflight"] = status
            if status == "ad_active":
                report["observed_active_preroll"] = True
            if status in BLOCKING_STATES:
                raise SmokeFailure("The public player reported a playback restriction")

    # The native lookup binds to the committed public route. The player can
    # still be initializing or showing a preroll when the consent dialog opens.
    document_url = (f"{YOUTUBE_EMBED_ROOT}{video_id}?playsinline=1&autoplay=1"
                    if url.startswith(ASTRA_PLAYER_ROOT) else url)
    expected_document = json.dumps(document_url)

    def public_document_loaded():
        sample()
        return ((browser.state(frame) or ("", ""))[1] == url
                and probe.evaluate(
                    f"location.href === {expected_document} && document.readyState !== 'loading'"
                ) is True)

    report["stage"] = "public_document_committed"
    browser.wait("the native address and committed public document", public_document_loaded, seconds=16)
    report["exact_public_document"] = True
    report["player_preflight_at_lookup"] = report.get("player_preflight")
    report["stage"] = "consent"
    browser.give_consent(browser.lookup_prompt(frame, report), False)
    if next(browser.tasks(TITLE), None):
        raise SmokeFailure("Declining lookup unexpectedly opened the segment panel")
    report["declined_first_prompt"] = True
    browser.give_consent(browser.lookup_prompt(frame, report), True)
    report["accepted_second_prompt"] = True

    report["stage"] = "live_lookup"
    panel = browser.dialog(TITLE)
    if browser.owner(panel, GW_OWNER) != frame:
        raise SmokeFailure("The native segment panel was owned by an unexpected window")
    status_field = browser.control(panel, STATUS)
    browser.wait("the lookup to complete", lambda: browser.edit_text(status_field)
                 != "Looking up SponsorBlock segments…")
    status = browser.edit_text(status_field)
    if status in LOOKUP_FAILURES:
        raise SmokeFailure(status)
    listing = browser.control(panel, SEGMENTS)
    rows = browser.scalar(listing, LB_GETCOUNT)
    if status != LOOKUP_READY or not 1 <= rows <= 128:
        raise SmokeFailure("The approved lookup did not return segment rows")
    report["rows"] = rows
    if browser.scalar(browser.control(panel, AUTO_SKIP), BM_GETCHECK) != 0:
        raise SmokeFailure("The fresh panel enabled automatic skipping without consent")

    initial = browser.wait("the requested public title and seekable video", sample)
    if (browser.state(frame) or ("", ""))[1] != url:
        raise SmokeFailure("The native address did not match the requested public video")
    report["stage"] = "public_video_playback"

    def toggle_playback(current):
        if not current.get("point"):
            browser.key(frame, 0x20, VK_CONTROL, VK_SHIFT)
            return
        for event in ("mousePressed", "mouseReleased"):
            probe.rpc("Input.dispatchMouseEvent", {
                "type": event, "button": "left", "clickCount": 1, **current["point"],
            })

    if initial["paused"]:
        toggle_playback(initial)

    stable = None
    def complete():
        nonlocal stable
        current = sample()
        if not current or not current["documentComplete"] or current["paused"]:
            stable = None
            return None
        if not stable or stable["documentGeneration"] != current["documentGeneration"]:
            stable = current
            return None
        elapsed = current["position"] - stable["position"]
        if elapsed >= 1:
            report["video_advanced_seconds"] = round(elapsed, 3)
            return current

    report["stage"] = "public_load_complete"
    browser.wait("the loaded public recording to play continuously", complete, seconds=30)

    report["stage"] = "pause_for_skip"
    browser.wait("the requested video accepted pause after any preroll", lambda: sample(pause=True), seconds=24)

    def paused():
        current = sample()
        if current and current["paused"] and not current["seeking"] and 0 <= current["position"] < current["duration"]:
            return current["position"], current["duration"]

    before, duration = browser.wait("the exact recording to pause", paused)
    report["duration_seconds"] = duration
    start, end = browser.sponsor_row(panel, listing, rows, duration, before)
    report.update(sponsor_segment_seconds=[start, end], initial_position_seconds=before)

    def position(name, target):
        def reached():
            current = paused()
            if current and current[1] == duration and abs(current[0] - target) <= TOLERANCE:
                return current

        value, _ = browser.wait("the native action's final playback position", reached)
        if browser.state(frame)[1] != url:
            raise SmokeFailure("The native address changed during the seek")
        report[name] = round(value, 3)

    report["stage"] = "jump_start"
    browser.jump(panel, JUMP_START, "Jump to segment start",
                 "Jumped to the segment start.", "Playback is already at the segment start.")
    position("start_position_seconds", start)

    report["stage"] = "skip_to_end"
    browser.jump(panel, IDOK, "Jump to end", "Jumped to the segment end.")
    position("end_position_seconds", end)
    if report["end_position_seconds"] - report["start_position_seconds"] < MINIMUM_SPAN - TOLERANCE:
        raise SmokeFailure("The paused recording did not make a measurable forward jump")

    report["stage"] = "undo"
    browser.jump(panel, UNDO, "Undo last jump", "Returned to the position before the last jump.")
    position("restored_position_seconds", start)
    browser.post(panel, WM_CLOSE)
    browser.wait("the native panel to close", lambda: not browser.owns(panel))


def run(desktop, executable, url, video_id, report):
    candidate = runner.Browser("Astra", executable, runner.browser_version(executable))
    report["astra_version"] = candidate.version
    runner.verify_profile_policy(candidate)
    with patch.dict(os.environ, ASTRA_DIAGNOSTIC_DESKTOP=desktop):
        isolated = IsolatedWheel()
    profile = runner.disposable_profile()
    try:
        with loopback_fixture() as fixture:
            port = runner.debug_port()
            fixture_url = fixture.url("one")
            argv, env = runner.browser_command(candidate, profile, [fixture_url], "fresh", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            with runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
                browser = SponsorBrowser(job, isolated)
                try:
                    with ExitStack() as streams:
                        def attach(address):
                            return streams.enter_context(owned_page(job, port, address))

                        exercise(browser, fixture, url, video_id, attach(fixture_url), attach, report)
                finally:
                    browser.process.close(browser.process.handle)
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise SmokeFailure("Could not remove the disposable profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--video-id", required=True, help="public YouTube video ID")
    parser.add_argument("--lightweight", action="store_true",
                        help="use Astra’s official lightweight YouTube embed")
    parser.add_argument("--allow-public-lookup", action="store_true", required=True,
                        help="allow YouTube playback and SponsorBlock's prefix request")
    args = parser.parse_args()
    executable = args.exe.resolve()
    if (sys.platform != "win32" or executable.name.lower() != "astra.exe"
            or not executable.is_file() or not VIDEO_ID.fullmatch(args.video_id)):
        parser.error("Use Windows, an Astra executable and an 11-character public video ID")
    args.out.mkdir(parents=True, exist_ok=False)
    with executable.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    url = (ASTRA_PLAYER_ROOT if args.lightweight else "https://www.youtube.com/watch?v=") + args.video_id
    report = {
        "sha256": digest, "started_utc": runner.timestamp(),
        "public_video_id": args.video_id, "stage": "isolation", "status": "inconclusive",
        "route": "lightweight" if args.lightweight else "watch",
    }
    try:
        run_on_desktop(lambda desktop: run(desktop, executable, url, args.video_id, report))
    except (OSError, RuntimeError) as error:
        # Native waits can include window titles. Keep only fixed diagnostic fields.
        report["error_type"] = type(error).__name__
        trace = error.__traceback__
        while trace and trace.tb_next:
            trace = trace.tb_next
        if trace:
            report["error_module"] = Path(trace.tb_frame.f_code.co_filename).name
            report["error_line"] = trace.tb_lineno
        if match := re.fullmatch(r"([A-Za-z0-9_()]+) failed \((\d+)\): .+", str(error)):
            report.update(win32_operation=match[1], win32_error=int(match[2]))
        if str(error) in LOOKUP_FAILURES:
            report["lookup_status"] = str(error)
    else:
        report.update(stage="complete", status="passed")
    (args.out / "sponsorblock.json").write_text(
        json.dumps(report, indent=2, allow_nan=False) + "\n", encoding="utf-8",
    )
    print(f"{report['status']} at {report['stage']}")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
