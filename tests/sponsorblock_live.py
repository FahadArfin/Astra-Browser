"""Exercise the native SponsorBlock panel against a public YouTube recording.

Use a video you have confirmed is public and has a sponsor segment at least
10 seconds long. The command needs explicit permission to contact YouTube and
to send the video ID's four-character hash prefix to SponsorBlock. The consent
dialog is exercised in a disposable, signed-out profile on an isolated desktop.
"""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import re
import sys
import time

from isolated_desktop import run_on_desktop
from media_controls import LB_GETCOUNT, LB_GETTEXT, LB_SETCURSEL, MediaBrowser
from migrate_live import MigrationBrowser
from performance_settings import WM_COMMAND
from site_efficiency import runner
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, WM_CLOSE, bind
from wizard import IDOK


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
CLOCK = r"(?:\d+:)?\d+:[0-5]\d"
TIMELINE = re.compile(rf"({CLOCK}) / ({CLOCK})")
LOOKUP_READY = "Choose a segment to jump to its start or end, or skip the current segment."
LOOKUP_FAILURES = (
    "SponsorBlock has no matching segments for this video.",
    "Could not complete the secure connection to SponsorBlock.",
    "The SponsorBlock lookup timed out.",
    "SponsorBlock is rate limiting requests. Try again later.",
    "SponsorBlock returned an invalid or oversized response.",
    "SponsorBlock could not complete the lookup. Try again later.",
)


def seconds(clock):
    total = 0
    for part in clock.split(":"):
        total = total * 60 + float(part)
    return total


class SponsorBrowser(MediaBrowser, MigrationBrowser):
    """Use the existing native media controls and Job-owned window adapter."""

    def __init__(self, job):
        super().__init__(job)
        self.timeout = 12
        self.deadline = time.monotonic() + 52
        self.owner = bind(ctypes.WinDLL("user32", use_last_error=True),
                          "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)

    def wait(self, description, find):
        timeout = self.timeout
        self.timeout = min(timeout, self.deadline - time.monotonic())
        try:
            return super().wait(description, find)
        finally:
            self.timeout = timeout

    def lookup_prompt(self, frame):
        self.open_media_controls(frame)
        self.choose("Control media on a tab", "", single=True)
        self.choose("Media controls", "Streaming tools…")
        self.choose("Streaming tools", "SponsorBlock segments…")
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

    def paused_position(self, frame, *, wait_for_playback=False):
        def sample():
            line = self.shortcut_statistics(frame).partition("\n")[0].strip()
            parts = line.split(" · ")
            timing = next((match for part in parts if (match := TIMELINE.fullmatch(part))), None)
            if not timing or not any(re.fullmatch(r"[1-9]\d*×[1-9]\d*", part) for part in parts):
                return None
            position, duration = (seconds(value) for value in timing.groups())
            if not 0 <= position < duration:
                return None
            return parts[0], position, duration

        if wait_for_playback:
            def playing():
                result = sample()
                return result if result and result[0] == "Playing" else None

            self.wait("a playing recording with rendered video dimensions", playing)
            self.key(frame, 0x20, VK_CONTROL, VK_SHIFT)

        def paused():
            result = sample()
            return result[1:] if result and result[0] == "Paused or ended" else None

        return self.wait("a paused recording at a readable position", paused)

    def sponsor_row(self, panel, duration, before):
        status = self.control(panel, STATUS)

        def loaded():
            value = self.edit_text(status)
            if value in LOOKUP_FAILURES:
                raise SmokeFailure(value)
            return value == LOOKUP_READY

        self.wait("SponsorBlock to return live segment rows", loaded)
        listing = self.control(panel, SEGMENTS)
        count = self.scalar(listing, LB_GETCOUNT)
        if not 1 <= count <= 128:
            raise SmokeFailure("The live lookup returned an unexpected number of rows")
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
            return count, start, end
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


def exercise(browser, url, report):
    report["stage"] = "public_video_playback"
    frame = browser.wait("the owned Astra frame", lambda: next(iter(browser.frames()), None))
    browser.wait("the exact public watch route", lambda: (browser.state(frame) or ("", ""))[1] == url)
    before, duration = browser.paused_position(frame, wait_for_playback=True)
    report["webview2_version"] = runtime_version(browser.job)
    report["duration_seconds"] = duration

    report["stage"] = "consent"
    browser.give_consent(browser.lookup_prompt(frame), False)
    if next(browser.tasks(TITLE), None):
        raise SmokeFailure("Declining lookup unexpectedly opened the segment panel")
    report["declined_first_prompt"] = True
    browser.give_consent(browser.lookup_prompt(frame), True)
    report["accepted_second_prompt"] = True

    report["stage"] = "live_lookup"
    panel = browser.dialog(TITLE)
    if browser.owner(panel, GW_OWNER) != frame:
        raise SmokeFailure("The native segment panel was owned by an unexpected window")
    count, start, end = browser.sponsor_row(panel, duration, before)
    report.update(rows=count, sponsor_segment_seconds=[start, end], initial_position_seconds=before)
    if browser.scalar(browser.control(panel, AUTO_SKIP), BM_GETCHECK) != 0:
        raise SmokeFailure("The fresh panel enabled automatic skipping without consent")

    def position(name, target):
        value, observed_duration = browser.paused_position(frame)
        if (observed_duration != duration or abs(value - target) > TOLERANCE
                or browser.state(frame)[1] != url):
            raise SmokeFailure("Native playback statistics did not confirm the expected position")
        report[name] = value

    report["stage"] = "jump_start"
    # Playback statistics are whole seconds. The native script can therefore
    # still need a seek when the two reported positions appear identical.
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


def run(desktop, executable, url, report):
    candidate = runner.Browser("Astra", executable, runner.browser_version(executable))
    report["astra_version"] = candidate.version
    runner.verify_profile_policy(candidate)
    profile = runner.disposable_profile()
    try:
        argv, env = runner.browser_command(candidate, profile, [url], "fresh")
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking --mute-audio --autoplay-policy=no-user-gesture-required"
        )
        with runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
            browser = SponsorBrowser(job)
            try:
                exercise(browser, url, report)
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
    url = f"https://www.youtube.com/watch?v={args.video_id}"
    report = {
        "sha256": digest, "started_utc": runner.timestamp(),
        "public_video_id": args.video_id, "stage": "isolation", "status": "inconclusive",
    }
    try:
        run_on_desktop(lambda desktop: run(desktop, executable, url, report))
    except (OSError, RuntimeError) as error:
        # Native waits can include window titles. Keep only fixed diagnostic fields.
        report["error_type"] = type(error).__name__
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
