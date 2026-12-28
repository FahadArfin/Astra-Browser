"""Admit gesture fixtures to the disposable hosted desktop and its display mode."""

from contextlib import contextmanager
import hashlib
import os
import subprocess
from unittest.mock import patch


def verify_candidate(exe, digest=None):
    from caption_paint_live import require_hosted_interface
    from site_efficiency import runner

    if digest is None:
        with exe.open("rb") as binary:
            digest = hashlib.file_digest(binary, "sha256").hexdigest()
    require_hosted_interface(exe, digest)
    runner.verify_profile_policy(runner.Browser("Astra", exe, digest[:16]))


@contextmanager
def loopback_webview(server, hosted):
    if not hosted:
        yield
        return

    from caption_paint_live import fixture_environment

    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
    with patch.dict(os.environ, fixture_environment(env, server), clear=True):
        yield


def post_right_click(browser, hwnd, screen):
    import ctypes
    from ctypes import wintypes as w
    from smoke import bind, win_error
    from titlebar import packed_point

    browser.require_owned(hwnd)
    to_client = bind(ctypes.WinDLL("user32", use_last_error=True), "ScreenToClient", w.BOOL,
                     w.HWND, ctypes.POINTER(w.POINT))
    point = w.POINT(*screen)
    if not to_client(hwnd, ctypes.byref(point)):
        raise win_error("Translate the owned right-click point")
    position = packed_point(point.x, point.y)
    browser.post(hwnd, 0x0204, 0x0002, position)  # WM_RBUTTONDOWN, MK_RBUTTON
    browser.post(hwnd, 0x0205, 0, position)  # WM_RBUTTONUP


def set_resolution(width, height):
    # This is the Windows Server display cmdlet used by the separate DPI job.
    result = subprocess.run([
        "powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
        f"$ErrorActionPreference = 'Stop'; Set-DisplayResolution -Width {width} -Height {height} -Force",
    ], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
       timeout=20, check=False)
    if result.returncode:
        raise RuntimeError(f"Windows rejected the hosted display mode {width}×{height} (exit {result.returncode})")


@contextmanager
def gesture_display(exe, digest):
    from frame_effects_live import physical_pixels
    from hosted_dpi import display, wait_for_display
    from site_efficiency import runner

    verify_candidate(exe, digest)
    original, dpi = display()
    left, top, right, bottom = original
    with physical_pixels():
        work = runner.Windows().primary_work_area()
    if not work:
        raise RuntimeError("The hosted work area could not be verified")
    if work[2] - work[0] >= 1400 and work[3] - work[1] >= 900:
        print(f"Hosted gestures display {right - left}×{bottom - top} at {dpi} DPI", flush=True)
        yield
        return

    try:
        set_resolution(1920, 1080)
        wait_for_display((left, top, left + 1920, top + 1080), dpi)
        with physical_pixels():
            work = runner.Windows().primary_work_area()
        if not work or work[2] - work[0] < 1400 or work[3] - work[1] < 900:
            raise RuntimeError("The hosted work area is too small for the 1280×800 frame and drag surfaces")
        print(f"Hosted gestures display 1920×1080 at {dpi} DPI", flush=True)
        yield
    finally:
        if display()[0] != original:
            set_resolution(right - left, bottom - top)
        wait_for_display(original, dpi)
