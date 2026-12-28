"""Check media controls on a synthetic 1080p AV1 clip in an isolated Astra profile."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
from queue import Empty
import re
import shutil
import subprocess
import sys
import time
from unittest.mock import patch
from urllib.parse import urlsplit

import codec_comparison
import playback
from performance_settings import START_FRESH, WM_COMMAND, SettingsBrowser
from smoke import PW_RENDERFULLCONTENT, SmokeFailure, VK_CONTROL, VK_SHIFT, WM_CLOSE, WM_SETTEXT
from wizard import IDOK, WM_CHAR, WM_CONTEXTMENU, disposable_workspace


PICKER_RESULTS = 102
DIALOG_TEXT = 100
LB_GETCOUNT = 0x018B
LB_GETTEXT = 0x0189
LB_SETCURSEL = 0x0186
VK_SPACE = 0x20
WM_APPCOMMAND = 0x0319
APPCOMMAND_MEDIA_PLAY_PAUSE = 14
CLIP_SECONDS = 18
PLAYBACK_TITLE = "Astra playback check"
STATISTICS_TITLE = "Playback statistics"
VOLUME_TITLE = "Set volume"
VOLUME_PROBE = b"""<script>
let lastVolume = v.volume;
v.addEventListener("volumechange", () => {
    if (v.volume === lastVolume) return;
    lastVolume = v.volume;
    report("volume", {volume: lastVolume});
});
</script>"""
DECODER = re.compile(r"\bD3D11(?:VideoDecoder)?\b", re.IGNORECASE)
VIDEO_SIZE = re.compile(r"\b1920\s*[×x]\s*1080\b", re.IGNORECASE)


class MediaBrowser(SettingsBrowser):
    def menus(self):
        return [
            window
            for window in self.owned_windows()
            if self.class_of(window) == "#32768"
        ]

    def open_media_controls(self, frame):
        self.post(frame, WM_CONTEXTMENU, frame, -1)
        main = self.wait(
            "the owned browser menu", lambda: next(iter(self.menus()), None)
        )
        self.post(main, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait(
            "the owned Tools submenu",
            lambda: next((window for window in self.menus() if window != main), None),
        )
        self.post(tools, WM_CHAR, ord("m"), 1)  # &Media controls

    def choose(self, title, label, *, single=False):
        dialog = self.dialog(title)
        control = self.control(dialog, PICKER_RESULTS)
        count = self.scalar(control, LB_GETCOUNT)
        if not 1 <= count <= 32 or (single and count != 1):
            raise SmokeFailure(f"Unexpected row count in {title!r}: {count}")
        rows = []
        for index in range(count):
            value = ctypes.create_unicode_buffer(4096)
            if (
                self.send(control, LB_GETTEXT, index, value)
                == ctypes.c_size_t(-1).value
            ):
                raise SmokeFailure(f"Unable to read row {index} in {title!r}")
            rows.append(value.value)
        matches = [
            index
            for index, text in enumerate(rows)
            if text == label or (single and label in text)
        ]
        if len(matches) != 1:
            raise SmokeFailure(f"Expected {label!r} in {title!r}. Found {rows!r}")
        if self.scalar(control, LB_SETCURSEL, matches[0]) != matches[0]:
            raise SmokeFailure(f"Unable to select {label!r} in {title!r}")
        self.post(dialog, WM_COMMAND, IDOK)

    def statistics(self):
        dialog = self.dialog(STATISTICS_TITLE)
        return dialog, self.edit_text(self.control(dialog, DIALOG_TEXT))

    def close_statistics(self, dialog):
        self.post(dialog, WM_CLOSE)
        self.wait(
            "Playback statistics dialog to close",
            lambda: dialog not in self.owned_windows(),
        )

    def shortcut_statistics(self, frame):
        self.key(frame, ord("U"), VK_CONTROL, VK_SHIFT)
        dialog, text = self.statistics()
        self.close_statistics(dialog)
        return text


def playback_ready(browser, events):
    def observed():
        while True:
            try:
                event = events.get_nowait()
            except Empty:
                return None
            if event["event"] == "error":
                raise SmokeFailure(
                    f"WebView2 fixture reported playback error {event.get('code')!r}"
                )
            if event["event"] == "begin":
                evidence = {
                    key: event.get(key)
                    for key in ("width", "height", "position", "paused", "total")
                }
                if (evidence["width"], evidence["height"]) != (1920, 1080):
                    raise SmokeFailure(
                        f"The fixture video displayed at an unexpected size: {evidence!r}"
                    )
                if (
                    evidence["paused"] is not False
                    or not evidence["total"]
                    or not evidence["position"]
                ):
                    raise SmokeFailure(
                        f"The AV1 clip did not advance rendered frames: {evidence!r}"
                    )
                return evidence

    return browser.wait("1920×1080 AV1 playback with rendered frames", observed)


def verify_statistics(text):
    decoder = DECODER.search(text)
    if decoder is None:
        raise SmokeFailure(
            f"The native statistics dialog did not identify a D3D11 decoder. Read {text!r}"
        )
    if VIDEO_SIZE.search(text) is None:
        raise SmokeFailure(
            f"The native statistics dialog did not report 1920×1080. Read {text!r}"
        )
    return {"decoder": decoder.group(), "video_dimensions": [1920, 1080]}


def verify_playback_state(text, expected):
    state = text.partition(" · ")[0].partition("\n")[0].strip()
    if state != expected:
        raise SmokeFailure(
            f"Expected playback statistics state {expected!r}. Read {text!r}"
        )


def verify_media_shortcuts(browser, frame, report):
    evidence = report["media_shortcuts"] = {}
    natural_end = time.monotonic() + CLIP_SECONDS - report["playback"]["position"]
    browser.key(frame, VK_SPACE, VK_CONTROL, VK_SHIFT)
    evidence["paused_statistics"] = browser.shortcut_statistics(frame)
    if time.monotonic() >= natural_end:
        raise SmokeFailure(
            "Pause could not be distinguished from the fixture reaching its end"
        )
    verify_playback_state(evidence["paused_statistics"], "Paused or ended")
    print(
        "PASS  Ctrl+Shift+Space paused playback and Ctrl+Shift+U reported it",
        flush=True,
    )

    def position(label):
        text = browser.shortcut_statistics(frame)
        evidence[label] = text
        stamp = re.search(r"\b0:(\d\d) / 0:18\b", text)
        if not stamp:
            raise SmokeFailure(f"Missing AV1 playback position in {text!r}")
        return int(stamp.group(1))

    start = position("before_seek")
    browser.post(frame, WM_APPCOMMAND, frame, 49 << 16)
    forward = position("after_forward")
    browser.post(frame, WM_APPCOMMAND, frame, 50 << 16)
    back = position("after_back")
    if forward != start + 10 or abs(back - start) > 1:
        raise SmokeFailure(f"Unexpected seek positions {start}, {forward}, {back}")
    print("PASS  Windows ten-second seek commands moved the paused video", flush=True)
    browser.post(frame, WM_APPCOMMAND, frame, APPCOMMAND_MEDIA_PLAY_PAUSE << 16)
    evidence["resumed_statistics"] = browser.shortcut_statistics(frame)
    verify_playback_state(evidence["resumed_statistics"], "Playing")
    print("PASS  The window media play/pause command resumed playback", flush=True)


def verify_exact_volume(browser, frame, events):
    browser.open_media_controls(frame)
    browser.choose("Control media on a tab", PLAYBACK_TITLE, single=True)
    browser.choose("Media controls", f"{VOLUME_TITLE}…")
    dialog = browser.dialog(VOLUME_TITLE)
    edit = browser.control(dialog, DIALOG_TEXT)
    if not browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer("37")):
        raise SmokeFailure("The volume field rejected 37")
    browser.post(dialog, WM_COMMAND, IDOK)

    def observed():
        while True:
            try:
                event = events.get_nowait()
            except Empty:
                return None
            if event["event"] == "volume":
                volume = event.get("volume")
                if volume != 0.37:
                    raise SmokeFailure(f"Expected the video volume to be 0.37, read {volume!r}")
                return volume

    volume = browser.wait("the video to report a volume change to 37%", observed)
    print("PASS  Set volume changed the video volume to exactly 37%", flush=True)
    return volume


def run(exe, out, timeout, ffmpeg, ffprobe, report):
    with disposable_workspace() as workspace:
        clip, report["fixture"] = codec_comparison.make(
            ffmpeg, ffprobe, workspace, "av1", 1080, duration=CLIP_SECONDS
        )
        with (
            patch.object(playback, "PAGE", playback.PAGE + VOLUME_PROBE),
            playback.fixture(clip, "autoplay") as (url, events),
        ):
            browser = MediaBrowser(
                exe, workspace / "data", out, urlsplit(url).port, timeout
            )
            try:
                browser.click_task(browser.dialog("Astra setup"), START_FRESH)
                frame = browser.wait(
                    "the owned Astra frame with the native address edit",
                    lambda: next(
                        (
                            window
                            for window in browser.frames()
                            if browser.address(window)
                        ),
                        None,
                    ),
                )
                browser.navigate(frame, url)
                browser.wait(
                    "loopback playback page in the Astra frame",
                    lambda: browser.state(frame)
                    == (f"{PLAYBACK_TITLE} \u2014 Astra", url),
                )
                report["playback"] = playback_ready(browser, events)
                print("PASS  Synthetic 1080p AV1 rendered frames", flush=True)
                verify_media_shortcuts(browser, frame, report)

                browser.key(frame, 0x1B, VK_SHIFT)
                manager = browser.dialog("Browser Task Manager")
                playback_button = browser.control(manager, 109)
                browser.capture(manager, PW_RENDERFULLCONTENT).save(
                    out / "task-playback.png"
                )
                browser.post(playback_button, 0x00F5)  # BM_CLICK
                dialog, report["task_playback"] = browser.statistics()
                verify_statistics(report["task_playback"])
                browser.close_statistics(dialog)
                print(
                    "PASS  Task Manager opened decoder details for the active tab",
                    flush=True,
                )
                browser.open_media_controls(frame)
                browser.choose("Control media on a tab", PLAYBACK_TITLE, single=True)
                browser.choose("Media controls", STATISTICS_TITLE)
                dialog, report["dialog_text"] = browser.statistics()
                screenshot = browser.capture(dialog, PW_RENDERFULLCONTENT)
                if len(set(screenshot.samples())) < 4:
                    raise SmokeFailure(
                        "Playback statistics screenshot did not contain visible dialog content"
                    )
                filename = "media-playback-statistics.png"
                screenshot.save(out / filename)
                report["screenshot"] = filename
                report.update(verify_statistics(report["dialog_text"]))
                browser.close_statistics(dialog)
                report["exact_volume"] = verify_exact_volume(browser, frame, events)
                browser.key(frame, ord("G"), VK_CONTROL, VK_SHIFT)
                dialog = browser.dialog("GPU and memory")
                report["gpu_report"] = browser.edit_text(browser.control(dialog, DIALOG_TEXT))
                gpu = re.search(
                    r"WebView2 GPU \(PID (\d+)\) +([\d.]+) MiB dedicated · ([\d.]+) MiB shared",
                    report["gpu_report"],
                )
                if not gpu:
                    raise SmokeFailure("WebView2 GPU process counters unavailable on this machine")
                report["gpu_process"] = {
                    "pid": int(gpu[1]), "dedicated_mib": float(gpu[2]), "shared_mib": float(gpu[3]),
                }
                if report["gpu_process"]["dedicated_mib"] <= 0:
                    raise SmokeFailure("Expected a positive dedicated GPU reading during Radeon playback")
                browser.capture(dialog, PW_RENDERFULLCONTENT).save(out / "av1-gpu.png")
                browser.close_statistics(dialog)
                print("PASS  Read WebView2 GPU process counters during playback", flush=True)
            finally:
                browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if (
        sys.platform != "win32"
        or not exe.is_file()
        or not 0 < args.timeout < float("inf")
    ):
        parser.error("Provide a Windows Astra executable and a finite positive timeout")
    ffmpeg = playback.ffmpeg_path()
    if ffmpeg is None:
        parser.error("FFmpeg with the av1_amf encoder is required")
    ffprobe = Path(shutil.which("ffprobe") or ffmpeg.with_name("ffprobe.exe"))
    if not ffprobe.is_file():
        parser.error("ffprobe is required to verify the 1080p AV1 fixture")
    out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as binary:
        report = {
            "executable": str(exe),
            "sha256": hashlib.file_digest(binary, "sha256").hexdigest(),
        }
    try:
        run(exe, out, args.timeout, ffmpeg, ffprobe, report)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    else:
        report["status"] = "passed"
        print(
            f"PASS  Playback statistics reported {report['decoder']} at 1920×1080",
            flush=True,
        )
    (out / "media-controls-result.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
