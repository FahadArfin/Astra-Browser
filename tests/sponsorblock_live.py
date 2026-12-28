"""Exercise the native SponsorBlock panel against a public YouTube recording.

Use a video you have confirmed is public and has a sponsor segment at least
10 seconds long. The command needs explicit permission to contact YouTube and
to send the video ID's four-character hash prefix to SponsorBlock. The consent
dialog is exercised in a disposable, signed-out profile on an isolated desktop.
Any active preroll must finish before the seek. The check observes playback at
the start, end and restored position after the actual native panel actions.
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
from urllib.parse import parse_qs, urlsplit

from decoder import require_owned
from isolated_desktop import run_on_desktop
from media_controls import LB_GETCOUNT, LB_GETTEXT, LB_SETCURSEL, PICKER_RESULTS, MediaBrowser
from migrate_live import MigrationBrowser
from mute_actions import MuteRun
from performance_settings import WM_COMMAND
from site_efficiency import runner
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, WM_CLOSE, bind, loopback_fixture
from twitch_chat_reclaim_live import owned_page
from wheel_live import IsolatedWheel
from msaa_live import click_main_menu
from wizard import BM_CLICK, IDOK, WM_CHAR, WM_CONTEXTMENU


TITLE = "SponsorBlock segments"
PROMPT = "Look up SponsorBlock segments?"
IDCANCEL = 2
STATUS, SEGMENTS, UNDO, AUTO_SKIP, JUMP_START = 101, 102, 104, 105, 106
BM_GETCHECK = 0x00F0
LBN_SELCHANGE = 1
GW_OWNER = 4
MINIMUM_SPAN = 10
TOLERANCE = 0.5
AUTO_TOLERANCE = 2.0
PLAYBACK_TIMEOUT = 25
RUN_TIMEOUT = 44
MAX_PRECONSENT_REBINDS = 2
PAGE_CHANGED = "The YouTube video changed. Open SponsorBlock segments again."
SEEK_FAILURES = {
    PAGE_CHANGED: "page_changed",
    "The requested position does not match this version of the video.": "timing_mismatch",
    "Wait for the main video to load and finish any ads. This control requires a seekable recording.":
        "player_unavailable",
}
VIDEO_ID = re.compile(r"[a-zA-Z0-9_-]{11}")
SPONSOR_ROW = re.compile(r"Sponsor  ·  (\d+:[0-5]\d\.\d{2,3}) to (\d+:[0-5]\d\.\d{2,3})")
LOOKUP_READY = "Choose a segment to jump to its start or end, or skip the current segment."
LOOKUP_FAILURES = (
    "SponsorBlock has no matching segments for this video.",
    "Could not complete the secure connection to SponsorBlock.",
    "The SponsorBlock lookup timed out.",
    "SponsorBlock is rate limiting requests. Try again later.",
    "SponsorBlock returned an invalid or oversized response.",
    "SponsorBlock could not complete the lookup. Try again later.",
)
WATCH_ROOT = "https://www.youtube.com/watch?v="
WATCH_HOSTS = frozenset(("www.youtube.com", "youtube.com"))
ASTRA_PLAYER_ROOT = "https://io.github.fahadarfin.astrabrowser/youtube/"
YOUTUBE_EMBED_ROOT = "https://www.youtube.com/embed/"
PLAYER_PREFLIGHT = r"""((id, url, generation = null, pause = false, resumeAt = null) => {
    if (location.origin === 'https://accounts.google.com') return 'sign_in_required';
    if (location.origin === 'https://consent.youtube.com' ||
        location.origin === 'https://consent.google.com') return 'site_consent_required';
    const embed = url.startsWith('https://www.youtube.com/embed/');
    if (embed) {
        if (self === top || parent !== top || name !== 'astra-player' ||
            location.ancestorOrigins[0] !== 'https://io.github.fahadarfin.astrabrowser') {
            return 'embed_frame_mismatch';
        }
        if (location.href !== url) return 'embed_address_mismatch';
    } else {
        const current = new URL(location.href);
        if (self !== top || !['https://www.youtube.com', 'https://youtube.com'].includes(current.origin) ||
            current.username || current.password || current.pathname !== '/watch') {
            return 'watch_route_mismatch';
        }
        const ids = current.searchParams.getAll('v');
        if (ids.length !== 1) return 'watch_video_id_ambiguous';
        if (ids[0] !== id) return 'watch_video_id_mismatch';
    }
    if (generation !== null && performance.timeOrigin !== generation) return 'document_replaced';
    const documentState = {
        documentCommitted: document.readyState !== 'loading',
        documentComplete: document.readyState === 'complete',
        documentGeneration: performance.timeOrigin,
        watchAddressVariant: !embed && location.href !== url,
    };
    const observed = (state, playback = null) => ({state, playback, ...documentState});
    const visible = element => element.getClientRects().length > 0;
    const error = [...document.querySelectorAll(
        '#error-screen, yt-playability-error-supported-renderers, .ytp-error-content-wrap'
    )].filter(visible).map(element => element.innerText.slice(0, 400)).join(' ');
    if (/sign in|verify you.re|confirm you.re not a bot/i.test(error)) return 'sign_in_required';
    if (/video unavailable|video is private|not available|watch on youtube|playback on other websites/i.test(error)) {
        return 'video_unavailable';
    }
    const player = document.querySelector('#movie_player');
    const metadata = player?.getVideoData?.();
    const video = player?.querySelector('video.html5-main-video');
    if (player?.matches('.ad-showing, .ad-interrupting')) return observed('ad_active');
    if (video?.error) return observed('video_error');
    const container = player?.closest('ytd-watch-flexy');
    const containerId = container?.getAttribute('video-id');
    if (video?.mediaKeys || player?.matches('.ytp-live') || container?.hasAttribute('is-live')) {
        return 'unsupported_media';
    }
    if ((!containerId || containerId === id) && metadata?.video_id === id &&
        metadata?.title && video?.readyState >= 1 &&
        video.videoWidth > 0 && video.seekable.length > 0 &&
        Number.isFinite(video.duration) && video.duration > 0) {
        const dialog = [...document.querySelectorAll('[role=dialog],dialog[open]')].some(visible);
        if (pause) video.pause();
        let resumed = false;
        if (resumeAt !== null && generation !== null && !pause && !dialog &&
            documentState.documentComplete && document.visibilityState === 'visible' &&
            video.paused && !video.seeking && !video.ended &&
            Math.abs(video.currentTime - resumeAt) < 0.5) {
            // Resume the exact recording we paused. Only Astra's native
            // segment commands may move the playback position.
            video.play().catch(() => {});
            resumed = !video.paused;
        }
        let point;
        let control = 'none';
        const buttons = [...player.querySelectorAll(
            '.ytp-large-play-button, .ytp-play-button, button[aria-label="Play"], ' +
            'button[aria-label="Play (k)"], button[aria-label="Play video"]'
        )];
        // The newer official embed presents a single cued Play control as
        // a sibling of #movie_player. The video itself sits offscreen.
        const cue = embed && video.paused && document.elementFromPoint(
            innerWidth / 2, innerHeight / 2
        )?.closest('cued-overlay > button');
        if (cue && document.querySelectorAll('cued-overlay > button').length === 1) {
            buttons.push(cue);
        }
        for (const button of buttons) {
            if (!button.matches('button, [role=button]') || button.disabled ||
                button.getAttribute('aria-disabled') === 'true') continue;
            const bounds = button.getBoundingClientRect();
            if (bounds.width <= 0 || bounds.height <= 0) continue;
            const x = bounds.x + bounds.width / 2;
            const y = bounds.y + bounds.height / 2;
            if (button.contains(document.elementFromPoint(x, y))) {
                point = {x, y};
                control = button === cue ? 'cued_play' : 'play_button';
                break;
            }
        }
        // In the compact embed the controls may auto-hide. Use the visible
        // video itself only when it is the actual, unobstructed hit target.
        const box = video.getBoundingClientRect();
        const x = box.x + box.width / 2, y = box.y + box.height / 2;
        const hit = document.elementFromPoint(x, y);
        if (!point && video.paused && box.width > 0 && box.height > 0 && hit === video) {
            point = {x, y};
            control = 'video';
        }
        return observed('video_ready', {
            layout: [innerWidth, innerHeight, player.clientWidth, player.clientHeight,
                Math.round(box.x), Math.round(box.y), Math.round(box.width), Math.round(box.height)],
            visible: document.visibilityState === 'visible',
            dialog, resumed,
            control, controls: buttons.length, center: hit === video ? 'video' :
                !hit ? 'outside' : hit.closest('.ytp-cued-thumbnail-overlay, cued-overlay') ? 'poster' :
                hit.closest('.ytp-large-play-button, .ytp-play-button') ? 'button' :
                player.contains(hit) ? 'player' : 'covered',
            position: video.currentTime, duration: video.duration, paused: video.paused,
            seeking: video.seeking, point, documentComplete: documentState.documentComplete,
            documentGeneration: documentState.documentGeneration,
            seekable: Array.from({length: Math.min(video.seekable.length, 64)}, (_, i) =>
                [video.seekable.start(i), video.seekable.end(i)]),
        });
    }
    if ((metadata?.video_id && metadata.video_id !== id) || (containerId && containerId !== id)) {
        return observed('player_video_id_mismatch');
    }
    return observed(player ? 'player_not_ready' : 'document_not_ready');
})"""
BLOCKING_STATES = frozenset((
    "sign_in_required", "site_consent_required", "video_unavailable", "unsupported_media",
))
ROUTE_FAILURES = frozenset((
    "watch_route_mismatch", "watch_video_id_ambiguous", "watch_video_id_mismatch",
    "embed_frame_mismatch", "embed_address_mismatch", "document_replaced",
))
PREFLIGHT_STATES = frozenset((
    "video_ready", "player_not_ready", "document_not_ready", "ad_active", "video_error",
    "player_video_id_mismatch",
))


def watch_matches(address, video_id):
    if len(address) > 8192 or re.search(r"[\x00-\x20\x7f\\]", address):
        return False
    try:
        route = urlsplit(address)
        return (
            route.scheme == "https" and route.hostname in WATCH_HOSTS
            and route.port in (None, 443) and route.username is None and route.password is None
            and route.path == "/watch"
            and parse_qs(route.query, keep_blank_values=True).get("v") == [video_id]
        )
    except ValueError:
        return False


def native_playback_restriction(address):
    if len(address) > 8192 or re.search(r"[\x00-\x20\x7f\\]", address):
        return None
    try:
        route = urlsplit(address)
        if (route.scheme != "https" or route.port not in (None, 443)
                or route.username is not None or route.password is not None):
            return None
    except ValueError:
        return None
    if route.hostname == "accounts.google.com":
        return "sign_in_required"
    if route.hostname in ("consent.youtube.com", "consent.google.com"):
        return "site_consent_required"
    return None


def observe_public_document(
    probe, report, video_id, url, generation=None, *, pause=False, inspect_replacement=False, resume_at=None,
):
    # Inspect a candidate replacement without directing any player action.
    args = json.dumps((video_id, url, None if inspect_replacement else generation,
                       pause and not inspect_replacement, None if inspect_replacement else resume_at))
    result = probe.evaluate(f"({PLAYER_PREFLIGHT})(...{args})")
    if isinstance(result, str):
        if result in BLOCKING_STATES:
            report["player_preflight"] = result
            raise SmokeFailure("The public player reported a playback restriction")
        if result in ROUTE_FAILURES:
            report["document_probe"] = result
            if generation is not None:
                raise SmokeFailure("The requested public document changed")
        return None
    if not isinstance(result, dict) or result.get("state") not in PREFLIGHT_STATES:
        report["document_probe"] = "diagnostic_context_unavailable"
        return None
    replacement = generation is not None and result["documentGeneration"] != generation
    report["document_probe"] = "replacement_candidate" if replacement else "matching_document"
    report["player_preflight"] = result["state"]
    report["public_document_complete"] = result["documentComplete"]
    if result["watchAddressVariant"]:
        report["observed_matching_watch_variant"] = True
    if result["state"] == "ad_active":
        report["observed_active_preroll"] = True
    return result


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
        self.deadline = time.monotonic() + RUN_TIMEOUT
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
        click_main_menu(self, frame)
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
        media_dialog = self.dialog("Media controls")
        results = self.control(media_dialog, PICKER_RESULTS)
        report["native_media_picker_rows"].append(self.scalar(results, LB_GETCOUNT))
        self.choose("Media controls", "Streaming tools…")
        report["consent_step"] = "select_sponsorblock"
        self.choose("Streaming tools", "SponsorBlock segments…")
        report["consent_step"] = "read_permission"

        def ready():
            prompt = self.task(PROMPT)
            if prompt:
                return prompt
            notice = self.task(TITLE)
            if notice and self.owner(notice, GW_OWNER) == frame:
                detail = self.edit_text(self.control(notice, 100))
                report["consent_notice"] = "page_changed" if detail == PAGE_CHANGED else "other_segments_notice"
                raise SmokeFailure("Astra showed a notice instead of the lookup prompt")

        prompt = self.wait(PROMPT, ready)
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

    def sponsor_row(self, panel, listing, count, current, *, isolated=False):
        sponsor_rows = []
        for index in range(count):
            buffer = ctypes.create_unicode_buffer(256)
            if self.send(listing, LB_GETTEXT, index, buffer) == ctypes.c_size_t(-1).value:
                raise SmokeFailure("A live segment row could not be read")
            match = SPONSOR_ROW.fullmatch(buffer.value)
            if not match:
                continue
            start, end = (seconds(value) for value in match.groups())
            sponsor_rows.append((index, start, end))
        for index, start, end in sponsor_rows:
            if isolated and any(
                index != other and lower <= end and start <= upper
                for other, lower, upper in sponsor_rows
            ):
                continue
            seekable = current["seekable"]
            if isolated:
                # Automatic skipping requires playback and its destination to
                # share a range. Leave time to observe the result before EOF.
                eligible = any(lower <= start < end <= upper for lower, upper in seekable)
                headroom = AUTO_TOLERANCE
            else:
                eligible = all(any(lower <= point <= upper for lower, upper in seekable)
                               for point in (start, end))
                headroom = TOLERANCE
            if end - start < MINIMUM_SPAN or end >= current["duration"] - headroom or not eligible:
                continue
            if self.scalar(listing, LB_SETCURSEL, index) != index:
                raise SmokeFailure("The native segment row could not be selected")
            self.post(panel, WM_COMMAND, (LBN_SELCHANGE << 16) | SEGMENTS, listing)
            return start, end
        raise SmokeFailure("No matching Sponsor row leaves enough room to observe the skip")

    def jump(self, panel, report, button_id, label, *expected):
        button = self.control(panel, button_id)
        self.wait(f"{label} to be enabled", lambda: self.is_enabled(button))
        if self.edit_text(button).replace("&", "") != label:
            raise SmokeFailure("The native SponsorBlock action had an unexpected label")
        self.post(panel, WM_COMMAND, button_id, button)
        status = self.control(panel, STATUS)

        def completed():
            text = self.edit_text(status)
            if text in SEEK_FAILURES:
                report["native_seek_status"] = SEEK_FAILURES[text]
                raise SmokeFailure("The native seek reported a playback or document mismatch")
            return text in expected

        self.wait(f"the panel to report the {label} outcome", completed)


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


def click_public_play(probe, point):
    if isinstance(probe, EmbedProbe):
        # CDP mouse coordinates are relative to the top-level viewport.
        args = json.dumps((probe.shell_url, probe.embed_url, point))
        point = probe.probe.evaluate(f"""((shell, embed, point) => {{
            const frame = document.querySelector('iframe[name=astra-player]');
            if (location.href !== shell || frame?.src !== embed) return null;
            const bounds = frame.getBoundingClientRect();
            const x = bounds.x + frame.clientLeft + point.x;
            const y = bounds.y + frame.clientTop + point.y;
            return document.elementFromPoint(x, y) === frame ? {{x, y}} : null;
        }})(...{args})""")
        probe = probe.probe
    if not point:
        raise SmokeFailure("The public Play control was not visible in the owned window")
    for event in ("mousePressed", "mouseReleased"):
        probe.rpc("Input.dispatchMouseEvent", {
            "type": event, "button": "left", "clickCount": 1, **point,
        })


def exercise(browser, fixture, url, video_id, probe, attach, report, lookup_on_commit, verify_auto):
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

    def native_public_address():
        address = (browser.state(frame) or ("", ""))[1]
        restriction = native_playback_restriction(address)
        if restriction:
            # A top-level redirect can replace the CDP context before its
            # preflight script is able to report the restriction.
            report["player_preflight"] = restriction
            report["blocking_state_source"] = "native_address"
            raise SmokeFailure("The public player reported a playback restriction")
        return address

    report["stage"] = "public_navigation"
    watch_url = WATCH_ROOT + video_id
    direct = report["route"] == "direct_lightweight"
    browser.navigate(frame, url if direct else watch_url)
    report["webview2_version"] = runtime_version(browser.job)
    if direct:
        report["stage"] = "open_lightweight"
        browser.wait("Astra’s own player address", lambda: native_public_address() == url)
        probe = EmbedProbe(attach(url), url, video_id, report)
    elif url.startswith(ASTRA_PLAYER_ROOT):
        report["stage"] = "switch_to_lightweight"
        report["lightweight_switch_step"] = "watch_document"
        def watch_complete():
            native_public_address()
            current = observe_public_document(probe, report, video_id, watch_url)
            address = native_public_address()
            return current and current["documentComplete"] and watch_matches(address, video_id)

        browser.wait("the public watch document to load", watch_complete, seconds=25)
        report["lightweight_switch_step"] = "native_confirmation"

        def switch_reply():
            return browser.task("Lightweight player") or browser.task("Astra")

        for attempt in range(2):
            browser.key(frame, ord("K"), VK_CONTROL, VK_SHIFT)
            prompt = browser.wait("the lightweight switch response", switch_reply, seconds=6)
            if browser.caption(prompt) == "Lightweight player":
                break
            notice = browser.edit_text(browser.control(prompt, 100))
            if notice != "Wait for navigation to finish before switching players.":
                report["lightweight_switch_notice"] = "unexpected_astra_notice"
                raise SmokeFailure("Astra showed a notice instead of the lightweight switch")
            report["lightweight_switch_notice"] = "navigation_pending"
            if attempt:
                raise SmokeFailure("Astra still reports a pending public navigation")
            browser.post(prompt, WM_COMMAND, IDOK)
            browser.wait("the navigation notice to close", lambda: not browser.owns(prompt))
            # Let WebView2 deliver queued document events before the sole retry.
            ready_at = time.monotonic() + 1.0
            browser.wait("the watch document to settle",
                         lambda: time.monotonic() >= ready_at and watch_complete(), seconds=4)

        detail = browser.edit_text(browser.control(prompt, 100))
        if (browser.owner(prompt, GW_OWNER) != frame
                or not detail.startswith("Close the full page and play this video in the provider’s embedded player?")):
            raise SmokeFailure("Astra did not offer the official lightweight player")
        browser.give_consent(prompt, True)
        report["lightweight_switch_step"] = "official_address"
        browser.wait("Astra’s official lightweight address", lambda: native_public_address() == url)
        probe = EmbedProbe(attach(url), url, video_id, report)

    lightweight = isinstance(probe, EmbedProbe)
    document_url = probe.embed_url if lightweight else watch_url
    generation = None

    def native_document_matches():
        address = native_public_address()
        matches = address == url if lightweight else watch_matches(address, video_id)
        report["native_public_route"] = "matching_video" if matches else "route_mismatch"
        if matches and not lightweight and address != watch_url:
            report["observed_matching_native_watch_variant"] = True
        return matches

    def current_document(*, pause=False, inspect_replacement=False, resume_at=None):
        matches = native_document_matches()
        current = observe_public_document(
            probe, report, video_id, document_url, generation, pause=pause and matches,
            inspect_replacement=inspect_replacement, resume_at=resume_at if matches else None,
        )
        if not matches and generation is not None:
            raise SmokeFailure("The native address changed during the public check")
        return current if matches else None

    def sample(*, pause=False):
        current = current_document(pause=pause)
        return current["playback"] if current else None

    def public_document_loaded():
        current = current_document()
        if (current and current["documentCommitted"]
                and current["state"] != "player_video_id_mismatch"):
            return current

    report["stage"] = "public_document_committed"
    committed = browser.wait(
        "the native address and committed public document", public_document_loaded, seconds=25,
    )
    generation = committed["documentGeneration"]
    report["exact_public_document"] = True

    def wait_for_playback(*, allow_rebind=False):
        report["stage"] = "public_video_playback"
        seen_generations = {generation}
        stable = None
        play_requested = False
        if allow_rebind:
            report["preconsent_document_rebinds"] = 0

        def complete():
            nonlocal generation, stable, play_requested
            document = current_document(inspect_replacement=allow_rebind)
            if not document:
                stable = None
                return None
            current = document["playback"]
            candidate = document["documentGeneration"]
            if candidate != generation:
                if not allow_rebind:
                    raise SmokeFailure("The public document changed before playback")
                stable = None
                if candidate in seen_generations:
                    report["preconsent_rebind_state"] = "previous_document"
                    raise SmokeFailure("The public watch route returned to an earlier document")
                if len(seen_generations) > MAX_PRECONSENT_REBINDS:
                    report["preconsent_rebind_state"] = "limit_reached"
                    raise SmokeFailure("The public watch route exceeded the document rebind limit")
                if not current or not document["documentComplete"]:
                    report["preconsent_rebind_state"] = "waiting_for_verified_recording"
                    return None
                # The candidate has the original route and actual player video ID.
                # Confirm Astra's native address independently before binding it.
                if not native_document_matches():
                    report["preconsent_rebind_state"] = "native_route_mismatch"
                    raise SmokeFailure("The native address changed while rechecking the recording")
                generation = candidate
                seen_generations.add(generation)
                report["preconsent_document_rebinds"] = len(seen_generations) - 1
                report["preconsent_rebind_state"] = "verified_recording"
                play_requested = False
                return None
            if not current:
                stable = None
                return None
            report["last_recording_state"] = {
                "paused": current["paused"], "seeking": current["seeking"],
                "position_seconds": round(current["position"], 3),
                "play_control": current["control"], "player_center": current["center"],
                "play_controls_found": current["controls"], "layout": current["layout"],
                "visible": current["visible"], "dialog": current["dialog"],
                "duration_seconds": round(current["duration"], 3),
            }
            if current["paused"] and not current["dialog"] and not play_requested and current.get("point"):
                click_public_play(probe, current["point"])
                play_requested = True
                report["requested_play_through"] = current["control"]
            if not current["documentComplete"] or current["paused"] or current["seeking"]:
                stable = None
                return None
            if (not stable or stable["duration"] != current["duration"]
                    or current["position"] < stable["position"]):
                stable = current
                return None
            elapsed = current["position"] - stable["position"]
            if elapsed >= 1:
                report["video_advanced_seconds"] = round(elapsed, 3)
                return current

        # Active ads are observation-only. Continue polling for the same
        # recording to become seekable and play in the completed document.
        return browser.wait("the loaded public recording to play after any ads", complete,
                            seconds=PLAYBACK_TIMEOUT)

    playing = None if lookup_on_commit else wait_for_playback(allow_rebind=not lightweight)
    lookup_document = public_document_loaded()
    if not lookup_document or lookup_document["documentGeneration"] != generation:
        raise SmokeFailure("The public document changed before consent")
    report["document_complete_at_lookup"] = lookup_document["documentComplete"]
    report["player_preflight_at_lookup"] = report.get("player_preflight")
    report["stage"] = "consent"
    report["native_media_picker_rows"] = []
    for allow in (False, True):
        prompt = browser.lookup_prompt(frame, report)
        consent_document = public_document_loaded()
        if not consent_document or consent_document["documentGeneration"] != generation:
            raise SmokeFailure("The public document changed while the consent prompt was open")
        browser.give_consent(prompt, allow)
        if not allow:
            if browser.task(TITLE):
                raise SmokeFailure("Declining lookup unexpectedly opened the segment panel")
            report["declined_first_prompt"] = True
        else:
            report["document_complete_at_approval"] = consent_document["documentComplete"]
            report["accepted_second_prompt"] = True

    report["stage"] = "live_lookup"
    panel = browser.dialog(TITLE)
    if browser.owner(panel, GW_OWNER) != frame:
        raise SmokeFailure("The native segment panel was owned by an unexpected window")
    status_field = browser.control(panel, STATUS)
    browser.wait("the lookup to complete", lambda: browser.edit_text(status_field)
                 != "Looking up SponsorBlock segments…")
    status = browser.edit_text(status_field)
    if status in (*LOOKUP_FAILURES, PAGE_CHANGED):
        raise SmokeFailure(status)
    listing = browser.control(panel, SEGMENTS)
    rows = browser.scalar(listing, LB_GETCOUNT)
    if status != LOOKUP_READY or not 1 <= rows <= 128:
        raise SmokeFailure("The approved lookup did not return segment rows")
    report["rows"] = rows
    if browser.scalar(browser.control(panel, AUTO_SKIP), BM_GETCHECK) != 0:
        raise SmokeFailure("The fresh panel enabled automatic skipping without consent")

    if playing is None:
        playing = wait_for_playback()

    report["stage"] = "pause_for_skip"

    def paused(*, request=False):
        current = sample(pause=request)
        if not current:
            return None
        if (current["documentGeneration"] != generation
                or current["duration"] != playing["duration"]):
            raise SmokeFailure("The requested recording changed during the seek check")
        if current["paused"] and not current["seeking"] and 0 <= current["position"] < current["duration"]:
            return current

    initial = browser.wait("the exact recording to pause", lambda: paused(request=True))
    report["duration_seconds"] = initial["duration"]
    start, end = browser.sponsor_row(panel, listing, rows, initial, isolated=verify_auto)
    report.update(sponsor_segment_seconds=[start, end], initial_position_seconds=initial["position"])

    def position(name, target, tolerance=TOLERANCE):
        def reached():
            current = paused()
            if current and abs(current["position"] - target) <= tolerance:
                return current

        current = browser.wait("the native action's final playback position", reached)
        if not native_document_matches():
            raise SmokeFailure("The native address changed during the seek")
        report[name] = round(current["position"], 3)

    report["stage"] = "jump_start"
    browser.jump(panel, report, JUMP_START, "Jump to segment start",
                 "Jumped to the segment start.", "Playback is already at the segment start.")
    position("start_position_seconds", start)

    report["stage"] = "skip_to_end"
    browser.jump(panel, report, IDOK, "Jump to end", "Jumped to the segment end.")
    position("end_position_seconds", end)
    if report["end_position_seconds"] - report["start_position_seconds"] < MINIMUM_SPAN - 2 * TOLERANCE:
        raise SmokeFailure("The paused recording did not make a measurable forward jump")

    report["stage"] = "undo"
    browser.jump(panel, report, UNDO, "Undo last jump", "Returned to the position before the last jump.")
    position("restored_position_seconds", report["start_position_seconds"])
    if verify_auto:
        report["stage"] = "automatic_skip"
        automatic = browser.control(panel, AUTO_SKIP)
        browser.wait("automatic skipping to be available", lambda: browser.is_enabled(automatic))
        browser.post(automatic, BM_CLICK)
        browser.wait("native automatic skipping to be enabled", lambda: (
            browser.scalar(automatic, BM_GETCHECK) == 1 and
            browser.edit_text(status_field) ==
            "Automatically skipping the checked categories while this panel is open."
        ))
        report["stage"] = "resume_for_automatic_skip"
        # The public recording was started through the real Play control and
        # paused by the fixture. Pair pause() with play() in the same document.
        resumed = current_document(resume_at=report["restored_position_seconds"])
        if not resumed or not (resumed.get("playback") or {}).get("resumed"):
            raise SmokeFailure("The same paused recording could not resume")
        report["stage"] = "automatic_result"
        browser.wait("the native automatic skip result", lambda: (
            browser.edit_text(status_field) ==
            "Automatically skipped to the end of the highlighted segment."
        ))
        browser.wait("the recording to pause after automatic skipping", lambda: paused(request=True))
        position("automatic_end_position_seconds", end, AUTO_TOLERANCE)
        if report["automatic_end_position_seconds"] - report["start_position_seconds"] < (
            MINIMUM_SPAN - AUTO_TOLERANCE
        ):
            raise SmokeFailure("The recording did not make a measurable automatic jump")

        report["stage"] = "automatic_undo"
        browser.jump(panel, report, UNDO, "Undo last jump",
                     "Returned to the position before the last jump.")
        position("automatic_restored_position_seconds", start, AUTO_TOLERANCE)
        if browser.scalar(automatic, BM_GETCHECK) != 0:
            raise SmokeFailure("Undo left native automatic skipping enabled")

    browser.post(panel, WM_CLOSE)
    browser.wait("the native panel to close", lambda: not browser.owns(panel))


def run(desktop, executable, url, video_id, report, lookup_on_commit, verify_auto):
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

                        exercise(browser, fixture, url, video_id, attach(fixture_url), attach,
                                 report, lookup_on_commit, verify_auto)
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
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--lightweight", action="store_true",
                      help="switch from a watch page to Astra’s official lightweight YouTube embed")
    mode.add_argument("--direct-lightweight", action="store_true",
                      help="open the official lightweight page directly in a muted tab")
    parser.add_argument("--lookup-on-commit", action="store_true",
                        help="open the panel before waiting for the requested recording to play")
    parser.add_argument("--verify-auto", action="store_true",
                        help="also check the native auto-skip and Undo on an isolated Sponsor segment")
    parser.add_argument("--allow-public-lookup", action="store_true", required=True,
                        help="allow YouTube playback and SponsorBlock's prefix request")
    args = parser.parse_args()
    if args.lookup_on_commit and (args.lightweight or args.direct_lightweight):
        parser.error("--lookup-on-commit exercises the early lookup on a public watch route")
    executable = args.exe.resolve()
    if (sys.platform != "win32" or executable.name.lower() != "astra.exe"
            or not executable.is_file() or not VIDEO_ID.fullmatch(args.video_id)):
        parser.error("Use Windows, an Astra executable and an 11-character public video ID")
    args.out.mkdir(parents=True, exist_ok=False)
    with executable.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    url = (ASTRA_PLAYER_ROOT if args.lightweight or args.direct_lightweight else WATCH_ROOT) + args.video_id
    report = {
        "sha256": digest, "started_utc": runner.timestamp(),
        "public_video_id": args.video_id, "stage": "isolation", "status": "inconclusive",
        "route": "direct_lightweight" if args.direct_lightweight else "lightweight" if args.lightweight else "watch",
        "lookup_timing": "on_commit" if args.lookup_on_commit else "during_playback",
        "automatic_check_requested": args.verify_auto,
    }
    try:
        run_on_desktop(lambda desktop: run(desktop, executable, url, args.video_id,
                                           report, args.lookup_on_commit, args.verify_auto))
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
        if str(error) in (*LOOKUP_FAILURES, PAGE_CHANGED):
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
