"""Capture Astra layouts with a disposable profile and owned-window messages.

    python tests/visual.py --exe path/to/astra.exe --out out/visual

This checks rendered fixture pixels and native edit geometry, not accessibility,
interaction quality, DPI behavior, or visual correctness of every control.
"""

import argparse
import ctypes
from ctypes import wintypes
import json
from pathlib import Path
import sqlite3
import sys
import tempfile

from smoke import (
    PAGES,
    PW_RENDERFULLCONTENT,
    Smoke,
    SmokeFailure,
    VK_CONTROL,
    bind,
    loopback_fixture,
    win_error,
)


def edit_rect(smoke, frame, original_edit):
    browser = smoke.browser
    edit = browser.address(frame)
    if edit != original_edit or not browser.native.visible(edit):
        raise SmokeFailure("The original native address edit is missing or hidden")
    rect = wintypes.RECT()
    if not browser.native.window_rect(edit, ctypes.byref(rect)):
        raise win_error("GetWindowRect(address edit)")
    width, height = rect.right - rect.left, rect.bottom - rect.top
    if width < 50 or height < 10:
        raise SmokeFailure(f"Address edit has unusable dimensions: {width}x{height}")
    return {"left": rect.left, "top": rect.top, "width": width, "height": height}


def resize(smoke, frame, width, height):
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    set_pos = bind(
        user32,
        "SetWindowPos",
        wintypes.BOOL,
        wintypes.HWND,
        wintypes.HWND,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.UINT,
    )
    smoke.browser.require_owned(frame)
    if not set_pos(frame, None, 0, 0, width, height, 0x0016):
        raise win_error("SetWindowPos")

    def correct_size():
        rect = wintypes.RECT()
        smoke.browser.require_owned(frame)
        if not smoke.native.window_rect(frame, ctypes.byref(rect)):
            raise win_error("GetWindowRect(frame)")
        return rect.right - rect.left == width and rect.bottom - rect.top == height

    smoke.wait(f"{width}x{height} frame", correct_size)


def click(smoke, frame, x, y):
    # Client coordinates for the 1280x800 layout used by this test.
    position = (y << 16) | x
    smoke.browser.post(frame, 0x0201, 1, position)
    smoke.browser.post(frame, 0x0202, 0, position)


def pixel(capture, x, y):
    offset = 4 * (y * capture.width + x)
    blue, green, red, _ = capture.pixels[offset : offset + 4]
    return red, green, blue


def capture(smoke, frame, edit, filename, expected=(), theme=None):
    def ready():
        image = smoke.browser.capture(frame, PW_RENDERFULLCONTENT)
        if not all(image.contains(PAGES[page]) for page in expected):
            return None
        if theme:
            # This point lies on the new-tab background, away from controls.
            rgb = pixel(image, 20, 150)
            if theme == "light" and min(rgb) < 200:
                return None
            if theme == "dark" and max(rgb) > 80:
                return None
        return image

    image = smoke.wait(f"rendered pixels in {filename}", ready)
    geometry = edit_rect(smoke, frame, edit)
    image.save(smoke.args.out / filename)
    print(f"PASS {filename}: {image.width}x{image.height}, edit {geometry}", flush=True)
    return {"width": image.width, "height": image.height, "address_edit": geometry}


def clean_shutdown(smoke):
    smoke.browser.cleanup()
    code = smoke.browser.process.poll()
    if code != 0:
        raise SmokeFailure(f"Astra did not shut down cleanly (exit {code})")


def set_light(profile):
    databases = list(profile.rglob("session.sqlite3"))
    if len(databases) != 1:
        raise SmokeFailure(
            f"Expected one isolated session database, found {len(databases)}"
        )
    with sqlite3.connect(databases[0]) as conn:
        row = conn.execute(
            "SELECT payload FROM session_rows WHERE kind=0 AND owner=0 AND position=0"
        ).fetchone()
        if row is None:
            raise SmokeFailure("Isolated settings row is missing")
        settings = json.loads(row[0])
        settings.update(theme="light", vertical=False)
        conn.execute(
            "UPDATE session_rows SET payload=? WHERE kind=0 AND owner=0 AND position=0",
            (json.dumps(settings),),
        )
    with sqlite3.connect(databases[0]) as conn:
        saved = json.loads(
            conn.execute(
                "SELECT payload FROM session_rows WHERE kind=0 AND owner=0 AND position=0"
            ).fetchone()[0]
        )
        if saved["theme"] != "light" or saved["vertical"]:
            raise SmokeFailure("Light theme did not persist in the isolated database")


def run(args, profile, server):
    smoke = Smoke(args, profile, server)
    captures = {}
    try:
        smoke.start(False)
        (frame,) = smoke.wait("frame", lambda: smoke.window_count(1))
        smoke.blank_tab(frame)
        edit = smoke.browser.address(frame)
        captures["wide-new.png"] = capture(smoke, frame, edit, "wide-new.png")
        header = smoke.browser.capture(frame, PW_RENDERFULLCONTENT, top_height=100)
        header.save(smoke.args.out / "header.png")
        for width, name in [(680, "narrow-new.png"), (430, "very-narrow-new.png")]:
            resize(smoke, frame, width, 700)
            captures[name] = capture(smoke, frame, edit, name)
        resize(smoke, frame, 1280, 800)
        horizontal = captures["wide-new.png"]["address_edit"]["left"]
        click(smoke, frame, 22, 21)
        smoke.wait(
            "expanded vertical sidebar",
            lambda: edit_rect(smoke, frame, edit)["left"] > horizontal + 100,
        )
        captures["vertical-new.png"] = capture(smoke, frame, edit, "vertical-new.png")
        smoke.navigate(frame, "one")
        smoke.browser.key(frame, ord("T"), VK_CONTROL)
        smoke.blank_tab(frame)
        smoke.navigate(frame, "two")
        captures["vertical-two-tabs.png"] = capture(
            smoke, frame, edit, "vertical-two-tabs.png", ("two",)
        )
        # The vertical-tabs toggle is anchored to the bottom of the client.
        area = wintypes.RECT()
        client_rect = bind(
            ctypes.WinDLL("user32", use_last_error=True),
            "GetClientRect",
            wintypes.BOOL,
            wintypes.HWND,
            ctypes.POINTER(wintypes.RECT),
        )
        if not client_rect(frame, ctypes.byref(area)):
            raise win_error("GetClientRect")
        click(smoke, frame, 22, area.bottom - 23)
        smoke.wait(
            "horizontal tabs",
            lambda: edit_rect(smoke, frame, edit)["left"] == horizontal,
        )
        smoke.browser.key(frame, 0xDC, VK_CONTROL)  # Toggle the split using Ctrl+Backslash.
        captures["split-two-tabs.png"] = capture(
            smoke, frame, edit, "split-two-tabs.png", ("one", "two")
        )
        clean_shutdown(smoke)
        set_light(profile)
        smoke.start(False)
        (frame,) = smoke.wait("light frame", lambda: smoke.window_count(1))
        smoke.blank_tab(frame)
        edit = smoke.browser.address(frame)
        captures["light-new.png"] = capture(
            smoke, frame, edit, "light-new.png", theme="light"
        )
        resize(smoke, frame, 680, 700)
        captures["light-narrow.png"] = capture(
            smoke, frame, edit, "light-narrow.png", theme="light"
        )
        clean_shutdown(smoke)
    finally:
        if smoke.browser and smoke.browser.process.poll() is None:
            smoke.browser.cleanup()
    return captures


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("this test requires Windows")
    if not 0 < args.timeout < float("inf"):
        parser.error("timeout must be finite and positive")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if not args.exe.is_file():
        parser.error(f"executable not found: {args.exe}")
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(
        prefix="astra-visual-", ignore_cleanup_errors=True
    ) as temp:
        with loopback_fixture() as server:
            captures = run(args, Path(temp), server)
    (args.out / "results.json").write_text(
        json.dumps(captures, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
