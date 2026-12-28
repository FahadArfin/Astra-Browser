"""Launch isolated, headed Windows browser benchmarks and write CSV evidence."""

from __future__ import annotations

import argparse
from collections import Counter
from contextlib import closing
import csv
import ctypes
from ctypes import wintypes as w
from dataclasses import dataclass
from datetime import datetime, timezone
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
import re
from pathlib import Path
import platform
import shutil
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, build_opener
from uuid import uuid4


ROOT = Path(__file__).resolve().parents[1]
CONTRACT_VERSION = 2
YOUTUBE_MIN_PRESENTED_FPS = 55
WINDOW_SIZE = (1280, 800)
MIXED_SCROLL_MIN_BEACONS = 2
MIXED_SCROLL_MAX_GAP_SECONDS = 2.0
HEAVY_FIXTURE_BYTES = 32 * 1024 * 1024
MIN_VIDEO_FRAME_INTERVALS = 14
HTTP = build_opener(ProxyHandler({}))


@dataclass(frozen=True)
class Browser:
    name: str
    path: Path
    version: str


@dataclass(frozen=True)
class Scenario:
    name: str
    tabs: int = 0
    seconds: float = 5
    action: str = ""
    media: tuple[str, ...] = ()
    youtube_resolution: tuple[int, int] | None = None


@dataclass(frozen=True)
class FixtureSelection:
    url: str | None = None
    frame_at: float | None = None

    @property
    def label(self):
        return fixture_label(urlsplit(self.url).path) if self.url else None

    @property
    def evidence(self):
        if self.frame_at is not None:
            return "title-and-frame"
        return "title-only" if self.url else "unverified"


@dataclass(frozen=True)
class AstraSession:
    dirty: bool
    window_id: int
    active_id: int
    tabs: tuple[tuple[int, str], ...]

    @property
    def urls(self):
        return tuple(url for _, url in self.tabs)

    @property
    def active_url(self):
        return next((url for tab_id, url in self.tabs if tab_id == self.active_id), None)

    @property
    def layout(self):
        return self.window_id, self.active_id, self.tabs


SCENARIOS = {
    s.name: s for s in (
        Scenario("empty", 1),
        Scenario("search", 1),
        Scenario("five-social", 5, 30, "social"),
        Scenario("ten-mixed", 10, action="browse"),
        Scenario("ten-idle", 10),
        Scenario("thirty-mixed", 30),
        Scenario("fifty-tabs", 50),
        Scenario("hundred-restored", 100, action="restore"),
        Scenario("twitch-live", seconds=60, media=("twitch",)),
        Scenario("kick-live", seconds=60, media=("kick",)),
        Scenario("youtube-1440p60", seconds=60, media=("youtube",), youtube_resolution=(2560, 1440)),
        Scenario("youtube-4k60", seconds=60, media=("youtube",), youtube_resolution=(3840, 2160)),
        Scenario("live-plus-social", 5, 60, "social", ("twitch",)),
        Scenario("simultaneous-streams", seconds=60, media=("twitch", "kick")),
        Scenario("idle-30m", 10, 30 * 60),
        Scenario("endurance", 10, 60 * 60, "browse"),
        Scenario("tab-churn", 1, 40, "churn"),
        Scenario("memory-recovery", 6, 50, "recover"),
        Scenario("cold-start", 1),
        Scenario("warm-start", 1, action="warm"),
        Scenario("session-restore", 10, action="restore"),
        Scenario("fullscreen", 1, 25, "fullscreen"),
    )
}
DEFAULT_SCENARIOS = ("empty", "ten-mixed")
BROWSERS = ("Astra", "Edge", "Chrome", "Firefox", "Brave")
COUNTERS = {
    "private_ws_bytes": "bytes",
    "private_ws_processes_sampled": "processes",
    "unique_tree_ws_bytes": "bytes",
    "unique_tree_ws_lower_bound_bytes": "bytes",
    "private_commit_bytes": "bytes",
    "private_commit_processes_sampled": "processes",
    "dedicated_vram_bytes": "bytes",
    "shared_gpu_memory_bytes": "bytes",
    "dedicated_vram_lower_bound_bytes": "bytes",
    "shared_gpu_memory_lower_bound_bytes": "bytes",
    "cpu_time_seconds": "seconds",
    "cpu_percent": "percent",
    "gpu_percent": "percent",
    "video_decode_percent": "percent",
    "video_codec_percent": "percent",
    "process_count": "processes",
}
COMPLETE_MEMORY_METRICS = {"private_ws_bytes", "private_commit_bytes"}
SAMPLE_METRICS = {
    **COUNTERS,
    "dropped_video_frames": "frames",
    "video_frame_interval_p95_ms": "ms",
    "video_width_px": "px",
    "video_height_px": "px",
    "presented_video_fps": "frames/sec",
    "video_buffer_ahead_seconds": "seconds",
    "video_waiting_for_data_tabs": "tabs",
}
EVENT_METRICS = {
    "startup_window_ms": "ms",
    "startup_first_frame_ms": "ms",
    "page_load_ms": "ms",
    "tab_switch_ms": "ms",
    "sleeping_tab_restore_ms": "ms",
    "session_restore_ms": "ms",
    "restored_tabs": "tabs",
    "restored_loaded_tabs": "tabs",
    "fullscreen_transition_ms": "ms",
    "memory_growth_bytes_per_min": "bytes/min",
    "memory_recovered_bytes": "bytes",
}
RUN_FIELDS = (
    "scenario", "browser", "version", "run_id", "condition_id", "status",
    "metric", "unit", "median", "peak", "notes",
)
RAW_FIELDS = (
    "scenario", "browser", "version", "run_id", "condition_id", "utc",
    "elapsed_seconds", "phase", "pids", "metric", "unit", "value", "notes",
)


class Unsupported(RuntimeError):
    """A workload cannot be exercised by the installed browser or setup."""


class FileVersion(ctypes.Structure):
    _fields_ = [(name, w.DWORD) for name in (
        "signature", "structure_version", "file_ms", "file_ls", "product_ms",
        "product_ls", "flags_mask", "flags", "os", "file_type", "subtype",
        "date_ms", "date_ls",
    )]


def browser_version(path: Path) -> str:
    version = ctypes.WinDLL("version", use_last_error=True)
    version.GetFileVersionInfoSizeW.argtypes = [w.LPCWSTR, ctypes.POINTER(w.DWORD)]
    version.GetFileVersionInfoSizeW.restype = w.DWORD
    version.GetFileVersionInfoW.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID]
    version.VerQueryValueW.argtypes = [w.LPCVOID, w.LPCWSTR, ctypes.POINTER(w.LPVOID), ctypes.POINTER(w.UINT)]
    size = version.GetFileVersionInfoSizeW(str(path), None)
    data = ctypes.create_string_buffer(size)
    pointer = w.LPVOID()
    length = w.UINT()
    if size and version.GetFileVersionInfoW(str(path), 0, size, data):
        if version.VerQueryValueW(data, "\\", ctypes.byref(pointer), ctypes.byref(length)):
            value = ctypes.cast(pointer, ctypes.POINTER(FileVersion)).contents
            if value.signature == 0xFEEF04BD and (value.file_ms or value.file_ls):
                return ".".join(str(part) for part in (
                    value.file_ms >> 16, value.file_ms & 0xFFFF,
                    value.file_ls >> 16, value.file_ls & 0xFFFF,
                ))
    with path.open("rb") as executable:
        return "sha256-" + hashlib_file(executable)[:16]


def hashlib_file(file) -> str:
    digest = sha256()
    for block in iter(lambda: file.read(1024 * 1024), b""):
        digest.update(block)
    return digest.hexdigest()


def available_browsers(args) -> dict[str, Browser | None]:
    folders = [Path(value) for name in ("ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA")
               if (value := os.environ.get(name))]
    locations = {
        "Astra": (args.astra, ROOT / "target" / "release" / "astra.exe"),
        "Edge": (args.edge, *(folder / "Microsoft/Edge/Application/msedge.exe" for folder in folders)),
        "Chrome": (args.chrome, *(folder / "Google/Chrome/Application/chrome.exe" for folder in folders)),
        "Firefox": (args.firefox, *(folder / "Mozilla Firefox/firefox.exe" for folder in folders)),
        "Brave": (args.brave, *(folder / "BraveSoftware/Brave-Browser/Application/brave.exe" for folder in folders)),
    }
    discovered = {}
    for name in args.browsers:
        override, *defaults = locations[name]
        candidates = [override] if override else defaults
        path = next((Path(candidate).resolve() for candidate in candidates if Path(candidate).is_file()), None)
        discovered[name] = Browser(name, path, browser_version(path)) if path else None
    return discovered


class StartupInfo(ctypes.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("reserved", w.LPWSTR), ("desktop", w.LPWSTR),
        ("title", w.LPWSTR), ("x", w.DWORD), ("y", w.DWORD), ("x_size", w.DWORD),
        ("y_size", w.DWORD), ("x_chars", w.DWORD), ("y_chars", w.DWORD),
        ("fill", w.DWORD), ("flags", w.DWORD), ("show", w.WORD),
        ("reserved_length", w.WORD), ("reserved_pointer", w.LPVOID),
        ("std_input", w.HANDLE), ("std_output", w.HANDLE), ("std_error", w.HANDLE),
    ]


class ProcessInfo(ctypes.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE), ("pid", w.DWORD), ("tid", w.DWORD)]


class JobLimits(ctypes.Structure):
    _fields_ = [
        ("process_limit", ctypes.c_longlong), ("job_limit", ctypes.c_longlong),
        ("flags", w.DWORD), ("min_ws", ctypes.c_size_t), ("max_ws", ctypes.c_size_t),
        ("active_limit", w.DWORD), ("affinity", ctypes.c_size_t),
        ("priority", w.DWORD), ("schedule", w.DWORD),
    ]


class ExtendedLimits(ctypes.Structure):
    _fields_ = [("basic", JobLimits), ("io", ctypes.c_ulonglong * 6),
                ("process_mem", ctypes.c_size_t), ("job_mem", ctypes.c_size_t),
                ("process_peak", ctypes.c_size_t), ("job_peak", ctypes.c_size_t)]


class JobAccounting(ctypes.Structure):
    _fields_ = [(name, ctypes.c_longlong) for name in (
        "total_user", "total_kernel", "period_user", "period_kernel",
    )] + [(name, w.DWORD) for name in ("faults", "total", "active", "terminated")]


class MonitorInfo(ctypes.Structure):
    _fields_ = [("size", w.DWORD), ("monitor", w.RECT), ("work", w.RECT), ("flags", w.DWORD)]


def define(dll, name, argtypes, restype=w.BOOL):
    function = getattr(dll, name)
    function.argtypes = argtypes
    function.restype = restype
    return function


class Windows:
    def __init__(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        user = ctypes.WinDLL("user32", use_last_error=True)
        ip = ctypes.WinDLL("iphlpapi", use_last_error=True)
        self.create_job = define(kernel, "CreateJobObjectW", [w.LPVOID, w.LPCWSTR], w.HANDLE)
        self.set_job = define(kernel, "SetInformationJobObject", [w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD])
        self.query_job = define(kernel, "QueryInformationJobObject",
                                [w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD)])
        self.create_process = define(kernel, "CreateProcessW", [
            w.LPCWSTR, w.LPWSTR, w.LPVOID, w.LPVOID, w.BOOL, w.DWORD, w.LPVOID,
            w.LPCWSTR, ctypes.POINTER(StartupInfo), ctypes.POINTER(ProcessInfo),
        ])
        self.assign = define(kernel, "AssignProcessToJobObject", [w.HANDLE, w.HANDLE])
        self.resume = define(kernel, "ResumeThread", [w.HANDLE], w.DWORD)
        self.open_process = define(kernel, "OpenProcess", [w.DWORD, w.BOOL, w.DWORD], w.HANDLE)
        self.wait_handle = define(kernel, "WaitForSingleObject", [w.HANDLE, w.DWORD], w.DWORD)
        self.process_image = define(kernel, "QueryFullProcessImageNameW", [w.HANDLE, w.DWORD, w.LPWSTR,
                                                                           ctypes.POINTER(w.DWORD)])
        self.terminate_process = define(kernel, "TerminateProcess", [w.HANDLE, w.UINT])
        self.terminate_job = define(kernel, "TerminateJobObject", [w.HANDLE, w.UINT])
        self.close = define(kernel, "CloseHandle", [w.HANDLE])
        self.callback = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
        self.enum_windows = define(user, "EnumWindows", [self.callback, w.LPARAM])
        self.visible = define(user, "IsWindowVisible", [w.HWND])
        self.minimized = define(user, "IsIconic", [w.HWND])
        self.get_window = define(user, "GetWindow", [w.HWND, w.UINT], w.HWND)
        self.window_class = define(user, "GetClassNameW", [w.HWND, w.LPWSTR, ctypes.c_int], ctypes.c_int)
        self.window_text = define(user, "GetWindowTextW", [w.HWND, w.LPWSTR, ctypes.c_int], ctypes.c_int)
        self.find_child = define(user, "FindWindowExW", [w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR], w.HWND)
        self.control_id = define(user, "GetDlgCtrlID", [w.HWND], ctypes.c_int)
        self.get_style = define(user, "GetWindowLongW", [w.HWND, ctypes.c_int], w.LONG)
        self.foreground = define(user, "GetForegroundWindow", [], w.HWND)
        self.map_key = define(user, "MapVirtualKeyW", [w.UINT, w.UINT], w.UINT)
        self.window_pid = define(user, "GetWindowThreadProcessId", [w.HWND, ctypes.POINTER(w.DWORD)], w.DWORD)
        self.rect = define(user, "GetWindowRect", [w.HWND, ctypes.POINTER(w.RECT)])
        self.monitor_from_window = define(user, "MonitorFromWindow", [w.HWND, w.DWORD], w.HANDLE)
        self.get_monitor_info = define(user, "GetMonitorInfoW", [w.HANDLE, ctypes.POINTER(MonitorInfo)])
        self.resize = define(user, "SetWindowPos", [w.HWND, w.HWND, ctypes.c_int, ctypes.c_int,
                                                   ctypes.c_int, ctypes.c_int, w.UINT])
        self.post = define(user, "PostMessageW", [w.HWND, w.UINT, w.WPARAM, w.LPARAM])
        self.send = define(user, "SendMessageTimeoutW", [w.HWND, w.UINT, w.WPARAM, w.LPARAM,
                                                        w.UINT, w.UINT, ctypes.POINTER(ctypes.c_size_t)], w.LPARAM)
        self.screen_metric = define(user, "GetSystemMetrics", [ctypes.c_int], ctypes.c_int)
        self.system_parameters = define(user, "SystemParametersInfoW", [w.UINT, w.UINT, w.LPVOID, w.UINT])
        self.tcp_table = define(ip, "GetExtendedTcpTable", [
            w.LPVOID, ctypes.POINTER(w.DWORD), w.BOOL, w.ULONG, ctypes.c_int, w.ULONG,
        ], w.DWORD)
        dpi = getattr(user, "SetProcessDpiAwarenessContext", None)
        if dpi:
            dpi.argtypes = [w.HANDLE]
            dpi.restype = w.BOOL
            dpi(ctypes.c_void_p(-4))  # PER_MONITOR_AWARE_V2

    def pid(self, hwnd):
        pid = w.DWORD()
        self.window_pid(hwnd, ctypes.byref(pid))
        return pid.value

    def windows(self, pids):
        result = []

        @self.callback
        def visit(hwnd, _):
            if self.pid(hwnd) in pids and self.visible(hwnd) and not self.get_window(hwnd, 4):
                bounds = self.bounds(hwnd)
                if bounds and bounds[2] > 300 and bounds[3] > 200 and not self.minimized(hwnd):
                    result.append(hwnd)
            return True

        if pids:
            self.enum_windows(visit, 0)
        return result

    def bounds(self, hwnd):
        rect = w.RECT()
        if self.rect(hwnd, ctypes.byref(rect)):
            return (rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top)
        return None

    def monitor_bounds(self, hwnd):
        monitor = self.monitor_from_window(hwnd, 2)  # MONITOR_DEFAULTTONEAREST
        info = MonitorInfo(size=ctypes.sizeof(MonitorInfo))
        if monitor and self.get_monitor_info(monitor, ctypes.byref(info)):
            rect = info.monitor
            return (rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top)
        return None

    def class_name(self, hwnd):
        name = ctypes.create_unicode_buffer(256)
        self.window_class(hwnd, name, len(name))
        return name.value

    def title(self, hwnd):
        title = ctypes.create_unicode_buffer(512)
        self.window_text(hwnd, title, len(title))
        return title.value

    def primary_work_area(self):
        rect = w.RECT()
        if self.system_parameters(0x0030, 0, ctypes.byref(rect), 0):  # SPI_GETWORKAREA
            return rect.left, rect.top, rect.right, rect.bottom
        return None

    def topmost(self, hwnd):
        return bool(self.get_style(hwnd, -20) & 0x00000008)  # GWL_EXSTYLE / WS_EX_TOPMOST

    def image_names(self, pids):
        names = {}
        for pid in pids:
            process = self.open_process(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
            if not process:
                continue
            try:
                address = ctypes.create_unicode_buffer(32768)
                size = w.DWORD(len(address))
                if self.process_image(process, 0, address, ctypes.byref(size)):
                    name = Path(address.value).name.lower()
                    names[name] = names.get(name, 0) + 1
            finally:
                self.close(process)
        return names

    def loopback_listener_owned(self, port, pids):
        size = w.DWORD()
        self.tcp_table(None, ctypes.byref(size), False, socket.AF_INET, 3, 0)
        if not size.value:
            return False
        data = ctypes.create_string_buffer(size.value)
        if self.tcp_table(data, ctypes.byref(size), False, socket.AF_INET, 3, 0):
            return False
        values = ctypes.cast(data, ctypes.POINTER(w.DWORD))
        for index in range(values[0]):
            base = 1 + index * 6
            state, address, local_port, _, _, pid = values[base:base + 6]
            if state == 2 and socket.ntohs(local_port & 0xFFFF) == port:
                return address == int.from_bytes(socket.inet_aton("127.0.0.1"), "little") and pid in pids
        return False


@dataclass(frozen=True)
class JobCpuSample:
    at: float
    total_seconds: float

    def percent_since(self, previous: JobCpuSample, logical_cpus: int) -> float | None:
        elapsed = self.at - previous.at
        if elapsed <= 0:
            return None
        return (self.total_seconds - previous.total_seconds) * 100 / (elapsed * logical_cpus)


class Job:
    def __init__(self, api: Windows, argv: list[str], env: dict[str, str] | None = None, *, desktop=None):
        self.api = api
        self.handle = api.create_job(None, None)
        if not self.handle:
            raise ctypes.WinError(ctypes.get_last_error())
        self.process = ProcessInfo()
        assigned = False
        try:
            limits = ExtendedLimits()
            limits.basic.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if not api.set_job(self.handle, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
                raise ctypes.WinError(ctypes.get_last_error())
            startup = StartupInfo()
            startup.cb = ctypes.sizeof(startup)
            startup.desktop = desktop
            command = ctypes.create_unicode_buffer(subprocess.list2cmdline(argv))
            environment = None
            flags = 0x4  # CREATE_SUSPENDED, before any children or profile access
            if env is not None:
                block = "\0".join(f"{key}={value}" for key, value in sorted(env.items(), key=lambda pair: pair[0].upper()))
                environment = ctypes.create_unicode_buffer(block + "\0\0")
                flags |= 0x400  # CREATE_UNICODE_ENVIRONMENT
            self.started = time.perf_counter()
            if not api.create_process(argv[0], command, None, None, False, flags,
                                      environment, str(Path(argv[0]).parent), ctypes.byref(startup),
                                      ctypes.byref(self.process)):
                raise ctypes.WinError(ctypes.get_last_error())
            if not api.assign(self.handle, self.process.process):
                raise ctypes.WinError(ctypes.get_last_error())
            assigned = True
            if api.resume(self.process.thread) == 0xFFFFFFFF:
                raise ctypes.WinError(ctypes.get_last_error())
        except BaseException:
            if self.process.process and not assigned:
                api.terminate_process(self.process.process, 1)
            self.close()
            raise
        finally:
            if self.process.thread:
                api.close(self.process.thread)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def pids(self):
        capacity = 64
        while capacity <= 16384:
            buffer = ctypes.create_string_buffer(8 + capacity * ctypes.sizeof(ctypes.c_size_t))
            if self.api.query_job(self.handle, 3, buffer, len(buffer), None):
                count = ctypes.cast(buffer, ctypes.POINTER(w.DWORD))[1]
                ids = ctypes.cast(ctypes.byref(buffer, 8), ctypes.POINTER(ctypes.c_size_t))
                return sorted(ids[:count])
            error = ctypes.get_last_error()
            if error != 234:  # ERROR_MORE_DATA
                raise ctypes.WinError(error)
            capacity *= 2
        raise RuntimeError("Job Object PID list exceeded its safety limit")

    def cpu_seconds(self) -> float:
        """Return cumulative job CPU for standalone media and site diagnostics."""
        return self.cpu_sample().total_seconds

    def cpu_sample(self) -> JobCpuSample:
        accounting = JobAccounting()
        before = time.perf_counter()
        if not self.api.query_job(self.handle, 1, ctypes.byref(accounting), ctypes.sizeof(accounting), None):
            raise ctypes.WinError(ctypes.get_last_error())
        after = time.perf_counter()
        return JobCpuSample((before + after) / 2, (accounting.total_user + accounting.total_kernel) / 10_000_000)

    def browser_windows(self, browser, pids):
        window_class = {
            "Astra": "AstraBrowserFrame", "Firefox": "MozillaWindowClass",
        }.get(browser, "Chrome_WidgetWin_1")
        return [hwnd for hwnd in self.api.windows(pids) if self.api.class_name(hwnd) == window_class]

    def main_window(self, browser):
        matching = self.browser_windows(browser, self.pids())
        return max(matching, key=lambda hwnd: math.prod(self.api.bounds(hwnd)[2:]), default=None)

    def post_owned(self, hwnd, msg, wparam=0, lparam=0):
        if self.api.pid(hwnd) in self.pids():
            return self.api.post(hwnd, msg, wparam, lparam)
        return False

    def owned_title(self, hwnd):
        pid = self.api.pid(hwnd)
        if pid not in self.pids():
            return ""
        title = self.api.title(hwnd)
        return title if self.api.pid(hwnd) == pid else ""

    def key(self, hwnd, key, modifiers=()):
        for value, down in [*((modifier, True) for modifier in modifiers), (key, True), (key, False),
                            *((modifier, False) for modifier in reversed(modifiers))]:
            scan = self.api.map_key(value, 4)  # MAPVK_VK_TO_VSC_EX
            extra = 1 | ((scan & 0xFF) << 16) | ((1 << 24) if scan >> 8 else 0)
            if not down:
                extra |= 3 << 30
            if not self.post_owned(hwnd, 0x100 if down else 0x101, value, ctypes.c_int32(extra).value):
                raise Unsupported("A benchmark-owned frame rejected a posted shortcut")

    def astra_address(self, hwnd):
        address = self.api.find_child(hwnd, None, "Edit", None)
        if (not address or self.api.control_id(address) != 100
                or self.api.pid(hwnd) != self.api.pid(address) or self.api.pid(address) not in self.pids()):
            raise Unsupported("The Astra address control could not be verified inside the job")
        return address

    def astra_navigate(self, hwnd, url):
        address = self.astra_address(hwnd)
        result = ctypes.c_size_t()
        value = ctypes.create_unicode_buffer(url)
        # WM_SETTEXT is marshalled by Windows. No user clipboard or global key state is involved.
        if not self.api.send(address, 0x0C, 0, ctypes.addressof(value), 0x23, 750, ctypes.byref(result)) or not result.value:
            raise Unsupported("The owned Astra address control did not accept the test URL")
        self.key(address, 0x0D)

    def graceful_exit(self, browser, seconds=8):
        if not self.pids():
            return False
        hwnd = self.main_window(browser)
        if hwnd is None or not self.post_owned(hwnd, 0x10):  # WM_CLOSE
            return False
        return wait_for(lambda: not self.pids(), seconds) is not None

    def close(self):
        if self.handle:
            handles = []
            try:
                # Hold exact process handles across termination so final handle cleanup
                # finishes before deleting profile databases and cache journals.
                handles = [self.api.open_process(0x100000, False, pid) for pid in self.pids()]
            finally:
                self.api.terminate_job(self.handle, 1)
                try:
                    deadline = time.perf_counter() + 5
                    for process in [self.process.process, *handles]:
                        if process:
                            self.api.wait_handle(process, max(0, int((deadline - time.perf_counter()) * 1000)))
                    wait_for(lambda: not self.pids(), max(0, deadline - time.perf_counter()))
                finally:
                    for process in handles:
                        if process:
                            self.api.close(process)
                    self.api.close(self.handle)
                    self.handle = None
                    if self.process.process:
                        self.api.close(self.process.process)
                        self.process.process = None


def wait_for(poll, seconds, interval=0.05):
    deadline = time.perf_counter() + max(0, seconds)
    while True:
        result = poll()
        if result:
            return result
        remaining = deadline - time.perf_counter()
        if remaining <= 0:
            return None
        time.sleep(min(interval, remaining))


def browser_command(browser, profile, urls, mode, debug_port=None):
    executable = str(browser.path)
    width, height = WINDOW_SIZE
    if browser.name == "Astra":
        args = [executable, "--data-dir", str(profile), "--no-first-run", "--size", f"{width}x{height}"]
        if mode != "restore":
            args.append("--no-restore")
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        if debug_port:
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = f"--remote-debugging-port={debug_port}"
        return [*args, *(url for url in urls if url != "about:blank")], env
    if browser.name == "Firefox":
        prefs = {
            "browser.shell.checkDefaultBrowser": False,
            "browser.startup.homepage_override.mstone": "ignore",
            "browser.aboutwelcome.enabled": False,
            "browser.newtabpage.enabled": False,
            "browser.startup.page": 3 if mode == "restore" else 0,
            "browser.sessionstore.resume_from_crash": False,
        }
        (profile / "user.js").write_text("\n".join(
            f"user_pref({json.dumps(key)}, {json.dumps(value)});" for key, value in prefs.items()
        ), encoding="utf-8")
        args = [executable, "-no-remote", "-profile", str(profile), "-width", str(width), "-height", str(height)]
        if debug_port:
            args += ["--remote-debugging-port", str(debug_port)]
        for index, url in enumerate(urls):
            args += ["-new-window" if index == 0 else "-new-tab", url]
        return args, None
    args = [executable, f"--user-data-dir={profile}", "--disable-extensions", "--no-first-run",
            "--no-default-browser-check", f"--window-size={width},{height}"]
    if debug_port:
        args.append(f"--remote-debugging-port={debug_port}")
    if mode == "restore":
        args.append("--restore-last-session")
    elif urls:
        args.append("--new-window")
    return [*args, *urls], None


FIXTURE_SCRIPTS = """
const route = location.pathname + '/event';
function event(type, values = {}) {
  navigator.sendBeacon(route, JSON.stringify({type, ...values}));
}
function visible() {
  if (!document.hidden) requestAnimationFrame(() => event('frame'));
}
addEventListener('load', () => setTimeout(() => {
  const navigation = performance.getEntriesByType?.('navigation')[0];
  event('loaded', {
    load_ms: navigation?.loadEventEnd ?? null,
    payload_bytes: window.benchmarkPayload?.byteLength
  });
  visible();
}, 0));
document.addEventListener('visibilitychange', visible);
if (location.pathname.includes('/active-')) {
  let direction = 1;
  let lastReport = -Infinity;
  setInterval(() => {
    if (document.hidden) return;
    if (scrollY > 1800) direction = -1;
    if (scrollY < 40) direction = 1;
    const before = scrollY;
    scrollBy(0, 60 * direction);
    if (scrollY !== before && performance.now() - lastReport >= 1000) {
      event('scroll');
      lastReport = performance.now();
    }
  }, 250);
}
if (location.pathname.includes('/heavy-')) {
  const cells = new Uint8Array(__HEAVY_FIXTURE_BYTES__);
  for (let i = 0; i < cells.length; i += 4096) cells[i] = i / 4096 % 255 + 1;
  window.benchmarkPayload = cells;
}
""".replace("__HEAVY_FIXTURE_BYTES__", str(HEAVY_FIXTURE_BYTES))


def search_results_html():
    results = (
        ("Browser benchmark methodology", "Benchmarks › Methodology",
         "Compare browser performance using identical workloads, display settings, and observation windows."),
        ("Browser memory counters", "Windows diagnostics › Memory",
         "Investigate browser performance with private working set, private commit, and process-tree samples."),
        ("Browser CPU sampling", "Windows diagnostics › CPU",
         "Measure browser performance across renderer, GPU, and helper processes over fixed intervals."),
        ("Browser GPU metrics", "Windows diagnostics › Graphics",
         "Review browser performance alongside dedicated and shared memory and hardware decoder activity."),
        ("Browser startup measurements", "Benchmarks › Startup",
         "Compare browser performance during cold launches, warm launches, and disposable profile restores."),
        ("Browser tab activity", "Benchmarks › Tabs",
         "Sample browser performance while visible, hidden, and restored pages occupy the same window."),
    )
    items = "".join(f"<li><article><p>{source}</p><h2>{title}</h2><p>{snippet}</p></article></li>"
                    for title, source, snippet in results)
    return rf"""
<form id="query" role="search">
  <input type="search" aria-label="Search" value="Browser performance">
  <button type="submit">Search</button>
</form>
<p id="result-count" role="status">{len(results)} results</p>
<ol id="results">{items}</ol>
<script>
const query = document.getElementById('query');
const results = Array.from(document.querySelectorAll('#results > li'));
query.addEventListener('submit', (event) => {{
  event.preventDefault();
  const terms = query.querySelector('input').value.toLowerCase().trim().split(/\s+/);
  let count = 0;
  for (const item of results) {{
    const text = item.textContent.toLowerCase();
    item.hidden = !terms.every((term) => text.includes(term));
    if (!item.hidden) count++;
  }}
  document.getElementById('result-count').textContent = `${{count}} ${{count === 1 ? 'result' : 'results'}}`;
}});
</script>"""


def fixture_html(kind, index):
    theme = kind.removeprefix("active-")
    if theme == "blank":
        return f"<!doctype html><html><meta charset=utf-8><title>Blank</title><script>{FIXTURE_SCRIPTS}</script>".encode("utf-8")
    if theme == "search":
        rows = "<form><input aria-label='Search' value='Windows browser performance' readonly></form>"
    elif theme == "search-results":
        rows = search_results_html()
    else:
        subtitle = {"feed": "Thread replies", "docs": "Release notes", "store": "Specifications",
                    "news": "Local headlines", "heavy": "Project details"}.get(theme, "Articles")
        rows = "".join(f"<article><h2>{subtitle} {i + 1}</h2><p>{'Example content for a controlled browser workload. ' * 4}</p></article>"
                       for i in range(40))
    html = f"""<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Browser benchmark {theme.replace('-', ' ')} {index}</title>
<style>body {{font: 16px system-ui; max-width: 840px; margin: 40px auto; padding: 0 20px;}}
article {{padding: 10px 20px; border: 1px solid #bbb; margin: 12px 0;}}
input {{width: 85%; padding: 12px;}}</style>
<main><h1>Browser benchmark {theme}</h1>{rows}</main>
<script>{FIXTURE_SCRIPTS}</script></html>"""
    return html.encode("utf-8")


class Fixtures:
    def __init__(self):
        self.lock = threading.Lock()
        self.routes = {}
        self.events = []
        fixtures = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.0"

            def log_message(self, *_):
                return

            def do_GET(self):
                with fixtures.lock:
                    content = fixtures.routes.get(urlsplit(self.path).path)
                if content is None:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(content)))
                self.send_header("Cache-Control", "public, max-age=86400")
                self.end_headers()
                try:
                    self.wfile.write(content)
                except (BrokenPipeError, ConnectionResetError):
                    pass  # An owned browser navigated or closed before reading the page.

            def do_POST(self):
                route = self.path.removesuffix("/event")
                with fixtures.lock:
                    allowed = self.path == route + "/event" and route in fixtures.routes
                try:
                    length = int(self.headers.get("Content-Length", "0"))
                    if not allowed or not 0 < length <= 1024:
                        self.send_error(400)
                        return
                    data = json.loads(self.rfile.read(length))
                    if isinstance(data, dict) and data.get("type") in {"loaded", "frame", "scroll"}:
                        with fixtures.lock:
                            fixtures.events.append((time.perf_counter(), route, data))
                except (ValueError, ConnectionResetError):
                    self.send_error(400)
                    return
                self.send_response(204)
                self.end_headers()

        class Server(ThreadingHTTPServer):
            request_queue_size = 128

        self.http = Server(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.http.serve_forever, name="benchmark-fixtures", daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.http.shutdown()
        self.http.server_close()
        self.thread.join()

    def add(self, key, index, kind):
        route = f"/{key}/{kind}-{index}"
        with self.lock:
            self.routes[route] = fixture_html(kind, index)
        return f"http://127.0.0.1:{self.http.server_port}{route}"

    def is_fixture(self, url):
        return url.startswith(f"http://127.0.0.1:{self.http.server_port}/")

    def matching(self, urls, start, event="loaded", *, first=False, end=math.inf):
        paths = {urlsplit(url).path for url in urls if self.is_fixture(url)}
        with self.lock:
            events = reversed(self.events) if first else self.events
            return {path: (at, data) for at, path, data in events
                    if path in paths and start <= at <= end and data["type"] == event}

    def scroll_coverage(self, urls, started, finished):
        paths = {urlsplit(url).path for url in urls if self.is_fixture(url)}
        scroll_times = {}
        with self.lock:
            for at, path, data in self.events:
                if path in paths and started <= at <= finished and data["type"] == "scroll":
                    scroll_times.setdefault(path, []).append(at)
        coverage = {}
        for path, times in scroll_times.items():
            boundaries = [started, *times, finished]
            coverage[fixture_label(path)] = {
                "beacons": len(times),
                "max_gap_seconds": max(after - before for before, after in zip(boundaries, boundaries[1:])),
            }
        return coverage

    def first_frame_at(self, url, start):
        if not self.is_fixture(url):
            return None
        target = urlsplit(url).path
        with self.lock:
            # Receipt timestamps are appended in order under this lock.
            return next((at for at, path, data in self.events
                         if at >= start and path == target and data["type"] == "frame"), None)

    def forget(self, key):
        prefix = f"/{key}/"
        with self.lock:
            self.routes = {path: html for path, html in self.routes.items() if not path.startswith(prefix)}
            self.events = [event for event in self.events if not event[1].startswith(prefix)]


class Protocol:
    def __init__(self, job, browser, port, timeout):
        try:
            from websockets.sync.client import connect
        except ImportError as error:
            raise Unsupported("This workload needs the optional Python websockets package") from error
        self.job = job
        self.port = port
        self.firefox = browser == "Firefox"
        self.astra = browser == "Astra"
        self.request = 0
        self.sessions = {}
        self.wire = None
        if not wait_for(self.is_owned, timeout, 0.1):
            raise Unsupported("No benchmark-owned IPv4 loopback debugging endpoint appeared")
        if self.firefox:
            endpoint = f"ws://127.0.0.1:{port}/session"
        else:
            endpoint = self.json("/json/version").get("webSocketDebuggerUrl")
            if not endpoint:
                raise Unsupported("Browser debugging endpoint doesn't expose a browser target")
        self.wire = self.connect_owned(endpoint, connect)
        try:
            if self.firefox:
                self.rpc("session.new", {"capabilities": {}})
        except BaseException:
            self.close()
            raise

    def is_owned(self):
        return self.job.api.loopback_listener_owned(self.port, self.job.pids())

    def json(self, route):
        if not self.is_owned():
            raise Unsupported("Debugging listener ownership changed")
        with HTTP.open(f"http://127.0.0.1:{self.port}{route}", timeout=2) as response:
            if response.geturl() != f"http://127.0.0.1:{self.port}{route}":
                raise Unsupported("Debugging endpoint attempted to redirect")
            return json.load(response)

    def connect_owned(self, endpoint, connect):
        parsed = urlsplit(endpoint)
        if (parsed.scheme != "ws" or parsed.hostname != "127.0.0.1" or parsed.port != self.port
                or not self.is_owned()):
            raise Unsupported("Refused to connect outside the owned loopback endpoint")
        wire = connect(endpoint, proxy=None, open_timeout=3, close_timeout=1)
        if not self.is_owned():
            wire.close()
            raise Unsupported("Debugging listener ownership changed during connection")
        return wire

    def close(self):
        if self.wire is not None:
            self.wire.close()
            self.wire = None

    def rpc(self, method, params=None, session=None):
        self.request += 1
        message = {"id": self.request, "method": method}
        if params is not None:
            message["params"] = params
        if session is not None:
            message["sessionId"] = session
        self.wire.send(json.dumps(message))
        deadline = time.perf_counter() + 4
        while time.perf_counter() < deadline:
            response = json.loads(self.wire.recv(timeout=max(0, deadline - time.perf_counter())))
            if response.get("id") != self.request:
                continue
            if "error" in response:
                detail = response["error"] if isinstance(response["error"], str) else response["error"].get("message", "error")
                if self.firefox:
                    detail += ": " + response.get("message", "")
                raise Unsupported(f"{method}: {detail}")
            return response.get("result", {})
        raise TimeoutError(f"{method} timed out")

    def tabs(self):
        if self.firefox:
            info = self.rpc("browsingContext.getTree", {"maxDepth": 0})["contexts"]
            return {tab["context"]: tab["url"] for tab in info}
        info = self.rpc("Target.getTargets")["targetInfos"]
        return {tab["targetId"]: tab["url"] for tab in info if tab["type"] == "page"}

    def evaluate(self, tab, expression, *, user_gesture=True):
        if self.firefox:
            result = self.rpc("script.evaluate", {
                "expression": expression, "target": {"context": tab}, "awaitPromise": True,
            })
            return json.loads(result["result"]["value"]) if result["type"] == "success" else None
        if tab not in self.sessions:
            self.sessions[tab] = self.rpc("Target.attachToTarget", {"targetId": tab, "flatten": True})["sessionId"]
        result = self.rpc("Runtime.evaluate", {
            "expression": expression, "returnByValue": True, "awaitPromise": True, "userGesture": user_gesture,
        }, self.sessions[tab])
        if not result.get("exceptionDetails") and result.get("result", {}).get("type") == "string":
            return json.loads(result["result"]["value"])
        return None

    def activate(self, tab):
        if self.firefox:
            self.rpc("browsingContext.activate", {"context": tab})
        else:
            self.rpc("Target.activateTarget", {"targetId": tab})

    def open_tab(self, url):
        if self.firefox:
            tab = self.rpc("browsingContext.create", {"type": "tab"})["context"]
            self.rpc("browsingContext.navigate", {"context": tab, "url": url, "wait": "interactive"})
            return tab
        return self.rpc("Target.createTarget", {"url": url})["targetId"]

    def close_tab(self, tab):
        if self.firefox:
            self.rpc("browsingContext.close", {"context": tab})
        else:
            self.rpc("Target.closeTarget", {"targetId": tab})
        self.sessions.pop(tab, None)

    def fullscreen(self, target, enabled):
        if self.firefox:
            self.rpc("browser.setClientWindowState", {
                "clientWindow": self.rpc("browser.getClientWindows")["clientWindows"][0]["clientWindow"],
                "state": "fullscreen" if enabled else "normal",
            })
        else:
            window = self.rpc("Browser.getWindowForTarget", {"targetId": target})["windowId"]
            self.rpc("Browser.setWindowBounds", {"windowId": window, "bounds": {
                "windowState": "fullscreen" if enabled else "normal",
            }})


def debug_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


VIDEO_STATE_EXPRESSION = """((expectedUrl) => {
  if (expectedUrl && location.href !== expectedUrl) return null;
  const videos = [...document.querySelectorAll('video')];
  const candidates = expectedUrl ? videos.filter(video => {
    const bounds = video.getBoundingClientRect();
    return !video.ended && bounds.width > 0 && bounds.height > 0 &&
           getComputedStyle(video).visibility === 'visible';
  }) : videos;
  const video = candidates.sort((a, b) => b.videoWidth * b.videoHeight - a.videoWidth * a.videoHeight)[0];
  if (!video) return null;
  if (!expectedUrl && video.paused && !video.ended) video.play().catch(() => {});
  const key = '__astraBenchmarkTelemetry';
  if (!video[key]) {
    const history = video[key] = [];
    if (video.requestVideoFrameCallback) {
      const frame = (time, info) => {
        history.push([info.expectedDisplayTime, info.presentedFrames]);
        if (history.length > 240) history.shift();
        if (video.isConnected) video.requestVideoFrameCallback(frame);
      };
      video.requestVideoFrameCallback(frame);
    }
  }
  if (expectedUrl && video[key].source !== video.currentSrc) {
    video[key].source = video.currentSrc;
    video[key].playerId = video.currentSrc ? crypto.randomUUID() : null;
    video[key].length = 0;
  }
  const time = video.currentTime;
  let bufferAhead = null;
  let waitingForData = null;
  if (!video.paused && !video.ended && !video.seeking) {
    waitingForData = video.readyState < video.HAVE_FUTURE_DATA;
    if (Number.isFinite(time)) {
      const ranges = video.buffered;
      bufferAhead = 0;
      for (let i = 0; i < ranges.length; i++) {
        if (ranges.start(i) > time) break;
        const end = ranges.end(i);
        if (time <= end) {
          bufferAhead = end - time;
          break;
        }
      }
    }
  }
  const quality = video.getVideoPlaybackQuality?.();
  return {width: video.videoWidth, height: video.videoHeight, live: video.duration === Infinity,
          paused: video.paused, time, frames: quality?.totalVideoFrames,
          dropped: quality?.droppedVideoFrames, history: video[key].splice(0), bufferAhead, waitingForData,
          ...(expectedUrl ? {playerId: video[key].playerId, seeking: video.seeking,
                             pageVisible: document.visibilityState === 'visible'} : {})};
})"""
VIDEO_SCRIPT = f"JSON.stringify({VIDEO_STATE_EXPRESSION}(null))"


def matching_targets(protocol, urls):
    by_url = {url: tab for tab, url in protocol.tabs().items()}
    return {url: by_url[url] for url in urls if url in by_url}


def video_state(protocol, targets, *, observe_only=False):
    if observe_only:
        return {
            url: protocol.evaluate(tab, f"JSON.stringify({VIDEO_STATE_EXPRESSION}({json.dumps(url)}))",
                                   user_gesture=False)
            for url, tab in targets.items()
        }
    return {url: protocol.evaluate(tab, VIDEO_SCRIPT) for url, tab in targets.items()}


def kick_playback_interval(before, after, resolution):
    """Return advancing live media seconds and non-dropped frames from one player."""
    for state in (before, after):
        if (not state or state.get("paused") is not False or state.get("seeking") is not False
                or not state.get("pageVisible") or not state.get("live") or not state.get("playerId")
                or (state.get("width"), state.get("height")) != resolution):
            return None
        if any(state.get(field) is None for field in ("time", "frames", "dropped")):
            return None
    if before["playerId"] != after["playerId"]:
        return None
    seconds = after["time"] - before["time"]
    frames = after["frames"] - before["frames"]
    dropped = after["dropped"] - before["dropped"]
    if seconds > 0 and 0 <= dropped < frames:
        return seconds, frames - dropped
    return None


def simultaneous_streams_advanced(previous, current, urls):
    """Check both live players across the same two measurement samples."""
    if len(urls) < 2:
        return False
    for url in urls:
        before, after = previous.get(url), current.get(url)
        if not before or not after:
            return False
        if any(state["paused"] or not state["live"] for state in (before, after)):
            return False
        if any(state.get(field) is None for state in (before, after) for field in ("time", "frames", "dropped")):
            return False
        frame_delta = after["frames"] - before["frames"]
        dropped_delta = after["dropped"] - before["dropped"]
        if after["time"] <= before["time"] or not 0 <= dropped_delta < frame_delta:
            return False
    return True


def video_sample(states, initial):
    established = {key: state for key, state in states.items()
                   if state and not state["paused"] and state["width"] and state["height"]}
    if not established:
        return {}
    dropped = []
    pacing = []
    rates = []
    for key, state in established.items():
        before = initial.get(key) or {}
        if state.get("dropped") is not None and before.get("dropped") is not None:
            delta = state["dropped"] - before["dropped"]
            if delta >= 0:
                dropped.append(delta)
        history = state.get("history", [])
        if len(history) <= MIN_VIDEO_FRAME_INTERVALS:
            continue
        gaps = [(b[0] - a[0], b[1] - a[1]) for a, b in zip(history, history[1:])]
        if any(elapsed < 0 or frames <= 0 for elapsed, frames in gaps):
            continue
        elapsed_ms = history[-1][0] - history[0][0]
        if elapsed_ms <= 0:
            continue
        rates.append((history[-1][1] - history[0][1]) * 1000 / elapsed_ms)
        # A callback can miss intervening presentations. Their timestamps are unknown.
        observed_intervals = [elapsed for elapsed, frames in gaps if frames == 1]
        if len(observed_intervals) >= MIN_VIDEO_FRAME_INTERVALS:
            observed_intervals.sort()
            pacing.append(observed_intervals[math.ceil(len(observed_intervals) * 0.95) - 1])
    buffered = [state.get("bufferAhead") for state in established.values()]
    waiting = [state.get("waitingForData") for state in established.values()]
    complete = len(established) == len(states)
    return {
        "video_buffer_ahead_seconds": min(buffered) if complete and None not in buffered else None,
        "video_waiting_for_data_tabs": sum(waiting) if complete and None not in waiting else None,
        "dropped_video_frames": sum(dropped) if len(dropped) == len(states) else None,
        "video_frame_interval_p95_ms": max(pacing) if len(pacing) == len(states) else None,
        "video_width_px": min(state["width"] for state in established.values()),
        "video_height_px": min(state["height"] for state in established.values()),
        "presented_video_fps": min(rates) if len(rates) == len(states) else None,
    }


def timestamp():
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds")


def workload_processes():
    watched = {
        "astra.exe", "blender.exe", "brave.exe", "cargo.exe", "chrome.exe", "cl.exe",
        "code.exe", "codex.exe", "discord.exe", "ffmpeg.exe", "firefox.exe", "link.exe",
        "msbuild.exe", "msedge.exe", "msedgewebview2.exe", "musebench.exe", "node.exe",
        "obs64.exe", "python.exe", "rustc.exe", "unrealeditor.exe", "vctip.exe",
    }
    try:
        result = subprocess.run(["tasklist.exe", "/FO", "CSV", "/NH"], capture_output=True,
                                encoding="utf-8", errors="replace", timeout=8, check=True,
                                creationflags=subprocess.CREATE_NO_WINDOW)
    except (OSError, subprocess.SubprocessError):
        return None
    result_counts = {}
    for row in csv.reader(result.stdout.splitlines()):
        if len(row) < 2 or row[0].lower() not in watched or row[1] == str(os.getpid()):
            continue
        name = row[0].lower()
        result_counts[name] = result_counts.get(name, 0) + 1
    return result_counts


def host_details(api):
    host = {"os": platform.platform(), "machine": platform.machine(),
            "logical_cpus": os.cpu_count(), "primary_monitor_pixels": [api.screen_metric(0), api.screen_metric(1)],
            "monitor_count": api.screen_metric(80), "python": platform.python_version()}
    command = (
        "$ErrorActionPreference='Stop'; "
        "$cpu=@(Get-CimInstance Win32_Processor | Select-Object -ExpandProperty Name); "
        "$gpu=@(Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion); "
        "$ram=(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory; "
        "[PSCustomObject]@{cpu=$cpu;gpu=$gpu;ram_bytes=$ram} | ConvertTo-Json -Compress -Depth 4"
    )
    try:
        result = subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
                                capture_output=True, text=True, timeout=15, check=True,
                                creationflags=subprocess.CREATE_NO_WINDOW)
        host.update(json.loads(result.stdout))
    except (OSError, ValueError, subprocess.SubprocessError):
        host["hardware_query"] = "unavailable"
    return host


def fixture_urls(args, fixtures, scenario, key):
    if scenario.name == "empty":
        urls = [fixtures.add(key, 0, "blank")]
    elif scenario.action == "social":
        if len(args.social_url) != 5:
            raise Unsupported("Supply five distinct --social-url public test pages for this workload")
        urls = list(args.social_url)
    elif scenario.name == "search":
        urls = [fixtures.add(key, 0, "search-results")]
    elif scenario.name in {"cold-start", "warm-start"}:
        urls = [fixtures.add(key, 0, "search")]
    elif scenario.action == "recover":
        urls = [fixtures.add(key, 0, "search")]
        urls.extend(fixtures.add(key, index, "heavy") for index in range(1, scenario.tabs))
    else:
        kinds = ("feed", "docs", "store", "news")
        prefix = "active-" if scenario.action == "browse" else ""
        urls = [fixtures.add(key, index, prefix + kinds[index % len(kinds)]) for index in range(scenario.tabs)]
    media = []
    for service in scenario.media:
        url = getattr(args, f"{service}_url")
        if not url:
            raise Unsupported(f"Supply an authorized --{service}-url for this workload")
        if scenario.name == "kick-live" and not re.fullmatch(r"https://(?:www\.)?kick\.com/[A-Za-z0-9_-]+/?", url):
            raise Unsupported("Supply a direct public HTTPS Kick channel URL without a query or fragment")
        media.append(url)
    if scenario.name == "live-plus-social" and media[0] in urls:
        raise Unsupported("The Twitch URL must be distinct from the five social URLs")
    return urls, media


def configure_view(job, browser, timeout, unoccluded=False):
    hwnd = wait_for(lambda: job.main_window(browser), timeout)
    if not hwnd:
        raise RuntimeError("No visible main window appeared in the benchmark job")
    startup_ms = (time.perf_counter() - job.started) * 1000
    if job.api.pid(hwnd) not in job.pids():
        raise RuntimeError("Main window disappeared during setup")
    width, height = WINDOW_SIZE
    if unoccluded:
        area = job.api.primary_work_area()
        if not area or area[2] - area[0] < width or area[3] - area[1] < height:
            raise Unsupported("The primary display work area does not fit the centered benchmark window")
        left, top, right, bottom = area
        x, y = left + (right - left - width) // 2, top + (bottom - top - height) // 2
        if not job.api.resize(hwnd, ctypes.c_void_p(-1), x, y, width, height, 0x210):
            raise Unsupported("Windows rejected topmost placement for the owned benchmark window")
        verified = wait_for(lambda: job.api.bounds(hwnd) == (x, y, width, height) and job.api.topmost(hwnd), 3)
    else:
        job.api.resize(hwnd, None, 0, 0, width, height, 0x16)  # NOMOVE | NOZORDER | NOACTIVATE
        verified = wait_for(lambda: (job.api.bounds(hwnd) or (0, 0, 0, 0))[2:] == WINDOW_SIZE, 3)
    return hwnd, startup_ms, bool(verified)


def observation(results, metric, value):
    if isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value):
        results.setdefault(metric, []).append(value)


def fixture_ready(fixtures, urls, started, timeout):
    if not urls:
        return {}
    return wait_for(lambda: (events if len(events := fixtures.matching(urls, started)) == len(urls) else None),
                    timeout, 0.1) or fixtures.matching(urls, started)


def record_fixture_page_loads(events, details, loaded):
    durations = []
    missing = []
    for path, (_, event) in loaded.items():
        value = event.get("load_ms")
        # A zero loadEventEnd means the navigation timing is still unavailable.
        if type(value) in (int, float) and 0 < value < math.inf:
            durations.append(value)
        else:
            missing.append(fixture_label(path))
    details["fixture_page_load_timing"] = {
        "loaded": len(loaded), "timed": len(durations), "missing": sorted(missing),
    }
    # Comparing only timed pages can silently change the page mix between browsers.
    if not missing and durations:
        events["page_load_ms"] = durations


def fixture_label(path):
    return path.rsplit("/", 1)[-1].removeprefix("active-")


def fixture_caption(url):
    name = fixture_label(urlsplit(url).path)
    if name.startswith("blank-"):
        return "Blank"
    return f"Browser benchmark {name.replace('-', ' ')}"


def title_fixture(job, hwnd, fixtures, urls):
    title = job.owned_title(hwnd)
    for url in urls:
        if fixtures.is_fixture(url):
            caption = fixture_caption(url)
            # Edge inserts an explicit count of other tabs ahead of the
            # profile and product caption. Keep the entire fixture name exact
            # so that feed 1 cannot be mistaken for feed 10.
            if title == caption or (title.startswith(caption) and re.match(
                    r"(?: and [1-9][0-9]* more pages?)? [—–-] ", title[len(caption):])):
                return url
    return None


def selected_fixture(job, hwnd, fixtures, urls, started, *, first_frame=False):
    url = title_fixture(job, hwnd, fixtures, urls)
    if not url:
        return FixtureSelection()
    frames = fixtures.matching([url], started, event="frame", first=first_frame)
    return FixtureSelection(url, next(iter(frames.values()))[0] if frames else None)


def get_targets(protocol, urls, timeout):
    if not urls:
        return {}
    return wait_for(lambda: (targets if len(targets := matching_targets(protocol, urls)) == len(urls) else None),
                    timeout, 0.15) or matching_targets(protocol, urls)


def user_duration(args, scenario):
    return args.seconds if args.seconds is not None else scenario.seconds


def needs_protocol(scenario):
    return bool(scenario.media or scenario.action in {"social", "churn", "recover", "fullscreen", "restore"}
                or scenario.name == "endurance")


def prepare_profile(api, browser, profile, fixtures, urls, timeout, restore, unoccluded):
    argv, env = browser_command(browser, profile, urls, "seed")
    with Job(api, argv, env) as job:
        hwnd, _, verified = configure_view(job, browser.name, timeout, unoccluded)
        if not verified:
            raise Unsupported("The seed window placement could not be verified")
        loaded = fixture_ready(fixtures, urls, job.started, timeout)
        if len(loaded) != len(urls):
            raise Unsupported(f"Seed launch verified {len(loaded)}/{len(urls)} fixture tabs")
        time.sleep(1)  # Let a successful load settle before requesting a profile flush.
        selection = wait_for(lambda: found if (found := selected_fixture(job, hwnd, fixtures, urls, job.started)).url
                             and (not restore or found.frame_at is not None) else None, timeout)
        if not selection:
            raise Unsupported("The seed launch did not verify the selected fixture's window title and required frame")
        if not job.graceful_exit(browser.name):
            raise Unsupported("Seed browser did not exit cleanly inside its benchmark job")
    seed_session = None
    if restore and browser.name == "Astra":
        seed_session = astra_session(profile, timeout)
        if seed_session.dirty or seed_session.urls != tuple(urls) or seed_session.active_url != selection.url:
            raise Unsupported("Astra's saved seed did not verify clean shutdown, ordered tabs, and the visible selection")
    return selection, seed_session


def astra_session(profile, timeout):
    database = profile / "profiles" / "Default" / "session.sqlite3"

    def read():
        if not database.is_file():
            return None
        try:
            with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=0.2)) as connection:
                connection.execute("BEGIN")
                running = connection.execute("SELECT dirty FROM run_state WHERE id = 1").fetchone()
                rows = connection.execute(
                    "SELECT kind, owner, position, payload FROM session_rows WHERE kind IN (3, 4) ORDER BY kind, owner, position"
                ).fetchall()
        except sqlite3.OperationalError as error:
            if any(message in str(error).lower() for message in ("busy", "locked", "no such table")):
                return None
            raise Unsupported("Astra's disposable session database could not be read") from error
        if not rows:
            return None
        windows = [(owner, position, payload) for kind, owner, position, payload in rows if kind == 3]
        tabs = [(owner, position, payload) for kind, owner, position, payload in rows if kind == 4]
        if (running not in {(0,), (1,)} or len(windows) != 1 or windows[0][:2] != (0, 0)
                or not tabs or any((owner, position) != (0, index) for index, (owner, position, _) in enumerate(tabs))):
            raise Unsupported("Astra's disposable session did not contain one window with a complete ordered tab list")
        try:
            header = json.loads(windows[0][2])
            tab_items = [json.loads(payload) for _, _, payload in tabs]
            session = AstraSession(bool(running[0]), header["id"], header["active"],
                                   tuple((tab["id"], tab["url"]) for tab in tab_items))
        except (TypeError, ValueError, KeyError) as error:
            raise Unsupported("Astra's disposable session contained invalid tab or window metadata") from error
        if session.active_url is None or len({tab_id for tab_id, _ in session.tabs}) != len(session.tabs):
            raise Unsupported("Astra's disposable session did not contain a unique selected tab")
        return session

    session = wait_for(read, timeout, 0.1)
    if session is None:
        raise Unsupported("Astra's disposable session database did not become readable")
    return session


def verify_protocol_inventory(protocol, expected_urls, timeout):
    expected = Counter(expected_urls)
    observed = Counter()

    def match():
        nonlocal observed
        observed = Counter(protocol.tabs().values())
        return observed == expected

    verified = bool(wait_for(match, timeout, 0.1))
    return verified, sum((observed & expected).values()), sum(observed.values())


def wait_astra_caption(job, hwnd, url, timeout=3):
    expected = fixture_caption(url)
    if not wait_for(lambda: job.owned_title(hwnd).startswith(expected + " —"), timeout):
        raise Unsupported("Astra did not select the expected benchmark tab")


def endurance_step(job, hwnd, fixtures, info, events):
    """Observe selection and frame separately. Never guess a latency from title alone."""
    urls = info["urls"]
    if len(urls) < 2 or not all(fixtures.is_fixture(url) for url in urls):
        raise Unsupported("Expected at least two controlled local pages")
    prior = title_fixture(job, hwnd, fixtures, urls)
    if not prior:
        raise Unsupported("Cannot verify the selected native fixture before a tab switch")
    target = urls[(urls.index(prior) + 1) % len(urls)]
    started = time.perf_counter()
    job.key(hwnd, 0x09, (0x11,))
    frame_at = wait_for(lambda: fixtures.first_frame_at(target, started), 2)
    selected = title_fixture(job, hwnd, fixtures, urls)
    entry = {"from": fixture_label(prior), "target": fixture_label(target),
             "selected": fixture_label(selected) if selected else None,
             "utc": timestamp(), "frame_ms": None}
    if selected == target:
        info["actions"] += 1
        if frame_at is not None:
            entry["frame_ms"] = 1000 * (frame_at - started)
            observation(events, "tab_switch_ms", entry["frame_ms"])
    # Keep a record for every attempt. A failed confirmation excludes this
    # trial from matched charts but does not stop later independent switches.
    attempts = info.setdefault("switches", [])
    attempts.append(entry)
    if len(attempts) == 1 or len(attempts) % 12 == 0 or entry["frame_ms"] is None:
        print(f"Endurance: {len(attempts)} attempts, {info['actions']} native selections, "
              f"{len(events.get('tab_switch_ms', []))} frame confirmations", flush=True)


def five_social_step(protocol, job, hwnd, info, cycle):
    urls = info["urls"]
    targets = info["tabs"]
    if targets.keys() != set(urls):
        raise Unsupported("All five exact social page targets are required before scrolling")
    if cycle == 0 and Counter(protocol.tabs().values()) != Counter(urls):
        raise Unsupported("The browser did not expose exactly the five requested social pages")
    index = (cycle + 1) % len(urls)
    url = urls[index]
    target = targets[url]
    number = index + 1
    if info["browser"] == "Astra":
        job.key(hwnd, ord("1") + index, (0x11,))
    else:
        protocol.activate(target)

    scroll = f"""JSON.stringify((() => {{
      const root = document.scrollingElement;
      if (document.hidden || document.readyState === 'loading' || !root || location.href !== {json.dumps(url)}) return false;
      const before = root.scrollTop;
      const down = root.scrollHeight - root.clientHeight - before >= 1;
      root.scrollBy({{top: down ? 300 : -300, behavior: 'instant'}});
      return root.scrollTop !== before;
    }})())"""
    if not wait_for(lambda: protocol.evaluate(target, scroll) is True, 2, 0.1):
        raise Unsupported(f"Social tab {number} did not verify visible document scrolling")
    covered = info.setdefault("scrolled_social_tabs", [])
    if number not in covered:
        covered.append(number)
    info["actions"] += 1


LIVE_SOCIAL_SCROLL = """((url) => {
    const root = document.scrollingElement;
    if (!root || document.visibilityState !== 'visible' || location.href !== url) return null;
    const before = window.scrollY;
    const down = before < root.scrollHeight - root.clientHeight - 1;
    window.scrollBy({top: down ? 300 : -300, behavior: 'instant'});
    return Math.abs(window.scrollY - before);
})"""


def select_live_social_tab(protocol, job, hwnd, info, index):
    url = info["urls"][index]
    target = info["tabs"].get(url)
    if target is None:
        raise Unsupported(f"Social page {index + 1} has no exact URL target")
    if info["browser"] == "Astra":
        # The disposable Astra window opens its positional arguments in order.
        job.key(hwnd, ord("1") + index, (0x11,))
    else:
        protocol.activate(target)
    expected = json.dumps(url)
    visible = f"JSON.stringify(document.visibilityState === 'visible' && location.href === {expected})"
    if not wait_for(lambda: protocol.evaluate(target, visible), 1, 0.1):
        raise Unsupported(f"Social page {index + 1} did not become visible at its exact URL")
    return target


def live_social_step(protocol, job, hwnd, info, cycle):
    urls = info["urls"]
    index = (cycle + 1) % len(urls)
    target = select_live_social_tab(protocol, job, hwnd, info, index)
    expression = f"JSON.stringify({LIVE_SOCIAL_SCROLL}({json.dumps(urls[index])}))"
    distance = protocol.evaluate(target, expression)
    if distance is None or distance < 1:
        raise Unsupported(f"Social page {index + 1} did not scroll in its visible document")
    info.setdefault("social_scroll_steps", []).append({"page": index + 1, "pixels": distance})
    info["actions"] += 1


def active_action(scenario, protocol, job, hwnd, fixtures, info, events, cycle):
    if scenario.name == "five-social":
        return five_social_step(protocol, job, hwnd, info, cycle)
    if scenario.name == "endurance" and info["browser"] == "Astra":
        return endurance_step(job, hwnd, fixtures, info, events)
    if scenario.name == "live-plus-social":
        return live_social_step(protocol, job, hwnd, info, cycle)
    action = scenario.action
    targets = info["tabs"]
    if action == "churn":
        url = fixtures.add(info["key"], 200 + cycle, "feed")
        original_url = info["urls"][0]
        started = time.perf_counter()
        if info["browser"] == "Astra":
            wait_astra_caption(job, hwnd, original_url)
            job.key(hwnd, ord("T"), (0x11,))
            if not wait_for(lambda: job.owned_title(hwnd).startswith("New tab —"), 2):
                raise Unsupported("Astra did not open a native new tab")
            job.astra_navigate(hwnd, url)
            if not fixture_ready(fixtures, [url], started, 5):
                raise Unsupported("Astra's new tab did not report a fixture load")
            wait_astra_caption(job, hwnd, url)
            job.key(hwnd, ord("W"), (0x11,))
            wait_astra_caption(job, hwnd, original_url)
        else:
            original_tab = targets.get(original_url)
            if original_tab is None:
                raise Unsupported("Automation did not identify the original churn tab")
            tab = protocol.open_tab(url)
            if tab == original_tab:
                raise Unsupported("Opening a churn tab returned the original tab")
            try:
                if not fixture_ready(fixtures, [url], started, 5):
                    raise Unsupported("New churn tab did not report a fixture load")
                if protocol.tabs().get(tab) != url:
                    raise Unsupported("The new churn target did not contain the loaded fixture")
            finally:
                protocol.close_tab(tab)

            def closed_and_restored():
                current_tabs = protocol.tabs()
                return tab not in current_tabs and current_tabs.get(original_tab) == original_url

            if not wait_for(closed_and_restored, 2, 0.1):
                raise Unsupported("The churn target did not disappear with the original tab preserved")
        info["actions"] += 1
    elif action == "recover" and not info["actions"]:
        if cycle >= 4:
            if info["browser"] == "Astra":
                job.key(hwnd, 0x09, (0x11,))
                for url in info["urls"][1:]:
                    wait_astra_caption(job, hwnd, url)
                    job.key(hwnd, ord("W"), (0x11,))
                wait_astra_caption(job, hwnd, info["urls"][0])
            else:
                heavy_targets = [target for url, target in targets.items() if "/heavy-" in url]
                if len(heavy_targets) != scenario.tabs - 1:
                    raise Unsupported("Not all heavy tabs were available to close")
                for target in heavy_targets:
                    protocol.close_tab(target)
            info["actions"] = 1
    elif action == "fullscreen":
        entering = cycle % 2 == 0
        windowed = info["window_bounds"]
        fullscreen = info["fullscreen_monitor_bounds"]
        before, expected = (windowed, fullscreen) if entering else (fullscreen, windowed)
        if job.api.bounds(hwnd) != before:
            missing = "original window bounds" if entering else "fullscreen monitor bounds"
            raise Unsupported(f"Owned frame was outside its expected {missing} before the transition")
        started = time.perf_counter()
        if info["browser"] == "Astra":
            job.key(hwnd, 0x7A)  # F11
        else:
            protocol.fullscreen(next(iter(targets.values())), entering)
        if not wait_for(lambda: job.api.bounds(hwnd) == expected, 2):
            missing = "fullscreen monitor bounds" if entering else "original window bounds"
            raise Unsupported(f"Owned frame did not reach its {missing} after the transition")
        observation(events, "fullscreen_transition_ms", 1000 * (time.perf_counter() - started))
        info["actions"] += 1
    elif action in {"browse", "social"}:
        astra = info["browser"] == "Astra"
        named = info["urls"] if astra and action == "browse" else list(targets)
        if len(named) < 2:
            raise Unsupported("Fewer than two browser tabs are available for an activation cycle")
        url = named[(cycle + 1) % len(named)]
        started = time.perf_counter()
        if astra:
            job.key(hwnd, 0x09, (0x11,))
        else:
            protocol.activate(targets[url])
        if action == "social":
            if astra:
                def scroll_astra():
                    return any(protocol.evaluate(target, "JSON.stringify(document.hidden ? false : (scrollBy(0, 300), true))")
                               for target in targets.values())

                visible = wait_for(scroll_astra, 1, 0.1)
                if not visible and scenario.media:
                    job.key(hwnd, 0x09, (0x11,))
                    visible = wait_for(scroll_astra, 1, 0.1)
            else:
                visible = protocol.evaluate(targets[url], "JSON.stringify((scrollBy(0, 300), !document.hidden))")
            if not visible:
                raise Unsupported("An active social tab did not report visible scrolling")
        else:
            frame_at = wait_for(lambda: fixtures.first_frame_at(url, started), 2)
            if frame_at is None:
                raise Unsupported("Activated fixture did not report its next visible frame")
            observation(events, "tab_switch_ms", 1000 * (frame_at - started))
        info["actions"] += 1


def measure_job(args, scenario, browser, profile, fixtures, key, urls, video_urls, api, raw, base):
    from counters import WindowsMetrics

    arm_remote = needs_protocol(scenario) and (browser.name != "Astra" or scenario.action == "social" or bool(scenario.media))

    mode = scenario.action if scenario.action in {"warm", "restore"} else "fresh"
    seed_selection = FixtureSelection()
    seed_session = None
    if mode in {"warm", "restore"}:
        seed_selection, seed_session = prepare_profile(
            api, browser, profile, fixtures, urls, args.timeout, mode == "restore", args.unoccluded,
        )

    port = debug_port() if arm_remote else None
    launch_urls = [] if mode == "restore" else [*urls, *video_urls] or ["about:blank"]
    argv, env = browser_command(browser, profile, launch_urls, mode, port)
    details = {"key": key, "tabs": {}, "actions": 0, "browser": browser.name, "urls": urls}
    if seed_selection.url:
        details["seed_selected_fixture"] = seed_selection.label
        details["seed_selection_evidence"] = seed_selection.evidence
    values = {}
    events = {}
    protocol = None
    notes = []
    active_tab_operation = scenario.action in {"social", "churn", "recover", "fullscreen"} or scenario.name == "endurance"
    observed_pids = set()
    run_base = dict(base)

    with WindowsMetrics() as metrics, Job(api, argv, env) as job:
        def write_value(metric, value, elapsed, phase, pids, unit, note=""):
            raw.writerow({**run_base, "utc": timestamp(), "elapsed_seconds": round(elapsed, 5),
                          "phase": phase, "pids": " ".join(str(pid) for pid in pids), "metric": metric,
                          "unit": unit, "value": value, "notes": note})

        try:
            hwnd, startup_ms, view_verified = configure_view(job, browser.name, args.timeout, args.unoccluded)
            details["window_bounds"] = job.api.bounds(hwnd)
            observation(events, "startup_window_ms", startup_ms)
            if not view_verified:
                if args.unoccluded:
                    notes.append("Centered topmost placement of the owned benchmark frame could not be verified")
                else:
                    notes.append(f"Window size could not be verified at {WINDOW_SIZE[0]}x{WINDOW_SIZE[1]} physical pixels")

            loaded = {}
            if mode == "restore":
                def restored_frame():
                    selected = selected_fixture(job, hwnd, fixtures, [seed_selection.url], job.started)
                    return selected.frame_at

                frame_at = wait_for(restored_frame, args.timeout)
                if frame_at is not None:
                    observation(events, "session_restore_ms", (frame_at - job.started) * 1000)
                else:
                    notes.append("After relaunch, the previously selected tab had no matching native title and visible-frame evidence")
                if browser.name == "Astra":
                    restarted = astra_session(profile, args.timeout)
                    observation(events, "restored_tabs", len(restarted.tabs))
                    details["restored_layout_verified"] = restarted.dirty and restarted.layout == seed_session.layout
                    if not details["restored_layout_verified"]:
                        notes.append("Astra's reopened session did not preserve its seeded window, ordered tabs, and selection")
            elif urls and scenario.action != "social":
                loaded = fixture_ready(fixtures, urls, job.started, args.timeout)
                details["fixture_load_evidence"] = {
                    "expected": len(urls),
                    "verified": sorted(fixture_label(path) for path in loaded),
                }
                if scenario.name == "fifty-tabs":
                    details["verified_fixture_loads"] = len(loaded)
                if len(loaded) != len(urls):
                    notes.append(f"Verified {len(loaded)}/{len(urls)} fixture page loads")
                record_fixture_page_loads(events, details, loaded)
                if scenario.action == "recover":
                    heavy_paths = {urlsplit(url).path for url in urls[1:]}
                    verified = sum(event.get("payload_bytes") == HEAVY_FIXTURE_BYTES
                                   for path, (_, event) in loaded.items() if path in heavy_paths)
                    details["heavy_allocations_verified"] = verified
                    if verified != len(heavy_paths):
                        raise Unsupported(f"Verified touched allocations in {verified}/{len(heavy_paths)} heavy tabs")

            media_targets = {}
            initial_video = {}
            latest_video = {}
            simultaneous_streams = scenario.name == "simultaneous-streams"
            simultaneous_progress_intervals = 0
            kick_live = scenario.name == "kick-live"
            kick_evidence = {
                "verified_intervals": 0,
                "media_seconds_advanced": 0.0,
                "non_dropped_frames": 0,
                "complete_process_memory_samples": 0,
            }
            if kick_live:
                details["kick_playback"] = kick_evidence
            media_quality_ok = True
            stream_resolution = (scenario.youtube_resolution or args.stream_resolution) if video_urls else None
            if arm_remote:
                protocol = Protocol(job, browser.name, port, args.timeout)
                if mode == "restore":
                    inventory_verified, matched, actual = verify_protocol_inventory(protocol, urls, args.timeout)
                    observation(events, "restored_tabs", actual)
                    details["restored_inventory_verified"] = inventory_verified
                    if not inventory_verified:
                        notes.append(f"Automation observed {matched}/{len(urls)} expected restored pages across {actual} targets")
                else:
                    details["tabs"] = get_targets(protocol, urls, args.timeout)
                    if len(details["tabs"]) != len(urls):
                        notes.append(f"Automation matched {len(details['tabs'])}/{len(urls)} exact page URLs")
                if video_urls:
                    media_targets = get_targets(protocol, video_urls, args.timeout)
                    if len(media_targets) != len(video_urls):
                        notes.append(f"Automation matched {len(media_targets)}/{len(video_urls)} exact video URLs")
                    elif media_targets:
                        def starting_video():
                            state = video_state(protocol, media_targets, observe_only=kick_live)
                            return state if all(item and not item["paused"] and item["width"] and item["height"]
                                                for item in state.values()) else None

                        initial_video = wait_for(starting_video, args.timeout, 0.25) or {}
                        if not initial_video:
                            notes.append("Playback was not verified in every media tab before sampling")

            if scenario.name == "live-plus-social":
                select_live_social_tab(protocol, job, hwnd, details, 0)

            if args.settle:
                time.sleep(args.settle)
            metrics.sample(job.pids())  # Prime rate-based GPU counters.
            logical_cpus = os.cpu_count() or 1
            cpu_base = previous_cpu = job.cpu_sample()
            start = cpu_base.at
            if mode == "restore":
                restored_loaded = fixtures.matching(urls, job.started, end=start)
                details["restored_loaded_tabs"] = len(restored_loaded)
                observation(events, "restored_loaded_tabs", len(restored_loaded))
                record_fixture_page_loads(events, details, restored_loaded)
            if media_targets and initial_video:
                try:
                    settled_video = video_state(protocol, media_targets, observe_only=kick_live)
                    if kick_live:
                        latest_video = settled_video
                        if settled_video.get(video_urls[0]):
                            initial_video = settled_video
                except Exception as error:
                    notes.append(f"Media telemetry stopped ({type(error).__name__})")
                    media_targets = {}
            expected_foreground = job.api.pid(job.api.foreground()) in job.pids()
            startup_scenario = scenario.name in {"cold-start", "warm-start"}
            initial_selection = selected_fixture(job, hwnd, fixtures, urls, job.started,
                                                 first_frame=startup_scenario)
            if startup_scenario and initial_selection.frame_at is not None:
                observation(events, "startup_first_frame_ms", (initial_selection.frame_at - job.started) * 1000)
            initial_fixture = initial_selection.label
            focus_label = "foreground" if expected_foreground else "background"
            details["observed_condition"] = {"window_focus": focus_label, "initial_selected_fixture": initial_fixture}
            run_base["condition_id"] += "-" + focus_label
            if scenario.action == "fullscreen":
                monitor = job.api.monitor_bounds(hwnd)
                if not monitor or not details["window_bounds"] or monitor == details["window_bounds"]:
                    raise Unsupported("The configured window and its monitor need distinct native bounds")
                details["fullscreen_monitor_bounds"] = monitor
                width, height = monitor[2:]
                details["observed_condition"]["fullscreen_monitor_pixels"] = (width, height)
                run_base["condition_id"] += f"-monitor{width}x{height}"
            if any(fixtures.is_fixture(url) for url in urls):
                details["observed_condition"]["selected_fixture_evidence"] = initial_selection.evidence
                run_base["condition_id"] += f"-{initial_fixture or 'unknown'}-{initial_selection.evidence}"
                if not initial_fixture:
                    notes.append("The owned native window title did not identify the selected fixture")
                elif initial_selection.frame_at is None:
                    details["selection_note"] = "The owned native title matched the fixture. Its visible-frame beacon was unavailable at sampling start."
                    if scenario.name == "ten-mixed":
                        notes.append(details["selection_note"])
            if mode == "restore":
                load_count = details["restored_loaded_tabs"]
                details["observed_condition"]["restored_loaded_tabs"] = load_count
                run_base["condition_id"] += f"-loaded{load_count}"
            details["effective_condition_id"] = run_base["condition_id"]
            duration = user_duration(args, scenario)
            sample_index = 0
            sampled = 0
            focused = 0
            placement_samples = 0
            verified_blank_window_samples = 0
            selection_changes = 0
            action_cycle = 0
            action_failed = False
            memory_timeline = []
            def counter_sample():
                cpu = job.cpu_sample()
                pids = job.pids()
                if not pids or job.api.pid(hwnd) not in pids:
                    raise RuntimeError("Browser window or process tree exited during measurement")
                observed_pids.update(pids)
                counters = metrics.sample(pids, job_handle=job.handle)
                return cpu, pids, counters

            while True:
                target = min(start + (sample_index + 1) * args.interval, start + duration)
                if target > time.perf_counter():
                    time.sleep(target - time.perf_counter())
                cpu, pids, counters = counter_sample()
                sampled += 1
                if job.api.pid(job.api.foreground()) in pids:
                    focused += 1
                if args.unoccluded and job.api.topmost(hwnd) and job.api.bounds(hwnd) == details["window_bounds"]:
                    placement_samples += 1
                if (scenario.name == "empty" and job.browser_windows(browser.name, pids) == [hwnd]
                        and title_fixture(job, hwnd, fixtures, urls) == urls[0]):
                    verified_blank_window_samples += 1
                if scenario.name in {"search", "ten-idle", "ten-mixed", "fifty-tabs"} and initial_selection.url:
                    if title_fixture(job, hwnd, fixtures, urls) != initial_selection.url:
                        selection_changes += 1
                elapsed = cpu.at - start
                counters["cpu_time_seconds"] = cpu.total_seconds - cpu_base.total_seconds
                counters["cpu_percent"] = cpu.percent_since(previous_cpu, logical_cpus)
                previous_cpu = cpu

                if media_targets and initial_video:
                    try:
                        previous_video = latest_video
                        latest_video = video_state(protocol, media_targets, observe_only=kick_live)
                        if kick_live:
                            channel = video_urls[0]
                            progress = kick_playback_interval(
                                previous_video.get(channel), latest_video.get(channel), stream_resolution
                            )
                            if progress is not None:
                                media_seconds, frames = progress
                                kick_evidence["verified_intervals"] += 1
                                kick_evidence["media_seconds_advanced"] += media_seconds
                                kick_evidence["non_dropped_frames"] += frames
                                if all(counters[metric] is not None
                                       for metric in ("private_ws_bytes", "private_commit_bytes")):
                                    kick_evidence["complete_process_memory_samples"] += 1
                        if simultaneous_streams and simultaneous_streams_advanced(
                            previous_video, latest_video, video_urls
                        ):
                            simultaneous_progress_intervals += 1
                        readout = video_sample(latest_video, initial_video)
                        counters.update(readout)
                        for url in video_urls:
                            measured = latest_video.get(url)
                            if (not measured or measured["paused"]
                                    or (measured["width"], measured["height"]) != stream_resolution):
                                media_quality_ok = False
                    except Exception as error:
                        notes.append(f"Media telemetry stopped ({type(error).__name__})")
                        media_targets = {}

                phase = "post-close" if scenario.action == "recover" and details["actions"] else "measure"
                if counters.get("private_ws_bytes") is not None:
                    memory_timeline.append((elapsed, counters["private_ws_bytes"], phase))
                for metric, unit in SAMPLE_METRICS.items():
                    value = counters.get(metric)
                    observation(values, metric, value)
                    write_value(metric, value, elapsed, phase, pids, unit)

                if elapsed >= duration:
                    break
                if active_tab_operation and not action_failed:
                    cadence = 1 if scenario.action in {"churn", "recover", "fullscreen"} else 5
                    if elapsed >= (action_cycle + 1) * cadence:
                        try:
                            active_action(scenario, protocol, job, hwnd, fixtures, details, events, action_cycle)
                        except Exception as error:
                            notes.append(f"Active workload stopped ({error if isinstance(error, Unsupported) else type(error).__name__})")
                            action_failed = True
                            if scenario.name == "endurance":
                                print(notes[-1], flush=True)
                        action_cycle += 1
                sample_index = max(sample_index + 1, int(elapsed / args.interval))

            details["elapsed_seconds"] = elapsed
            details["samples"] = sampled
            if mode == "restore":
                initial_load_count = details["restored_loaded_tabs"]
                final_load_count = len(fixtures.matching(urls, job.started, end=cpu.at))
                details["restored_loaded_tabs_at_last_sample"] = final_load_count
                if final_load_count != initial_load_count:
                    notes.append(f"Restored fixture loads changed during sampling ({initial_load_count} to {final_load_count})")
            details["foreground_samples"] = focused
            details["benchmark_images_at_last_sample"] = api.image_names(pids)
            stable_focus = focused == (sampled if expected_foreground else 0)
            details["stable_focus"] = stable_focus
            if not stable_focus:
                notes.append("Foreground ownership changed during sampling")
            if args.unoccluded and scenario.action != "fullscreen":
                details["centered_topmost_samples"] = placement_samples
                if placement_samples != sampled:
                    notes.append("The owned benchmark frame lost its measured centered topmost placement during sampling")
            if scenario.name == "empty":
                details["verified_blank_window_samples"] = verified_blank_window_samples
                if verified_blank_window_samples != sampled:
                    notes.append(
                        f"Verified the selected blank fixture in the sole visible browser frame at "
                        f"{verified_blank_window_samples}/{sampled} sample checkpoints"
                    )
            if selection_changes or (scenario.name == "fifty-tabs" and initial_selection.url):
                details["selected_fixture_changes"] = selection_changes
            if selection_changes:
                notes.append("The selected fixture title changed during sampling")
            if scenario.name == "ten-mixed":
                scroll_coverage = fixtures.scroll_coverage(urls, start, cpu.at)
                details["scroll_coverage"] = scroll_coverage
                details["scrolled_fixtures"] = sorted(scroll_coverage)
                if scroll_coverage.keys() != {initial_fixture}:
                    notes.append("The initially selected fixture did not exclusively verify visible scrolling during capture")
                else:
                    selected_scroll = scroll_coverage[initial_fixture]
                    if (selected_scroll["beacons"] < MIXED_SCROLL_MIN_BEACONS or
                            selected_scroll["max_gap_seconds"] > MIXED_SCROLL_MAX_GAP_SECONDS):
                        notes.append("The selected fixture did not verify repeated visible scrolling throughout capture")
            elif scenario.action == "browse":
                scroll_sources = {fixture_label(path) for path in fixtures.matching(urls, start, event="scroll")}
                details["scrolled_fixtures"] = sorted(scroll_sources)
                if scenario.name == "endurance" and len(scroll_sources) < 2:
                    notes.append("Fewer than two selected fixtures verified visible scrolling during endurance")
            if scenario.name in {"idle-30m", "endurance"} and duration < scenario.seconds:
                notes.append(f"Observation was shorter than the specified {scenario.seconds:g} seconds")
            if scenario.name == "endurance" and browser.name == "Astra":
                switches = details.get("switches", [])
                pending = sum(row["frame_ms"] is None for row in switches)
                if pending:
                    notes.append(f"{pending} of {len(switches)} switches lacked target or frame confirmation")
                expected = max(0, math.ceil(duration / max(args.interval, 5)) - 1)
                if len(switches) < expected:
                    notes.append(f"Recorded {len(switches)} of {expected} scheduled tab switches")
            if scenario.action == "fullscreen":
                details["fullscreen_cycles"] = details["actions"] // 2
            if scenario.name == "five-social":
                covered = len(details.get("scrolled_social_tabs", []))
                if covered != scenario.tabs:
                    notes.append(f"Verified visible scrolling in {covered}/{scenario.tabs} distinct social tabs")
            elif active_tab_operation:
                minimum = {"social": 2, "churn": 3, "recover": 1, "fullscreen": 4, "browse": 2}[scenario.action]
                if scenario.name == "live-plus-social":
                    pages = {step["page"] for step in details.get("social_scroll_steps", [])}
                    if len(pages) < scenario.tabs:
                        notes.append(f"Verified visible scrolling on {len(pages)}/{scenario.tabs} social pages")
                if details["actions"] < minimum:
                    notes.append(f"Completed {details['actions']}/{minimum} required active operations")
            if video_urls:
                pacing_samples = len(values.get("video_frame_interval_p95_ms", []))
                details["video_pacing_samples"] = pacing_samples
                if not initial_video or not latest_video or not media_quality_ok:
                    notes.append("Matched, continuous playback at the requested video dimensions was not verified")
                else:
                    for url, service in zip(video_urls, scenario.media):
                        first, last = initial_video[url], latest_video.get(url)
                        if not last or last["time"] <= first["time"]:
                            notes.append(f"Playback progression was not verified for {service}")
                        elif service != "youtube" and not (first["live"] and last["live"]):
                            notes.append(f"A live stream timeline was not verified for {service}")
                    if not pacing_samples:
                        notes.append("No sample captured enough consecutive presentations in every media tab for frame pacing")
                    if scenario.youtube_resolution is not None:
                        rates = values.get("presented_video_fps", [])
                        if len(rates) < 2 or statistics.median(rates) < YOUTUBE_MIN_PRESENTED_FPS:
                            notes.append(
                                f"Fewer than two presented frame-rate samples or a median below "
                                f"{YOUTUBE_MIN_PRESENTED_FPS} frames per second"
                            )
            if kick_live:
                kick_evidence["media_seconds_advanced"] = round(kick_evidence["media_seconds_advanced"], 3)
                player = latest_video.get(video_urls[0]) or {}
                kick_evidence["last_player"] = {
                    field: player.get(field) for field in ("width", "height", "live", "paused", "pageVisible")
                }
                if kick_evidence["verified_intervals"] < 2:
                    notes.append("Fewer than two sample intervals verified visible Kick livestream clock and frame progress")
                if kick_evidence["complete_process_memory_samples"] < 2:
                    notes.append("Fewer than two advancing Kick intervals had complete Job Object memory samples")
            if simultaneous_streams:
                details["simultaneous_progress_intervals"] = simultaneous_progress_intervals
                if not simultaneous_progress_intervals:
                    notes.append("No shared measurement interval verified media-clock and non-dropped-frame "
                                 "progress for both live players")
            if scenario.action == "recover":
                before = [amount for _, amount, phase in memory_timeline if phase == "measure"]
                after = [amount for _, amount, phase in memory_timeline if phase == "post-close"]
                if details["actions"]:
                    if browser.name == "Astra":
                        remaining = astra_session(profile, min(args.timeout, 5))
                        closed_verified = remaining.dirty and remaining.urls == tuple(urls[:1]) and remaining.active_url == urls[0]
                    else:
                        closed_verified, _, _ = verify_protocol_inventory(protocol, urls[:1], min(args.timeout, 5))
                    details["heavy_tabs_closed_verified"] = closed_verified
                    if not closed_verified:
                        notes.append("The browser did not verify that all five heavy tabs were closed")
                    elif len(before) >= 3 and len(after) >= 3:
                        observation(events, "memory_recovered_bytes", statistics.median(before[-3:]) - statistics.median(after[-3:]))
                    else:
                        notes.append("Fewer than three whole-tree memory samples were available before or after closing heavy tabs")
            if scenario.name in {"idle-30m", "endurance"} and sampled >= 8 and len(memory_timeline) == sampled:
                quartile = len(memory_timeline) // 4
                first = memory_timeline[:quartile]
                last = memory_timeline[-quartile:]
                minutes = (statistics.median(sample[0] for sample in last) - statistics.median(sample[0] for sample in first)) / 60
                if minutes > 0:
                    growth = (statistics.median(sample[1] for sample in last) - statistics.median(sample[1] for sample in first)) / minutes
                    observation(events, "memory_growth_bytes_per_min", growth)
        except Unsupported as error:
            notes.append(str(error))
            details["status"] = "incomplete" if values or events else "unsupported"
        except Exception as error:
            detail = str(error) if isinstance(error, (OSError, RuntimeError, TimeoutError)) else type(error).__name__
            notes.append(detail)
            details["status"] = "error"
        finally:
            if protocol:
                try:
                    protocol.close()
                except (OSError, RuntimeError, TimeoutError):
                    pass  # The Job Object remains responsible for process cleanup.
            now = time.perf_counter() - job.started
            for metric, readings in events.items():
                for value in readings:
                    write_value(metric, value, now, "event", sorted(observed_pids), EVENT_METRICS[metric])
            details["graceful_shutdown"] = job.graceful_exit(browser.name, 5)

    details.pop("tabs")
    details.pop("key")
    details.pop("urls")
    details["pids_seen"] = len(observed_pids)
    return {**values, **events}, details, notes


def verify_profile_policy(browser):
    import winreg

    key = {"Edge": r"Microsoft\Edge", "Chrome": r"Google\Chrome",
           "Brave": r"BraveSoftware\Brave"}.get(browser.name)
    checks = []
    if key:
        checks = [(rf"SOFTWARE\Policies\{key}{suffix}", ("UserDataDir", "DiskCacheDir"))
                  for suffix in ("", r"\Recommended")]
    elif browser.name == "Astra":
        checks = [(rf"SOFTWARE\Policies\Microsoft\Edge\WebView2\{policy}", (browser.path.name, "*"))
                  for policy in ("UserDataFolder", "AdditionalBrowserArguments")]
    for registry_root in (winreg.HKEY_LOCAL_MACHINE, winreg.HKEY_CURRENT_USER):
        for view in (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY):
            for path, names in checks:
                try:
                    with winreg.OpenKey(registry_root, path, 0, winreg.KEY_READ | view) as policy:
                        for name in names:
                            try:
                                winreg.QueryValueEx(policy, name)
                            except FileNotFoundError:
                                continue
                            raise Unsupported("A managed browser policy can override the benchmark's profile isolation")
                except FileNotFoundError:
                    continue
                except PermissionError as error:
                    raise Unsupported("Could not verify managed browser profile policy") from error


def condition(args, scenario, host):
    external = list(args.social_url) if scenario.action == "social" else []
    external.extend(getattr(args, f"{service}_url") for service in scenario.media)
    recipe = {
        "contract": 3 if scenario.action in {"warm", "restore", "recover", "churn"} else CONTRACT_VERSION,
        "cpu_accounting": "job-query-midpoint",
        "private_memory_coverage": "every-sample",
        "scenario": scenario.name, "fixture_tabs": scenario.tabs,
        "seconds": user_duration(args, scenario), "settle_seconds": args.settle,
        "interval_seconds": args.interval, "timeout_seconds": args.timeout,
        "outer_window_pixels": WINDOW_SIZE, "profile_mode": scenario.action if scenario.action in {"warm", "restore"} else "fresh",
        "stream_resolution": (scenario.youtube_resolution or args.stream_resolution) if scenario.media else None,
        "external_urls": [None if url is None else {"host": urlsplit(url).hostname, "sha256": sha256(url.encode()).hexdigest()}
                          for url in external],
        "hardware": {name: host.get(name) for name in ("os", "cpu", "logical_cpus", "gpu", "ram_bytes", "primary_monitor_pixels")},
    }
    if scenario.youtube_resolution is not None:
        recipe["minimum_presented_fps"] = YOUTUBE_MIN_PRESENTED_FPS
    if scenario.name == "empty":
        recipe["blank_window_validation"] = "each-sample"
    if scenario.name == "endurance":
        recipe["contract"] = 5
    elif scenario.action == "restore":
        recipe["contract"] = 4
    if scenario.name == "search":
        recipe["search_fixture"] = "local-results-v1"
    if scenario.name == "five-social":
        recipe["social_coverage"] = "ordered-visible-document-scroll-v1"
    if scenario.name == "ten-mixed":
        recipe["scroll_min_beacons"] = MIXED_SCROLL_MIN_BEACONS
        recipe["scroll_max_gap_seconds"] = MIXED_SCROLL_MAX_GAP_SECONDS
    if scenario.name == "fifty-tabs":
        recipe["selection_stability"] = "native-title-at-each-sample"
    if scenario.name == "live-plus-social":
        recipe["social_scroll"] = "ordered-visible-document-v1"
    if scenario.action == "recover":
        recipe["heavy_fixture_payload_bytes"] = HEAVY_FIXTURE_BYTES
    if scenario.media:
        recipe["video_pacing_contract"] = 2
    if scenario.action == "fullscreen":
        recipe["fullscreen_confirmation"] = "exact-monitor-and-original-window-bounds"
    if args.unoccluded:
        recipe["window_placement"] = "primary-work-area-center-topmost-without-activation"
    if scenario.name == "kick-live":
        recipe["kick_guest_check"] = "visible-same-player-clock-frames-and-job-memory-v1"
    if scenario.name == "simultaneous-streams":
        recipe["media_progress"] = "shared-sample-interval"
    key = sha256(json.dumps(recipe, sort_keys=True).encode()).hexdigest()[:16]
    return key, recipe


def record_run(writer, base, values, status, notes, *, sample_count=None):
    all_metrics = {**SAMPLE_METRICS, **EVENT_METRICS}
    for metric, unit in all_metrics.items():
        readings = values.get(metric, [])
        metric_status = status if readings or status != "ok" else "unsupported"
        metric_notes = notes
        if not readings and status == "ok":
            metric_notes = ["Metric unavailable for this workload or hardware"]
        elif (status == "ok" and metric in COMPLETE_MEMORY_METRICS
              and sample_count is not None and len(readings) != sample_count):
            metric_status = "incomplete"
            metric_notes = [f"Only {len(readings)}/{sample_count} samples covered the entire job for this metric"]
        writer.writerow({
            **base, "status": metric_status, "metric": metric, "unit": unit,
            "median": statistics.median(readings) if readings else None,
            "peak": max(readings) if readings else None,
            "notes": ". ".join(dict.fromkeys(metric_notes)),
        })


def safe_web_url(value):
    try:
        parsed = urlsplit(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected a public HTTPS URL") from error
    if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password:
        raise argparse.ArgumentTypeError("expected a public HTTPS URL without embedded credentials")
    return value


def dimensions(value):
    try:
        width, height = (int(part) for part in value.lower().split("x"))
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected WIDTHxHEIGHT") from error
    if min(width, height) < 1:
        raise argparse.ArgumentTypeError("dimensions must be positive")
    return width, height


def positive_seconds(value):
    number = float(value)
    if not math.isfinite(number) or number <= 0:
        raise argparse.ArgumentTypeError("expected a positive duration in seconds")
    return number


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list", action="store_true", help="list workload names without launching a browser")
    parser.add_argument("--inventory", action="store_true", help="show resolved executables without launching a browser")
    parser.add_argument("--browsers", nargs="+", choices=BROWSERS, default=list(BROWSERS))
    for browser in BROWSERS:
        parser.add_argument(f"--{browser.lower()}", type=Path, help=f"explicit {browser} executable")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--scenarios", nargs="+", choices=SCENARIOS, help="defaults to empty and ten-mixed")
    selection.add_argument("--all", action="store_true", help="run all workloads; long runs take several hours")
    parser.add_argument("--out", type=Path, help="new directory for CSV, manifest, and HTML report")
    parser.add_argument("--runs", type=int, help="comparable repetitions per browser and scenario, default 3")
    parser.add_argument("--smoke", action="store_true", help="allow fewer than three runs, defaulting to one")
    parser.add_argument("--interval", type=positive_seconds, default=1.0, help="sampling interval in seconds, default 1")
    parser.add_argument("--settle", type=float, default=2.0, help="settling time after confirming setup, default 2")
    parser.add_argument("--seconds", type=positive_seconds, help="override each workload's measurement duration")
    parser.add_argument("--timeout", type=positive_seconds, default=25.0, help="seconds for a startup/verification stage")
    parser.add_argument("--unoccluded", action="store_true",
                        help="center the owned benchmark frame above other windows without activating it")
    parser.add_argument("--social-url", action="append", type=safe_web_url, default=[], help="one of five distinct public social pages")
    for site in ("twitch", "kick", "youtube"):
        parser.add_argument(f"--{site}-url", type=safe_web_url, help=f"authorized public {site} test content URL")
    parser.add_argument("--stream-resolution", type=dimensions, default=(1920, 1080), help="required Twitch/Kick dimensions, default 1920x1080")
    args = parser.parse_args(argv)
    args.scenarios = list(dict.fromkeys(SCENARIOS if args.all else args.scenarios or DEFAULT_SCENARIOS))
    args.browsers = list(dict.fromkeys(args.browsers))
    if args.runs is None:
        args.runs = 1 if args.smoke else 3
    if args.runs < (1 if args.smoke else 3):
        parser.error("comparisons require at least three runs; use --smoke for shorter verification")
    if not math.isfinite(args.settle) or args.settle < 0:
        parser.error("--settle must be nonnegative")
    if args.social_url and len(set(args.social_url)) != 5:
        parser.error("supply five distinct --social-url values")
    if len(args.social_url) != len(set(args.social_url)):
        parser.error("duplicate --social-url")
    if args.interval < 0.1:
        parser.error("--interval must be at least 0.1 seconds")
    return args


def disposable_profile():
    root = Path(tempfile.gettempdir()).resolve()
    profile = Path(tempfile.mkdtemp(prefix="astra-benchmark-", dir=root)).resolve()
    if profile.parent != root or not profile.name.startswith("astra-benchmark-"):
        raise RuntimeError("Temporary profile location failed its ownership check")
    return profile


def remove_profile(profile, seconds=8):
    root = Path(tempfile.gettempdir()).resolve()
    if profile.parent != root or not profile.name.startswith("astra-benchmark-"):
        raise RuntimeError("Refused to remove a directory outside the benchmark profile prefix")
    deadline = time.perf_counter() + seconds
    delay = 0.05
    while True:
        try:
            if profile.resolve(strict=True) != profile:
                raise RuntimeError("Refused to remove a redirected benchmark profile directory")
            shutil.rmtree(profile)
            return True
        except FileNotFoundError:
            if not profile.exists():
                return True
        except (PermissionError, OSError):
            # Cache or journal handlers can outlive the browser window briefly on Windows.
            pass
        remaining = deadline - time.perf_counter()
        if remaining <= 0:
            return False
        time.sleep(min(delay, remaining))
        delay = min(delay * 2, 0.5)


def run_matrix(args, browsers, api):
    batch_id = uuid4().hex[:12]
    out = args.out or ROOT / "out" / "benchmarks" / (datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ-") + batch_id)
    out = out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    print(f"Benchmark output: {out}", flush=True)
    host = host_details(api)
    inventory = {name: {"path": str(browser.path), "version": browser.version} if browser else None
                 for name, browser in browsers.items()}
    manifest = {"started_utc": timestamp(), "batch_id": batch_id, "host": host,
                "browsers": inventory, "conditions": {}, "runs": []}
    status_counts = {name: 0 for name in ("ok", "incomplete", "unsupported", "error")}
    manifest_path = out / "manifest.json"

    def save_manifest():
        temporary = manifest_path.with_suffix(".tmp")
        temporary.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        temporary.replace(manifest_path)

    manifest["workloads_before_batch"] = workload_processes()
    save_manifest()
    cancelled = False
    try:
        with Fixtures() as fixtures, (out / "raw_samples.csv").open("x", newline="", encoding="utf-8") as raw_file, \
                (out / "run_metrics.csv").open("x", newline="", encoding="utf-8") as run_file:
            raw = csv.DictWriter(raw_file, RAW_FIELDS)
            aggregate = csv.DictWriter(run_file, RUN_FIELDS)
            raw.writeheader()
            aggregate.writeheader()
            for name in args.scenarios:
                scenario = SCENARIOS[name]
                condition_id, recipe = condition(args, scenario, host)
                manifest["conditions"][condition_id] = recipe
                for iteration in range(1, args.runs + 1):
                    # Rotate ordering to distribute warmup and unrelated load changes.
                    order = list(browsers)
                    position = (iteration - 1) % len(order)
                    for browser_name in order[position:] + order[:position]:
                        browser = browsers[browser_name]
                        key = uuid4().hex
                        base = {"scenario": name, "browser": browser_name, "version": browser.version if browser else "",
                                "run_id": f"{batch_id}-{name}-{browser_name.lower()}-{iteration}", "condition_id": condition_id}
                        details = {"started_utc": timestamp(), "iteration": iteration}
                        output = {}
                        notes = []
                        status = "ok"
                        try:
                            if browser is None:
                                raise Unsupported("Browser executable not found")
                            verify_profile_policy(browser)
                            urls, video_urls = fixture_urls(args, fixtures, scenario, key)
                            details["workloads_before_run"] = workload_processes()
                            profile = disposable_profile()
                            try:
                                output, evidence, notes = measure_job(args, scenario, browser, profile, fixtures,
                                                                     key, urls, video_urls, api, raw, base)
                                details.update(evidence)
                            finally:
                                details["profile_removed"] = remove_profile(profile)
                                if not details["profile_removed"]:
                                    details["cleanup_pending_directory"] = str(profile)
                            status = details.get("status", "incomplete" if notes else "ok")
                        except Unsupported as error:
                            notes.append(str(error))
                            status = "unsupported"
                        except (OSError, RuntimeError) as error:
                            notes.append(str(error))
                            status = "error"
                        finally:
                            fixtures.forget(key)
                        effective = details.get("effective_condition_id")
                        if effective:
                            base["condition_id"] = effective
                            manifest["conditions"][effective] = {**recipe, **details["observed_condition"]}
                        record_run(aggregate, base, output, status, notes, sample_count=details.get("samples"))
                        raw_file.flush()
                        run_file.flush()
                        status_counts[status] += 1
                        manifest["runs"].append({**base, **details, "status": status, "notes": notes, "ended_utc": timestamp()})
                        save_manifest()
                        print(f"{name} | {browser_name} | {iteration}/{args.runs} | {status}"
                              + (f" | {notes[0]}" if notes else ""), flush=True)
    except KeyboardInterrupt:
        cancelled = True
    finally:
        manifest["ended_utc"] = timestamp()
        manifest["status_counts"] = status_counts
        manifest["interrupted"] = cancelled
        save_manifest()

    from charts import generate_report

    generate_report(out / "run_metrics.csv", out / "report.html", out / "summary.csv")
    print(f"Report: {out / 'report.html'}", flush=True)
    return 130 if cancelled else 1 if not status_counts["ok"] else 0


def main(argv=None):
    args = parse_args(argv)
    if args.list:
        for scenario in SCENARIOS.values():
            print(f"{scenario.name:24} {scenario.seconds:6g} seconds")
        return 0
    if sys.platform != "win32":
        raise SystemExit("The benchmark runner requires a Windows desktop session")
    browsers = available_browsers(args)
    if args.inventory:
        for name, browser in browsers.items():
            print(f"{name}: {browser.version} | {browser.path}" if browser else f"{name}: missing")
        return 0
    return run_matrix(args, browsers, Windows())


if __name__ == "__main__":
    sys.exit(main())
