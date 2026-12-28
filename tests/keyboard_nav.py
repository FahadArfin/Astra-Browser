"""Verify Astra keyboard navigation and focus painting in a disposable profile."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import uuid

from smoke import (
    PW_RENDERFULLCONTENT,
    VK_CONTROL,
    VK_SHIFT,
    Smoke,
    SmokeFailure,
    bind,
    loopback_fixture,
    win_error,
)


VK_TAB = 0x09
VK_ESCAPE = 0x1B
VK_SPACE = 0x20
VK_HOME = 0x24
VK_LEFT = 0x25
VK_RIGHT = 0x27
VK_F6 = 0x75


class GuiThreadInfo(ctypes.Structure):
    _fields_ = [
        ("size", wintypes.DWORD),
        ("flags", wintypes.DWORD),
        ("active", wintypes.HWND),
        ("focus", wintypes.HWND),
        ("capture", wintypes.HWND),
        ("menu_owner", wintypes.HWND),
        ("move_size", wintypes.HWND),
        ("caret", wintypes.HWND),
        ("caret_rect", wintypes.RECT),
    ]


def changed_pixels(before, after, bounds):
    if (before.width, before.height) != (after.width, after.height):
        raise SmokeFailure(
            "The browser moved to a different capture size during the test"
        )
    left, top, right, bottom = bounds
    if not (0 <= left < right <= before.width and 0 <= top < bottom <= before.height):
        raise SmokeFailure(f"Focus capture bounds are outside the frame: {bounds}")
    return sum(
        before.pixels[offset : offset + 3] != after.pixels[offset : offset + 3]
        for y in range(top, bottom)
        for offset in range(
            4 * (y * before.width + left), 4 * (y * before.width + right), 4
        )
    )


class Keyboard:
    def __init__(self, smoke, frame):
        self.smoke = smoke
        self.browser = smoke.browser
        self.frame = frame
        self.edit = self.browser.address(frame)
        self.browser.require_owned(frame)
        self.thread = smoke.native.window_pid(frame, None)
        if not self.thread:
            raise win_error("GetWindowThreadProcessId")
        user32 = ctypes.WinDLL("user32.dll", use_last_error=True)
        self.get_focus_info = bind(
            user32,
            "GetGUIThreadInfo",
            wintypes.BOOL,
            wintypes.DWORD,
            ctypes.POINTER(GuiThreadInfo),
        )
        self.is_child = bind(
            user32, "IsChild", wintypes.BOOL, wintypes.HWND, wintypes.HWND
        )
        client_to_screen = bind(
            user32,
            "ClientToScreen",
            wintypes.BOOL,
            wintypes.HWND,
            ctypes.POINTER(wintypes.POINT),
        )
        dpi = bind(user32, "GetDpiForWindow", wintypes.UINT, wintypes.HWND)(frame)
        if not dpi:
            raise win_error("GetDpiForWindow")

        frame_rect = wintypes.RECT()
        edit_rect = wintypes.RECT()
        client = wintypes.POINT()
        self.browser.require_owned(self.edit)
        for hwnd, rect in [(frame, frame_rect), (self.edit, edit_rect)]:
            if not smoke.native.window_rect(hwnd, ctypes.byref(rect)):
                raise win_error("GetWindowRect")
        if not client_to_screen(frame, ctypes.byref(client)):
            raise win_error("ClientToScreen")

        def px(dip):
            return (dip * dpi + 48) // 96

        x = client.x - frame_rect.left
        y = client.y - frame_rect.top
        left = edit_rect.left - frame_rect.left
        right = edit_rect.right - frame_rect.left
        side = px(34)
        step = side + px(2)
        top = (edit_rect.top + edit_rect.bottom) // 2 - frame_rect.top - side // 2
        bottom = top + side
        self.capture_height = bottom + px(5)
        self.boxes = {
            "tabs": (x, y, frame_rect.right - frame_rect.left - x, y + px(40)),
            "site info": (
                left - side,
                top + px(3),
                left - px(4) - px(2),
                bottom - px(3),
            ),
            "bookmark": (
                right + px(4) + px(2),
                top + px(3),
                right + side,
                bottom - px(3),
            ),
            "back": (x + px(8), top, x + px(8) + side, bottom),
            "forward": (x + px(8) + step, top, x + px(8) + step + side, bottom),
            "reload": (x + px(8) + 2 * step, top, x + px(8) + 2 * step + side, bottom),
        }

    def focus(self):
        self.browser.require_owned(self.frame)
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not self.get_focus_info(self.thread, ctypes.byref(info)):
            raise win_error("GetGUIThreadInfo")
        return info.focus

    def key(self, key, *modifiers):
        # Posted input enters Astra's own queue without changing system focus or
        # sending messages directly to WebView's renderer windows.
        target = self.edit if self.focus() == self.edit else self.frame
        self.browser.key(target, key, *modifiers)

    def address_focused(self):
        return self.focus() == self.edit

    def page_focused(self):
        focus = self.focus()
        return focus not in (None, self.edit, self.frame) and self.is_child(
            self.frame, focus
        )

    def capture(self):
        return self.browser.capture(
            self.frame, PW_RENDERFULLCONTENT, top_height=self.capture_height
        )

    def painted_focus(self, region, baseline):
        def visibly_focused():
            if self.focus() != self.frame:
                return None
            capture = self.capture()
            if changed_pixels(baseline, capture, self.boxes[region]) >= 20:
                return capture
            return None

        return self.smoke.wait(f"visible keyboard focus on {region}", visibly_focused)


def verify_accessible_controls(smoke, frame):
    """Read the client IAccessible from the owned x64 frame via oleacc."""
    if ctypes.sizeof(ctypes.c_void_p) != 8:
        raise SmokeFailure("The native accessibility check requires x64 Python")
    ole = ctypes.WinDLL("ole32")
    oleacc = ctypes.WinDLL("oleacc")
    automation = ctypes.WinDLL("oleaut32")
    pointer, number = ctypes.c_void_p, ctypes.c_long
    byref = ctypes.byref

    class Variant(ctypes.Structure):
        # Windows x64 VARIANT, using only vt and lVal for VT_I4.
        _fields_ = [("vt", ctypes.c_ushort), ("reserved", ctypes.c_ushort * 3),
                    ("integer", number), ("padding", ctypes.c_byte * 12)]

    smoke.browser.require_owned(frame)
    client = pointer()
    iid = ctypes.create_string_buffer(
        uuid.UUID("618736e0-3c3d-11cf-810c-00aa00389b71").bytes_le
    )
    read = bind(oleacc, "AccessibleObjectFromWindow", number, wintypes.HWND,
                wintypes.DWORD, pointer, ctypes.POINTER(pointer))
    free = bind(automation, "SysFreeString", None, pointer)
    clear = bind(automation, "VariantClear", number, ctypes.POINTER(Variant))
    initialize = bind(ole, "CoInitializeEx", number, pointer, wintypes.DWORD)
    initialized = initialize(None, 2)
    if initialized < 0 and initialized != -2147417850:  # RPC_E_CHANGED_MODE
        raise SmokeFailure("COM initialization failed")
    try:
        if read(frame, 0xFFFFFFFC, iid, byref(client)) < 0 or not client.value:
            raise SmokeFailure("The window has no client accessibility object")
        table = ctypes.cast(client, ctypes.POINTER(ctypes.POINTER(pointer))).contents

        def method(index, *args):
            return ctypes.WINFUNCTYPE(number, pointer, *args)(table[index])

        try:
            count = number()
            if method(8, ctypes.POINTER(number))(client, byref(count)) != 0:
                raise SmokeFailure("Could not enumerate the frame controls")
            if not 1 <= count.value <= 4096:
                raise SmokeFailure("Invalid frame child count")
            name = method(10, Variant, ctypes.POINTER(pointer))
            role = method(13, Variant, ctypes.POINTER(Variant))
            location = method(22, *([ctypes.POINTER(number)] * 4), Variant)
            found = set()
            for i in range(1, count.value + 1):
                child = Variant(vt=3, integer=i)
                label = pointer()
                if name(client, child, byref(label)) or not label.value:
                    continue
                try:
                    value = ctypes.wstring_at(label)
                finally:
                    free(label)
                kind = Variant()
                try:
                    if role(client, child, byref(kind)) or kind.vt != 3:
                        continue
                    if value.startswith("New tab") and kind.integer == 43:
                        item = "New tab button"
                    elif "Astra Fixture One" in value and kind.integer == 37:
                        item = "active page tab"
                    else:
                        continue
                finally:
                    clear(byref(kind))
                x, y, width, height = (number() for _ in range(4))
                if location(client, byref(x), byref(y), byref(width), byref(height), child):
                    raise SmokeFailure(f"Could not locate the {item}")
                if min(width.value, height.value) <= 0:
                    raise SmokeFailure(f"Empty bounds for the {item}")
                found.add(item)
                if len(found) == 2:
                    break
            if len(found) != 2:
                raise SmokeFailure(f"Expected named button and page tab, found {sorted(found)}")
        finally:
            method(2)(client)
    finally:
        if initialized >= 0:
            ole.CoUninitialize()
    smoke.passed("MSAA returned names, roles and nonempty bounds for the active tab and New tab")


def run(smoke):
    smoke.start(restore=False)
    (frame,) = smoke.wait("one browser window", lambda: smoke.window_count(1))
    smoke.blank_tab(frame)
    smoke.navigate(frame, "one")
    verify_accessible_controls(smoke, frame)
    keyboard = Keyboard(smoke, frame)

    keyboard.key(VK_F6)
    smoke.wait("F6 focus in the address edit", keyboard.address_focused)
    baseline = keyboard.capture()
    keyboard.key(VK_F6)
    keyboard.painted_focus("tabs", baseline)
    keyboard.key(VK_F6)
    smoke.wait("F6 focus in the web page", keyboard.page_focused)
    baseline = keyboard.capture()
    smoke.passed("F6 moved focus through the address edit, tabs, and rendered page")

    keyboard.key(ord("L"), VK_CONTROL)
    smoke.wait("Ctrl+L focus in the address edit", keyboard.address_focused)
    smoke.passed("Ctrl+L focused the address edit independently of F6")
    keyboard.key(VK_TAB)
    keyboard.painted_focus("bookmark", baseline)
    keyboard.key(VK_TAB, VK_SHIFT)
    smoke.wait("Shift+Tab focus back in the address edit", keyboard.address_focused)
    keyboard.key(VK_TAB, VK_SHIFT)
    keyboard.painted_focus("site info", baseline)
    keyboard.key(VK_RIGHT)
    smoke.wait("Right Arrow focus in the address edit", keyboard.address_focused)
    keyboard.key(VK_TAB, VK_SHIFT)
    keyboard.painted_focus("site info", baseline)
    smoke.passed(
        "Tab, Shift+Tab, and Right Arrow moved between toolbar controls and the address edit"
    )

    keyboard.key(VK_HOME)
    keyboard.painted_focus("back", baseline)
    keyboard.key(VK_RIGHT)
    keyboard.painted_focus("forward", baseline)
    keyboard.key(VK_RIGHT)
    keyboard.painted_focus("reload", baseline)
    keyboard.key(VK_LEFT)
    keyboard.painted_focus("forward", baseline)
    keyboard.key(VK_RIGHT)
    focused = keyboard.painted_focus("reload", baseline)
    focused.save(smoke.args.out / "toolbar-keyboard-focus.png")
    before = smoke.server.beacons("one")
    keyboard.key(VK_SPACE)
    smoke.page(frame, "one", before)
    smoke.passed(
        "Home and both arrow keys moved the visible toolbar focus, and Space reloaded the page"
    )

    keyboard.painted_focus("reload", baseline)
    keyboard.key(VK_ESCAPE)
    smoke.wait("Escape to restore focus to the rendered page", keyboard.page_focused)

    def outline_removed():
        after = keyboard.capture()
        region = keyboard.boxes["reload"]
        return changed_pixels(baseline, after, region) < 20

    smoke.wait("the toolbar focus outline to clear", outline_removed)
    smoke.passed(
        "Escape cleared the toolbar focus outline and returned focus to the page"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/keyboard-nav"))
    parser.add_argument("--timeout", type=float, default=10)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)

    with (
        tempfile.TemporaryDirectory(
            prefix="astra-keyboard-", ignore_cleanup_errors=True
        ) as profile,
        loopback_fixture() as server,
    ):
        smoke = Smoke(args, Path(profile).resolve(), server)
        failure = None
        try:
            run(smoke)
        except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
            failure = str(error)
            print(f"FAIL  {failure}", file=sys.stderr)
        finally:
            if smoke.browser:
                smoke.browser.cleanup()
    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed" if failure else "passed",
        "checks": smoke.checks,
        "failure": failure,
    }
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(failure is not None)


if __name__ == "__main__":
    sys.exit(main())
