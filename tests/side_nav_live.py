"""Verify client, address and caption side buttons on a private Windows desktop."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import sys
import time
from types import SimpleNamespace

from caption_paint_live import fixture_environment
from frame_effects_live import physical_pixels
from hosted_gestures import verify_candidate
from isolated_desktop import run_on_desktop
from msaa_live import require
from site_efficiency import OwnedBrowser, runner
from smoke import SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT, loopback_fixture, win_error
from surfaces_live import BLANK, wait_for
from titlebar import HTCAPTION, HTCLIENT, TitleBar, packed_point


CLIENT_MESSAGES = (0x020B, 0x020C, 0x020D)  # Down, Up, Double-click
CAPTION_MESSAGES = (0x00AB, 0x00AC, 0x00AD)
PAGES = ("one", "two", "three", "four")


def expected(server, page):
    return f"Astra Fixture {page.title()} — Astra", server.url(page)


def send_button(browser, hwnd, message, button, low_word, point):
    browser.require_owned(hwnd)
    result = ctypes.c_size_t()
    flags = SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT
    ctypes.set_last_error(0)
    if not browser.native.send_timeout(
        hwnd, message, (button << 16) | low_word, packed_point(*point),
        flags, 750, ctypes.byref(result),
    ):
        raise win_error("SendMessageTimeoutW for side button")
    require(result.value == 1, f"Window did not consume side-button message {message:#06x}")


def check_chrome(job, frame, server, report):
    browser = OwnedBrowser(job, frame)
    title = TitleBar(SimpleNamespace(browser=browser, native=browser.native), frame)
    wait_for("the native New Tab page", lambda: browser.state(frame) == BLANK)
    for page in PAGES:
        browser.navigate(frame, server.url(page))
        wait_for(
            f"fixture {page}",
            lambda: server.beacons(page) and browser.state(frame) == expected(server, page),
        )

    toolbar = (title.px(25), title.px(62))
    title.expect_hit("painted toolbar", title.screen_point(*toolbar), HTCLIENT)
    edit = browser.address(frame)
    title.verify_address(edit)
    left, top, right, bottom = title.bounds(edit)
    caption = title.caption_gap()[0]
    targets = (
        ("toolbar", frame, toolbar, None, CLIENT_MESSAGES),
        ("address", edit, ((right - left) // 2, (bottom - top) // 2), None, CLIENT_MESSAGES),
        ("caption", frame, caption, HTCAPTION, CAPTION_MESSAGES),
    )
    for name, hwnd, point, hit, messages in targets:
        down, up, double_click = messages
        checks = report["checks"][name] = []
        for start, destination, button, press in (
            ("four", "three", 1, down),
            ("three", "two", 1, double_click),
            ("two", "three", 2, down),
            ("three", "four", 2, double_click),
        ):
            pressed = hit if hit is not None else (0x20 if button == 1 else 0x40)
            counts = {page: server.beacons(page) for page in PAGES}
            send_button(browser, hwnd, press, button, pressed, point)
            require(browser.state(frame) == expected(server, start), f"{name} navigated before release")
            if start == "three" and destination == "two":
                send_button(browser, hwnd, up, 3, hit or 0, point)
                require(browser.state(frame) == expected(server, start), f"{name} acted on an unknown button")
            send_button(browser, hwnd, up, button, hit or 0, point)
            wait_for(
                f"{name} side button to render {destination}",
                lambda: server.beacons(destination) > counts[destination]
                and browser.state(frame) == expected(server, destination),
            )
            # Allow a duplicate history request to reach the fixture before checking counts.
            until = time.monotonic() + 0.25
            while time.monotonic() < until:
                require(browser.state(frame) == expected(server, destination), f"{name} navigated twice")
                time.sleep(0.025)
            counts[destination] += 1
            require(
                all(server.beacons(page) == counts[page] for page in PAGES),
                f"{name} rendered an extra page",
            )
            checks.append({
                "button": button, "press_message": hex(press),
                "destination": server.url(destination),
            })


def run(exe, desktop, report):
    candidate = runner.Browser("Astra", exe, report["sha256"][:16])
    runner.verify_profile_policy(candidate)
    profile = runner.disposable_profile()
    try:
        argv, env = runner.browser_command(candidate, profile, (), "fresh")
        with physical_pixels(), loopback_fixture() as server, runner.Job(
            runner.Windows(), argv, fixture_environment(env, server), desktop=desktop
        ) as job:
            frame = wait_for("the owned Astra frame", lambda: job.main_window("Astra"))
            try:
                check_chrome(job, frame, server, report)
            finally:
                report["graceful_exit"] = job.graceful_exit("Astra")
            require(report["graceful_exit"], "The disposable Astra process did not exit gracefully")
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    require(report["profile_removed"], "The disposable Astra profile could not be removed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--hosted-display", action="store_true")
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if (
        sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8
        or exe.name.lower() != "astra.exe" or not exe.is_file()
    ):
        parser.error("Provide an existing Astra.exe and run on Windows with 64-bit Python")
    out.mkdir(parents=True, exist_ok=False)
    with exe.open("rb") as executable:
        report = {
            "exe": str(exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
            "desktop": "isolated_non_input", "status": "failed", "checks": {},
        }
    try:
        if args.hosted_display:
            verify_candidate(exe, report["sha256"])
            report["desktop"] = "hosted_input"
            run(exe, None, report)
        else:
            run_on_desktop(lambda desktop: run(exe, desktop, report))
        report["status"] = "passed"
    except (OSError, RuntimeError) as error:
        report["error"] = str(error)
    result = out / "report.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(result, report["status"], report.get("error", ""))
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
