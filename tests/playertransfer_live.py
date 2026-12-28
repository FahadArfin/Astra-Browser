"""One owned-window test of Astra's Move video to WebRust2 and unload tab action."""
import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
from types import SimpleNamespace

from webrust2_routes import runner, checked_host, file_hash, SERVO_TITLE
from sponsorblock_live import SponsorBrowser
from smoke import Native, bind, loopback_fixture
from msaa_live import client_for, require, ROLE_PAGE_TAB, STATE_SELECTED
from tabs_live import STATE_BUSY, description
from unload_live import BLANK
from wizard import disposable_workspace
from renderer_recovery import command_args


PROMPT = "Move video to WebRust2"
MENU_ITEM = "Move video to WebRust2 and &unload tab…"
WATCH = "https://www.youtube.com/watch?v="
WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_CHAR = 0x10, 0x111, 0x7B, 0x102
MN_GETHMENU, MF_BYPOSITION = 0x1E1, 0x400


def input_desktop():
    user = ctypes.WinDLL("user32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    thread_id = bind(kernel, "GetCurrentThreadId", w.DWORD)
    thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
    object_info = bind(user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
                       w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD))
    desktop = thread_desktop(thread_id())
    receives_input = w.BOOL()
    require(desktop and object_info(desktop, 6, ctypes.byref(receives_input),
                                    ctypes.sizeof(receives_input), None) and receives_input.value,
            "Run from the active input desktop. A Z-order check is not foreground evidence.")


def owned_browser(job):
    class Browser(SponsorBrowser):
        def require_owned(self, hwnd):
            super().require_owned(hwnd)
            require(self.job.process.pid in self.job.pids(), "Astra left the test job")

        def post(self, hwnd, message, value=0, extra=0):
            if message != WM_CLOSE:
                foreground = self.job.api.foreground()
                require(foreground and self.job.api.pid(foreground) == self.job.process.pid,
                        "Activate the disposable Astra window before interacting with it")
            super().post(hwnd, message, value, extra)

    return Browser(job, SimpleNamespace(native=Native))


def choose_move(browser, frame):
    browser.post(frame, WM_CONTEXTMENU, frame, -1)
    root = browser.wait("the owned Astra menu", lambda: next(iter(browser.menus()), None))
    browser.post(root, WM_CHAR, ord("o"), 1)  # T&ools
    submenu = browser.wait("the owned Tools submenu",
                           lambda: next((menu for menu in browser.menus() if menu != root), None))
    user = ctypes.WinDLL("user32", use_last_error=True)
    item_count = bind(user, "GetMenuItemCount", ctypes.c_int, w.HMENU)
    item_text = bind(user, "GetMenuStringW", ctypes.c_int, w.HMENU, w.UINT,
                     w.LPWSTR, ctypes.c_int, w.UINT)
    item_state = bind(user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)
    menu = browser.send(submenu, MN_GETHMENU, 0, ctypes.c_int())
    count = item_count(menu)
    require(0 < count <= 64, "Could not read the owned Tools submenu")
    matches = []
    for index in range(count):
        text = ctypes.create_unicode_buffer(256)
        if item_text(menu, index, text, len(text), MF_BYPOSITION):
            if text.value.partition("\t")[0] == MENU_ITEM:
                matches.append(index)
    require(len(matches) == 1, "The candidate does not expose exactly one transfer action")
    target = matches[0]
    require(item_state(menu, target, MF_BYPOSITION) & 0x03 == 0,
            "The move action is disabled for this source")
    browser.post(submenu, WM_CHAR, ord("u"), 1)


def saved_tabs(profile):
    path = profile / "profiles" / "Default" / "session.sqlite3"
    if not path.is_file():
        return []
    require(path.resolve(strict=True).is_relative_to(profile), "The test database escaped its profile")
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=0.1)) as db:
        return [json.loads(row[0]) for row in db.execute(
            "SELECT payload FROM session_rows WHERE kind = 4 AND owner = 0 ORDER BY position"
        )]


def native_tabs(browser, frame):
    with client_for(SimpleNamespace(browser=browser), frame) as client:
        return [
            (client.name(child), client.integer(14, "accState", child), description(client, child))
            for child in client.children() if client.integer(13, "accRole", child) == ROLE_PAGE_TAB
        ]


def foreground_servo(job, binary, url):
    api = job.api
    hwnd = api.foreground()
    if not hwnd or not api.visible(hwnd) or api.minimized(hwnd):
        return None
    pid = api.pid(hwnd)
    if pid == job.process.pid or pid not in job.pids() or api.title(hwnd) != SERVO_TITLE:
        return None
    process = api.open_process(0x00101000, False, pid)  # Query limited + synchronize
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        in_job = bind(kernel, "IsProcessInJob", w.BOOL, w.HANDLE, w.HANDLE, ctypes.POINTER(w.BOOL))
        get_pid = bind(kernel, "GetProcessId", w.DWORD, w.HANDLE)
        member = w.BOOL()
        image = ctypes.create_unicode_buffer(32768)
        length = w.DWORD(len(image))
        require(in_job(process, job.handle, ctypes.byref(member)) and member.value
                and get_pid(process) == pid,
                "The held player process was not a member of this job")
        require(api.process_image(process, 0, image, ctypes.byref(length))
                and Path(image.value).resolve(strict=True) == binary,
                "The foreground window does not belong to the pinned Servo host")
        require(api.foreground() == hwnd and api.pid(hwnd) == pid
                and api.wait_handle(process, 0) == 258,
                "The foreground player changed while verifying its identity")
        require(command_args(process)[1:] == ["--lightweight", "--muted", url],
                "The verified host did not receive the canonical link and muted launch switch")
    except BaseException:
        api.close(process)
        raise
    return hwnd, pid, process


def observe(options, exe, binary, profile, fixture, report):
    # Pass only ordinary Windows runtime directories and put local state inside
    # the test root. No WebView2 overrides, proxy options, or credential variables.
    keep = ("SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramData",
            "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS")
    env = {key: os.environ[key] for key in keep if key in os.environ}
    require("SystemRoot" in env, "Windows SystemRoot is missing")
    env["PATH"] = os.path.join(env["SystemRoot"], "System32") + ";" + env["SystemRoot"]
    for key in ("TEMP", "TMP", "LOCALAPPDATA", "APPDATA"):
        location = profile.parent / key
        location.mkdir()
        env[key] = str(location)
    local = fixture.url("one")
    url = WATCH + options.video_id
    argv = [str(exe), "--data-dir", str(profile), "--no-first-run", "--no-restore",
            "--size", "1000x760", local]
    with runner.Job(runner.Windows(), argv, env) as job:
        browser = owned_browser(job)
        api = job.api
        try:
            report["stage"] = "muted_source"
            frame = browser.wait("the disposable Astra frame", lambda: next(iter(browser.frames()), None))
            browser.wait("the silent local fixture", lambda: fixture.beacons("one"))
            print("Keep the disposable Astra window active until its Servo player opens.", flush=True)
            browser.wait("Astra to become foreground", lambda: api.foreground() == frame)
            browser.tab_muted(frame)
            fixture_title = browser.state(frame)[0]
            browser.navigate(frame, url)

            def ready():
                caption, address = browser.state(frame) or ("", "")
                if address != url or caption == fixture_title:
                    return None
                tabs = native_tabs(browser, frame)
                return next((name for name, state, _ in tabs
                             if state & STATE_SELECTED and not state & STATE_BUSY and name), None)

            browser.wait("the exact supported watch URL and native loaded-tab state", ready)
            original = browser.wait("the one saved muted source tab",
                                    lambda: saved_source(profile, url))
            before_pids = job.pids()
            before = api.image_names(before_pids)
            require("msedgewebview2.exe" in before, "The owned source had no observed WebView2 runtime")
            report.update(source_tab_id=original["id"], source_muted=True, before=before,
                          stage="move_confirmation")
            choose_move(browser, frame)
            prompt = browser.dialog(PROMPT)
            require(browser.owner(prompt, 4) == frame and api.foreground() == prompt,
                    "The confirmation is not the active dialog of the owned Astra frame")
            details = browser.edit_text(browser.control(prompt, 100))
            require(url in details.splitlines() and "unload this page" in details,
                    "The confirmation did not identify the public URL and unload action")
            yes = browser.control(prompt, 1)
            require(browser.class_of(yes) == "Button" and browser.edit_text(yes) == "Yes",
                    "The confirmation does not expose the expected Yes action")
            browser.post(prompt, WM_COMMAND, 1, yes)

            report["stage"] = "verified_foreground_player"
            browser.timeout = 20
            hwnd, pid, process = browser.wait("the verified Servo process in real Windows foreground",
                                               lambda: foreground_servo(job, binary, url))
            report.update(foreground_servo_pid=pid, servo_muted_argument=True)
            try:
                report["stage"] = "unloaded_source_and_renderer_exit"
                browser.timeout = 15

                def completed():
                    require(api.foreground() == hwnd and api.pid(hwnd) == pid
                            and api.wait_handle(process, 0) == 258,
                            "The verified Servo window lost foreground during the handoff")
                    if browser.state(frame) != BLANK:
                        return None
                    tabs = native_tabs(browser, frame)
                    if sum(status.startswith("Unloaded") for _, _, status in tabs) != 1:
                        return None
                    try:
                        stored = saved_tabs(profile)
                    except sqlite3.OperationalError:
                        return None
                    if len(stored) != 2 or {tab["url"] for tab in stored} != {"", url}:
                        return None
                    require(next(tab["id"] for tab in stored if tab["url"] == url) == original["id"],
                            "Astra replaced the saved link instead of retaining the source tab")
                    pids = job.pids()
                    images = api.image_names(pids)
                    if "msedgewebview2.exe" in images:
                        return None
                    if ({job.process.pid, pid} <= set(pids) and sum(images.values()) == len(pids)
                            and {"astra.exe", "webrust2-mse.exe"} <= images.keys()):
                        return images
                    return None

                report["after"] = browser.wait("the retained unloaded source and zero WebView2 processes",
                                               completed)
                report["unloaded_source_link"] = url
                require(api.pid(hwnd) == pid and pid in job.pids()
                        and api.wait_handle(process, 0) == 258 and job.post_owned(hwnd, WM_CLOSE),
                        "The verified player changed before graceful cleanup")
                require(api.wait_handle(process, 5000) == 0, "The owned Servo window did not close")
            finally:
                api.close(process)
            browser.post(frame, WM_CLOSE)
            require(browser.process.wait(timeout=5) == 0, "The owned Astra window did not exit cleanly")
            report["stage"] = "complete"
        finally:
            browser.process.close(browser.process.handle)


def saved_source(profile, url):
    try:
        tabs = saved_tabs(profile)
    except sqlite3.OperationalError:
        return None
    return tabs[0] if len(tabs) == 1 and tabs[0]["url"] == url and tabs[0]["muted"] else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True, help="candidate with source mute propagation")
    parser.add_argument("--out", type=Path, required=True, help="new directory for result JSON")
    parser.add_argument("--video-id", default="8aGhZQkoFbQ")
    parser.add_argument("--active-desktop", required=True, action="store_true",
                        help="allow a real foreground test on the current Windows input desktop")
    options = parser.parse_args()
    if sys.platform != "win32" or not re.fullmatch(r"[A-Za-z0-9_-]{11}", options.video_id):
        parser.error("Use Windows and an ordinary 11-character public YouTube video ID")
    exe = options.exe.resolve(strict=True)
    if exe.name.lower() != "astra.exe" or not exe.is_file():
        parser.error("Use the reviewed candidate astra.exe")
    options.out.mkdir(parents=True, exist_ok=False)
    report = {"status": "failed", "stage": "preflight", "astra_sha256": file_hash(exe)}
    try:
        input_desktop()
        binary = checked_host(exe, "mse", report)
        with disposable_workspace() as profile, loopback_fixture() as fixture:
            observe(options, exe, binary, profile / "astra-data", fixture, report)
        report["status"] = "passed"
    except Exception as error:
        report["failure"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        (options.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
