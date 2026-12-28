"""Check media controls and renderer playback reporting on a local AV1 clip."""

import argparse
import os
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
from urllib.parse import urlsplit

import codec_comparison
import playback
from gpu_memory import gpu_process_memory
from performance_settings import START_FRESH, WM_COMMAND, SettingsBrowser
from quick_sleep import TaskRows
from smoke import PW_RENDERFULLCONTENT, SmokeFailure, VK_CONTROL, VK_SHIFT, WM_CLOSE, WM_SETTEXT
from tab_memory import cells
from msaa_live import click_main_menu
from wizard import BM_CLICK, IDOK, WM_CHAR, disposable_workspace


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
MEDIA_CONTROLS_PAGE = playback.PAGE + b"""<script>
// Keep the player running through the native Task Manager refreshes.
v.loop = true;
let lastVolume = v.volume;
v.addEventListener("volumechange", () => {
    if (v.volume === lastVolume) return;
    lastVolume = v.volume;
    report("volume", {volume: lastVolume});
});
</script>"""
DECODER = re.compile(r"\bD3D11(?:VideoDecoder)?\b", re.IGNORECASE)
VIDEO_SIZE = re.compile(r"\b1920\s*[×x]\s*1080\b", re.IGNORECASE)
INSPECT_PROCESS = 101
FIND_RENDERER = 111


class MediaBrowser(SettingsBrowser):
    def menus(self):
        return [
            window
            for window in self.owned_windows()
            if self.class_of(window) == "#32768"
        ]

    def open_media_controls(self, frame):
        click_main_menu(self, frame)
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
    isolated = bool(os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP"))
    if isolated:
        from isolated_checks import check_desktop
        check_desktop()
        # The OS transport handler accepts input only on the foreground
        # frame. Exercise the same seek actions through the owned picker.
        evidence["transport"] = "Astra media controls"
        browser.post(frame, WM_APPCOMMAND, frame, 49 << 16)
        if position("background_seek_guard") != start:
            raise SmokeFailure("A background window accepted the global media command")
    else:
        evidence["transport"] = "Windows media keys"

    def seek(direction, code):
        if isolated:
            browser.open_media_controls(frame)
            browser.choose("Control media on a tab", PLAYBACK_TITLE, single=True)
            browser.choose("Media controls", direction + " 10 seconds")
        else:
            browser.post(frame, WM_APPCOMMAND, frame, code << 16)

    seek("Forward", 49)
    forward = position("after_forward")
    seek("Back", 50)
    back = position("after_back")
    if forward != start + 10 or abs(back - start) > 1:
        raise SmokeFailure(f"Unexpected seek positions {start}, {forward}, {back}")
    print(f"PASS  {evidence['transport']} moved the paused video by ten seconds", flush=True)
    if isolated:
        browser.key(frame, VK_SPACE, VK_CONTROL, VK_SHIFT)
    else:
        browser.post(frame, WM_APPCOMMAND, frame, APPCOMMAND_MEDIA_PLAY_PAUSE << 16)
    evidence["resumed_statistics"] = browser.shortcut_statistics(frame)
    verify_playback_state(evidence["resumed_statistics"], "Playing")
    print("PASS  The play/pause command resumed playback", flush=True)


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


def wait_task_playback_row(browser, reader, manager, url, expected, evidence):
    def observe():
        rows = reader.read(manager, browser.process.pid)
        evidence["rows"] = rows
        if len(rows) != 1 or rows[0]["name"] != PLAYBACK_TITLE:
            return None
        row = cells(rows[0])
        if (
            row.get("Address") == url
            and row.get("Playback") == expected
            and re.fullmatch(r"[1-9]\d*", row.get("Renderer PID(s)", ""))
        ):
            return row

    return browser.wait(f"the mapped fixture tab to show {expected!r}", observe)


def verify_renderer_playback(browser, manager, row, evidence):
    find_renderer = browser.control(manager, FIND_RENDERER)
    browser.wait("Find renderer to be enabled", lambda: browser.is_enabled(find_renderer))
    browser.post(find_renderer, BM_CLICK)
    inspect = browser.control(manager, INSPECT_PROCESS)
    browser.wait("Inspect process to be enabled", lambda: browser.is_enabled(inspect))
    browser.post(inspect, BM_CLICK)
    dialog = browser.dialog("Process details")
    try:
        pid = int(row["Renderer PID(s)"])
        heading = f"Renderer · PID {pid}"
        report = browser.control(dialog, DIALOG_TEXT)
        if browser.class_of(report).lower() != "edit":
            raise SmokeFailure("Process details did not expose its report text")
        details = browser.edit_text(report)
        evidence["renderer_details"] = details
        if not details.startswith(heading + "\r\n"):
            raise SmokeFailure(f"Expected process heading {heading!r}. Read {details!r}")
        expected = f"  {PLAYBACK_TITLE} (window {row['Window']}) · {row['Playback']}"
        if expected not in details.splitlines():
            raise SmokeFailure(f"Renderer {pid} did not report {expected!r}. Read {details!r}")
        working_set = re.search(r"\bWorking set \(MiB\): (\d+(?:\.\d+)?)", details)
        if not working_set or float(working_set[1]) <= 0:
            raise SmokeFailure(f"Renderer {pid} did not report a positive working set")
        if "RAM measurements cover the whole renderer" not in details:
            raise SmokeFailure("Renderer details did not identify the scope of the RAM sample")
        evidence.update(renderer_pid=pid, working_set_mib=float(working_set[1]))
    finally:
        close = browser.control(dialog, IDOK)
        if browser.class_of(close).lower() != "button" or browser.edit_text(close) != "Close":
            raise SmokeFailure("Process details did not expose its Close button")
        browser.post(close, BM_CLICK)
        browser.wait("Process details to close", lambda: dialog not in browser.owned_windows())


def run(exe, out, timeout, ffmpeg, ffprobe, report):
    with disposable_workspace() as workspace:
        clip, report["fixture"] = codec_comparison.make(
            ffmpeg, ffprobe, workspace, "av1", 1080, duration=CLIP_SECONDS
        )
        with (
            playback.fixture(clip, "autoplay", document=MEDIA_CONTROLS_PAGE) as (url, events),
            TaskRows() as reader,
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
                active = report["task_renderer_playing"] = {}
                row = wait_task_playback_row(
                    browser, reader, manager, url, "Playing · quiet", active
                )
                verify_renderer_playback(browser, manager, row, active)
                print("PASS  Task Manager paired quiet playback with its renderer's RAM", flush=True)
                playback_button = browser.control(manager, 109)
                browser.capture(manager, PW_RENDERFULLCONTENT).save(
                    out / "task-playback.png"
                )
                browser.post(playback_button, BM_CLICK)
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
                gpu_processes = gpu_process_memory(report["gpu_report"])
                gpu = next((row for row in gpu_processes if row["role"] == "WebView2 GPU"), None)
                if gpu is None:
                    raise SmokeFailure("WebView2 GPU process counters unavailable on this machine")
                report["gpu_process"] = gpu
                if max(gpu["dedicated_mib"] or 0.0, gpu["dedicated_lower_bound_mib"] or 0.0) <= 0:
                    raise SmokeFailure("Expected a positive dedicated GPU reading during Radeon playback")
                browser.capture(dialog, PW_RENDERFULLCONTENT).save(out / "av1-gpu.png")
                browser.close_statistics(dialog)
                print("PASS  Read WebView2 GPU process counters during playback", flush=True)

                browser.key(frame, VK_SPACE, VK_CONTROL, VK_SHIFT)
                paused = report["task_renderer_paused"] = {}
                paused["statistics"] = browser.shortcut_statistics(frame)
                verify_playback_state(paused["statistics"], "Paused or ended")
                browser.key(frame, 0x1B, VK_SHIFT)
                manager = browser.dialog("Browser Task Manager")
                row = wait_task_playback_row(
                    browser, reader, manager, url, "No active playback", paused
                )
                verify_renderer_playback(browser, manager, row, paused)
                browser.post(manager, WM_CLOSE)
                print("PASS  Task Manager and renderer details reported the paused player", flush=True)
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
