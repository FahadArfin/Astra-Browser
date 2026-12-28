"""Check native window states after the frame-effects probe moves to another display."""

import ctypes
from ctypes import wintypes as w

from smoke import bind, win_error
from titlebar import BUTTON_HITS, SC_RESTORE, VK_F11, WM_SYSCOMMAND


SC_MAXIMIZE = 0xF030
WM_DISPLAYCHANGE = 0x007E
MONITOR_DEFAULTTONULL = 0
WORK_AREA_TOLERANCE = 2  # Allow a native edge reveal strip for an auto-hide taskbar.


class MonitorInfo(ctypes.Structure):
    _fields_ = [("size", w.DWORD), ("bounds", w.RECT), ("work", w.RECT), ("flags", w.DWORD)]


def edges(rect):
    return rect.left, rect.top, rect.right, rect.bottom


def check_window_states(probe, monitor, result):
    """Exercise one destination from the monitor_dpi loop and append its evidence."""
    smoke, browser, frame, title = probe.smoke, probe.browser, probe.frame, probe.title
    browser.require_owned(frame)
    user = probe.isolated.user
    monitor_info = bind(user, "GetMonitorInfoW", w.BOOL, w.HANDLE, ctypes.POINTER(MonitorInfo))
    current_monitor = bind(user, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
    info = MonitorInfo(size=ctypes.sizeof(MonitorInfo))
    if not monitor_info(monitor, ctypes.byref(info)):
        raise win_error("GetMonitorInfoW on the destination display")

    bounds, work, normal = edges(info.bounds), edges(info.work), title.bounds(frame)
    result.update(status="checking")
    row = {"monitor_bounds": bounds, "work_area": work, "normal": normal, "stages": {}}
    result["displays"].append(row)

    def observe(label, *, zoomed, address_visible, window_bounds=None, work_area=None,
                caption=False):
        def matching_frame():
            window = title.bounds(frame)
            client = w.RECT()
            if not title.client_rect(frame, ctypes.byref(client)):
                raise win_error("GetClientRect on the destination display")
            screen_client = (*title.screen_point(client.left, client.top),
                             *title.screen_point(client.right, client.bottom))
            sample = {
                "window": window,
                "client": screen_client,
                "on_destination": current_monitor(frame, MONITOR_DEFAULTTONULL) == monitor,
                "maximized": bool(title.is_zoomed(frame)),
                "address_visible": bool(browser.native.visible(probe.edit)),
            }
            row["stages"][label] = sample
            if not sample["on_destination"] or sample["maximized"] != zoomed:
                return None
            if sample["address_visible"] != address_visible or title.is_iconic(frame):
                return None
            if window_bounds is not None and window != window_bounds:
                return None
            if work_area is not None and any(
                abs(actual - expected) > WORK_AREA_TOLERANCE
                for actual, expected in zip(screen_client, work_area)
            ):
                return None
            if caption:
                points = title.buttons()
                sample["caption_points"] = points
                sample["caption_hits"] = {name: title.hit(point) for name, point in points.items()}
                if sample["caption_hits"] != BUTTON_HITS:
                    return None
            return sample

        smoke.wait(f"{label} on display {bounds}", matching_frame)

    observe("normal placement", zoomed=False, address_visible=True, window_bounds=normal,
            caption=True)
    probe.command(WM_SYSCOMMAND, SC_MAXIMIZE)
    observe("native maximize", zoomed=True, address_visible=True, work_area=work)
    browser.key(frame, VK_F11)
    observe("F11 fullscreen", zoomed=False, address_visible=False, window_bounds=bounds)
    # Reproduce stale fullscreen bounds on this display without changing its mode.
    left, top, right, bottom = bounds
    inset_x, inset_y = (right - left) // 8, (bottom - top) // 8
    inset = (left + inset_x, top + inset_y, right - inset_x, bottom - inset_y)
    probe.position(inset[0], inset[1], inset[2] - inset[0], inset[3] - inset[1])
    observe("stale fullscreen bounds", zoomed=False, address_visible=False, window_bounds=inset)
    probe.command(WM_DISPLAYCHANGE)
    observe("fullscreen after display notification", zoomed=False, address_visible=False,
            window_bounds=bounds)
    browser.key(frame, VK_F11)
    observe("F11 exit to maximized", zoomed=True, address_visible=True, work_area=work)
    probe.command(WM_SYSCOMMAND, SC_RESTORE)
    observe("native restore", zoomed=False, address_visible=True, window_bounds=normal,
            caption=True)
    result.update(status="verified")
    result.pop("reason", None)
