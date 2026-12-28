"""Independent Windows effective DPI and loopback viewport checks."""

import ctypes
from ctypes import wintypes as w

from resize_viewports_live import webview_hosts
from smoke import SmokeFailure, bind, win_error


PER_MONITOR_V2 = ctypes.c_void_p(-4)
WS_POPUP = 0x80000000
PAGE = "one"


def reference_dpis(user, monitors):
    """Measure each display with a fresh, hidden PMv2 native window.

    The caller has already checked its non-input desktop and entered PMv2.
    A new HWND at each monitor center makes this independent of Astra's DPI,
    placement handling, and Windows DPI virtualization for unaware windows.
    """
    create = bind(user, "CreateWindowExW", w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD,
                  ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                  w.HWND, w.HMENU, w.HINSTANCE, w.LPVOID)
    destroy = bind(user, "DestroyWindow", w.BOOL, w.HWND)
    visible = bind(user, "IsWindowVisible", w.BOOL, w.HWND)
    current = bind(user, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
    awareness = bind(user, "GetWindowDpiAwarenessContext", w.HANDLE, w.HWND)
    equal = bind(user, "AreDpiAwarenessContextsEqual", w.BOOL, w.HANDLE, w.HANDLE)
    dpi_for_window = bind(user, "GetDpiForWindow", w.UINT, w.HWND)
    result = {}
    for monitor, (left, top, right, bottom) in monitors.items():
        x, y = (left + right) // 2, (top + bottom) // 2
        hwnd = create(0, "STATIC", None, WS_POPUP, x, y, 1, 1, None, None, None, None)
        if not hwnd:
            raise win_error("CreateWindowExW for monitor DPI reference")
        try:
            if visible(hwnd) or current(hwnd, 0) != monitor or not equal(awareness(hwnd), PER_MONITOR_V2):
                raise SmokeFailure(f"Invalid hidden PMv2 DPI reference on monitor at {(left, top)}")
            dpi = dpi_for_window(hwnd)
            if not dpi:
                raise win_error("GetDpiForWindow for monitor DPI reference")
            result[monitor] = dpi
        finally:
            if not destroy(hwnd):
                raise win_error("DestroyWindow for monitor DPI reference")
    return result


def viewport_at_dpi(sample, native_size, dpi, after_sequence):
    if sample is None or not sample["visible"] or sample["sequence"] <= after_sequence:
        return False
    scale = sample["scale"]
    return (
        abs(scale - dpi / 96) <= 0.001
        and all(css > 0 and native > 0 and abs(css * scale - native) <= 4
                for css, native in zip(sample["size"], native_size, strict=True))
    )


def read_viewport(probe, dpi, after_sequence=0):
    visible = [hwnd for hwnd, shown in webview_hosts(probe) if shown]
    if len(visible) != 1:
        return None
    left, top, right, bottom = probe.title.bounds(visible[0])
    native_size = (right - left, bottom - top)
    server = probe.smoke.server
    with server.lock:
        samples = server.viewport_samples[PAGE]
        sample = samples[max(samples)] if samples else None
    if not viewport_at_dpi(sample, native_size, dpi, after_sequence):
        return None
    return {"native_size": native_size, **sample}
