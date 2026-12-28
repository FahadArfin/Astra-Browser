"""Observe the Windows shell's Snap Layouts popup through Win32."""

import ctypes
from ctypes import wintypes as w
from dataclasses import dataclass
from pathlib import Path

from smoke import bind, win_error


# These include the XAML island classes used by the shell's SnapFlyout host.
HOST_CLASSES = {
    "XamlExplorerHostIslandWindow",
    "XamlExplorerHostIslandWindow_WASDK",
    "Xaml_WindowedPopupClass",
    "Microsoft.UI.Content.PopupWindowSiteBridge",
    "Windows.UI.Core.CoreWindow",
}
CONTENT_CLASSES = HOST_CLASSES | {
    "Windows.UI.Composition.DesktopWindowContentBridge",
    "Microsoft.UI.Content.DesktopChildSiteBridge",
}
SHELL_SYSTEM_EXES = {"shellhost.exe", "shellhost_uia.exe"}
SHELL_APP_EXES = {"shellexperiencehost.exe", "shellhost.exe", "shellhost_uia.exe"}


@dataclass(frozen=True)
class ShellWindow:
    hwnd: int
    root: int
    pid: int
    image: str
    host_class: str
    window_class: str
    bounds: tuple[int, int, int, int]

    def evidence(self):
        return {
            "host": self.image,
            "host_class": self.host_class,
            "window_class": self.window_class,
            "window_bounds": self.bounds,
        }


class FlyoutProbe:
    def __init__(self, native, desktop, title, anchor):
        self.native = native
        self.desktop = desktop
        self.title = title
        self.anchor = anchor
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.enum_children = bind(user, "EnumChildWindows", w.BOOL, w.HWND, native.enumerator, w.LPARAM)
        self.is_child = bind(user, "IsChild", w.BOOL, w.HWND, w.HWND)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        windows_dir = bind(kernel, "GetSystemWindowsDirectoryW", w.UINT, w.LPWSTR, w.UINT)
        buffer = ctypes.create_unicode_buffer(32768)
        length = windows_dir(buffer, len(buffer))
        if not 0 < length < len(buffer):
            raise win_error("GetSystemWindowsDirectoryW")
        self.windows = Path(buffer.value)
        self.open_process = bind(kernel, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        self.image_path = bind(kernel, "QueryFullProcessImageNameW", w.BOOL, w.HANDLE, w.DWORD,
                               w.LPWSTR, ctypes.POINTER(w.DWORD))
        self.close = bind(kernel, "CloseHandle", w.BOOL, w.HANDLE)
        self.initial = set(self.host_windows().values())
        self.following = {}

    def shell_image(self, pid):
        handle = self.open_process(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            return None
        try:
            buffer = ctypes.create_unicode_buffer(32768)
            length = w.DWORD(len(buffer))
            if not self.image_path(handle, 0, buffer, ctypes.byref(length)):
                return None
            path = Path(buffer.value)
        finally:
            self.close(handle)
        if path == self.windows / "explorer.exe":
            return path.name
        if path.parent == self.windows / "System32" and path.name.casefold() in SHELL_SYSTEM_EXES:
            return path.name
        if path.is_relative_to(self.windows / "SystemApps") and path.name.casefold() in SHELL_APP_EXES:
            return path.name
        return None

    def window_geometry(self, hwnd, classes):
        if not self.native.visible(hwnd):
            return None
        name = ctypes.create_unicode_buffer(128)
        if not self.native.class_name(hwnd, name, len(name)) or name.value not in classes:
            return None
        # A composition host or child can have usable Win32 bounds without DWM frame bounds.
        cloaked = w.DWORD()
        if not self.desktop.dwm_attribute(hwnd, 14, ctypes.byref(cloaked), ctypes.sizeof(cloaked)) and cloaked.value:
            return None
        rect = w.RECT()
        if not self.native.window_rect(hwnd, ctypes.byref(rect)):
            return None
        return name.value, (rect.left, rect.top, rect.right, rect.bottom)

    def near_anchor(self, bounds):
        x, y = self.anchor
        left, top, right, bottom = bounds
        px = self.title.px
        return left - px(120) <= x <= right + px(120) and top - px(90) <= y <= bottom + px(90)

    def host_windows(self):
        candidates = {}
        images = {}

        def add(hwnd, root, pid, image, host_class, window_class, bounds):
            left, top, right, bottom = bounds
            px = self.title.px
            if (
                px(140) <= right - left <= px(850)
                and px(72) <= bottom - top <= px(650)
                and self.near_anchor(bounds)
            ):
                candidates[hwnd] = ShellWindow(hwnd, root, pid, image, host_class, window_class, bounds)

        @self.native.enumerator
        def visit_root(hwnd, _):
            geometry = self.window_geometry(hwnd, HOST_CLASSES)
            if not geometry:
                return True
            host_class, bounds = geometry
            if not self.near_anchor(bounds):
                return True
            pid = self.native.pid(hwnd)
            if not pid:
                return True
            if pid not in images:
                images[pid] = self.shell_image(pid)
            image = images[pid]
            if not image:
                return True
            add(hwnd, hwnd, pid, image, host_class, host_class, bounds)

            @self.native.enumerator
            def visit_child(child, _):
                geometry = self.window_geometry(child, CONTENT_CLASSES)
                if geometry and self.native.pid(child) == pid:
                    window_class, bounds = geometry
                    add(child, hwnd, pid, image, host_class, window_class, bounds)
                return True

            self.enum_children(hwnd, visit_child, 0)
            return True

        if not self.native.enum_windows(visit_root, 0):
            raise win_error("EnumWindows")
        return candidates

    def read(self, diagnostics, *, allow_new):
        hosts = {hwnd: window for hwnd, window in self.host_windows().items() if window not in self.initial}
        following = {}
        for hwnd, window in hosts.items():
            previous = self.following.get(hwnd)
            if allow_new or previous and (
                previous.root, previous.pid, previous.window_class
            ) == (window.root, window.pid, window.window_class):
                following[hwnd] = window
                record = window.evidence()
                if len(diagnostics) < 8 and record not in diagnostics:
                    diagnostics.append(record)
        self.following = following
        if not following:
            return None

        point = self.desktop.pointer()
        hit = self.desktop.window_at(point)
        if not hit:
            return None
        for window in following.values():
            left, top, right, bottom = window.bounds
            if (
                left <= point.x < right and top <= point.y < bottom
                and (hit in (window.hwnd, window.root) or self.is_child(window.hwnd, hit))
                and self.native.visible(window.hwnd)
                and self.native.pid(window.hwnd) == window.pid
            ):
                return {"detected_by": "win32-shell-window", **window.evidence()}
        return None
