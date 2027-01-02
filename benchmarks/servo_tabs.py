"""Compare signed-out Astra Servo and WebView2 tabs on a private Win32 desktop.

    python benchmarks/servo_tabs.py --exe path/to/astra.exe --out eight.json
    python benchmarks/servo_tabs.py --exe path/to/astra.exe --workload x-public --mode servo-shared --out shared.json
    python benchmarks/servo_tabs.py --exe path/to/astra.exe --out home.json --workload x-home --profile-memory

The JSON report contains aggregate metrics, process IDs and image basenames.
Each run uses a disposable Astra data root and keeps its browser off the input
desktop. Public pages and Windows GPU counters can vary between measurements.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import json
import math
import os
from pathlib import Path
import re
import secrets
import sqlite3
import statistics
import sys
import threading
import time
from urllib.parse import urlsplit

import counters
import runner
import servo_memory


X_ORIGIN = "https://x.com"
X_HOME = X_ORIGIN + "/home"
X_PROFILES = ("/NASA", "/SpaceX", "/Microsoft", "/github")
X_EIGHT = tuple(
    X_ORIGIN + path
    for path in ("/home", "/explore", "/search", "/i/flow/login", *X_PROFILES)
)
X_PUBLIC = tuple(
    X_ORIGIN + path
    for path in ("/home", "/explore", "/RustLang", "/mozilla", *X_PROFILES)
)
WORKLOADS = {"x-eight": X_EIGHT, "x-public": X_PUBLIC, "x-home": (X_HOME,)}
DESKTOP_ACCESS = 0x00C7  # Read/write objects, enumerate, create windows and menus.
WM_CLOSE = 0x0010
WM_GETTEXT = 0x000D
FRAME_CLASS = "AstraBrowserFrame"
WEBVIEW_WRAPPER = "Chrome_WidgetWin_0"
WEBVIEW_CONTROLLER = "Chrome_WidgetWin_1"
WEBVIEW_WIDGET = "Chrome_RenderWidgetHostHWND"
WEBVIEW_CLASSES = {FRAME_CLASS, WEBVIEW_WRAPPER, WEBVIEW_CONTROLLER, WEBVIEW_WIDGET}
SERVO_CONTAINER = "static"
SERVO_PLAYER = "Window Class"
SERVO_IMAGE = "webrust2-mse.exe"
WEBVIEW_IMAGE = "msedgewebview2.exe"
IMAGE_NAMES = {"astra.exe", SERVO_IMAGE, WEBVIEW_IMAGE}

UNSUPPORTED = re.compile(
    r"browser.{0,28}(?:isn.t supported|is not supported|no longer supported|unsupported)"
    r"|unsupported browser|switch to a supported browser",
    re.IGNORECASE,
)
X_TITLE = re.compile(r"(?:^|\s(?:/|on)\s)X(?:\s+(?:—|-)\s+Astra)?$", re.IGNORECASE)
SERVO_DOCKED = re.compile(
    r"Servo tab (?:docked|ready) pid=(\d{1,10})(?: slot=(\d{1,20}))?"
)
SERVO_SLOT_TITLE = re.compile(r"WebRust2 Tab ([1-9]\d{0,19})")
SERVO_FAILURE = re.compile(
    r"Servo tab failed stage=(launch|attach|exit|timeout|policy)"
)
X_RENDERER = re.compile(r"X main renderer\s+PID (\d{1,10}) · .*")
SUMMARY_FIELDS = (
    "cpu_percent",
    "ws_bytes",
    "private_ws_bytes",
    "private_commit_bytes",
    "dedicated_vram_bytes",
    "dedicated_vram_lower_bound_bytes",
    "dedicated_process_sum_bytes",
    "shared_gpu_memory_bytes",
    "shared_gpu_memory_lower_bound_bytes",
)


class SecurityAttributes(ctypes.Structure):
    _fields_ = [
        ("length", wintypes.DWORD),
        ("descriptor", wintypes.LPVOID),
        ("inherit", wintypes.BOOL),
    ]


def wincheck(value):
    if not value:
        raise ctypes.WinError(ctypes.get_last_error())
    return value


def on_private_desktop(test):
    # SetThreadDesktop requires a thread with no existing windows or hooks.
    with ThreadPoolExecutor(max_workers=1) as worker:
        return worker.submit(private_desktop_worker, test).result()


def private_desktop_worker(test):
    user = ctypes.WinDLL("user32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    security = ctypes.WinDLL("advapi32", use_last_error=True)
    create = runner.define(
        user,
        "CreateDesktopW",
        [
            wintypes.LPCWSTR,
            wintypes.LPCWSTR,
            wintypes.LPVOID,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.POINTER(SecurityAttributes),
        ],
        wintypes.HANDLE,
    )
    thread_desktop = runner.define(
        user, "GetThreadDesktop", [wintypes.DWORD], wintypes.HANDLE
    )
    set_thread_desktop = runner.define(user, "SetThreadDesktop", [wintypes.HANDLE])
    close_desktop = runner.define(user, "CloseDesktop", [wintypes.HANDLE])
    thread_id = runner.define(kernel, "GetCurrentThreadId", [], wintypes.DWORD)
    convert_descriptor = runner.define(
        security,
        "ConvertStringSecurityDescriptorToSecurityDescriptorW",
        [
            wintypes.LPCWSTR,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.LPVOID),
            ctypes.POINTER(wintypes.DWORD),
        ],
    )
    free = runner.define(kernel, "LocalFree", [wintypes.HANDLE], wintypes.HANDLE)
    previous = wincheck(thread_desktop(thread_id()))
    descriptor = wintypes.LPVOID()
    # This ACL is applied only to the newly owned desktop. AppContainers can
    # create and inspect their windows there. Their grant excludes switching.
    wincheck(
        convert_descriptor(
            "D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;0x200C7;;;AC)S:(ML;;NW;;;LW)",
            1,
            ctypes.byref(descriptor),
            None,
        )
    )
    attributes = SecurityAttributes(
        ctypes.sizeof(SecurityAttributes), descriptor, False
    )
    # Separate non-interactive window station. Never share WinSta0's
    # cursor, clipboard or input queue, even if an engine requests focus.
    get_station = runner.define(user, "GetProcessWindowStation", [], wintypes.HANDLE)
    set_station = runner.define(user, "SetProcessWindowStation", [wintypes.HANDLE])
    close_station = runner.define(user, "CloseWindowStation", [wintypes.HANDLE])
    create_station = runner.define(
        user,
        "CreateWindowStationW",
        [
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.POINTER(SecurityAttributes),
        ],
        wintypes.HANDLE,
    )
    get_info = runner.define(
        user,
        "GetUserObjectInformationW",
        [
            wintypes.HANDLE,
            ctypes.c_int,
            wintypes.LPVOID,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
        ],
    )
    original = wincheck(get_station())
    station = None
    try:
        station = wincheck(create_station(None, 0, 0x37F, ctypes.byref(attributes)))
        flags = (wintypes.DWORD * 3)()
        length = wintypes.DWORD()
        wincheck(
            get_info(
                station,
                1,
                ctypes.byref(flags),
                ctypes.sizeof(flags),
                ctypes.byref(length),
            )
        )
        if flags[2] & 1:
            raise RuntimeError("Refusing visible window station")
        label = ctypes.create_unicode_buffer(256)
        wincheck(
            get_info(station, 2, label, ctypes.sizeof(label), ctypes.byref(length))
        )
        if not label.value or label.value.lower() == "winsta0":
            raise RuntimeError("Refusing interactive station")
        name = label.value
        wincheck(set_station(station))
        return station_desktop(
            test, name, attributes, create, set_thread_desktop, close_desktop, previous
        )
    finally:
        free(descriptor)
        if station:
            wincheck(set_station(original))
            wincheck(close_station(station))


def station_desktop(
    test, name, attributes, create, set_thread_desktop, close_desktop, previous
):
    desktop_name = "AstraBench" + secrets.token_hex(16)
    desktop = wincheck(
        create(desktop_name, None, None, 0, DESKTOP_ACCESS, ctypes.byref(attributes))
    )
    try:
        wincheck(set_thread_desktop(desktop))
        try:
            return test((name + "\\" + desktop_name, desktop))
        finally:
            wincheck(set_thread_desktop(previous))
    finally:
        wincheck(close_desktop(desktop))


def diagnostic_event(line):
    if match := SERVO_DOCKED.fullmatch(line):
        event = {"event": "servo_docked", "pid": int(match[1])}
        if match[2] is not None:
            event["slot"] = int(match[2])
        return event
    if match := SERVO_FAILURE.fullmatch(line):
        return {"event": "servo_failed", "stage": match[1]}
    if match := X_RENDERER.fullmatch(line):
        return {"event": "x_main_renderer", "pid": int(match[1])}
    return None


class DiagnosticOutput:
    """Capture allowlisted readiness and attribution events from the owned Astra process."""

    def __init__(self, api):
        self.api = api
        self.events = []
        self.writer = None

    def __enter__(self):
        self.null = open(os.devnull, "r+b")
        try:
            reader, self.writer = os.pipe()
        except OSError:
            self.null.close()
            raise
        self.original_create = self.api.create_process
        self.thread = threading.Thread(target=self.drain, args=(reader,), daemon=True)
        try:
            self.thread.start()
        except RuntimeError:
            os.close(reader)
            self.close_writer()
            self.null.close()
            raise
        self.api.create_process = self.create_process
        return self

    def __exit__(self, *_):
        self.api.create_process = self.original_create
        self.close_writer()
        self.thread.join(timeout=2)
        self.null.close()

    def close_writer(self):
        if self.writer is not None:
            os.close(self.writer)
            self.writer = None

    def drain(self, reader):
        with os.fdopen(reader, "rb") as stream:
            while line := stream.readline(4096):
                event = diagnostic_event(
                    line.rstrip(b"\r\n").decode("utf-8", errors="replace")
                )
                if event is not None and len(self.events) < 64:
                    self.events.append(event)

    def create_process(
        self,
        app,
        argv,
        process_attrs,
        thread_attrs,
        _inherit,
        flags,
        env,
        cwd,
        startup,
        process,
    ):
        import msvcrt

        class StartupInfoEx(ctypes.Structure):
            _fields_ = [("info", runner.StartupInfo), ("attributes", wintypes.LPVOID)]

        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        initialize = runner.define(
            kernel,
            "InitializeProcThreadAttributeList",
            [
                wintypes.LPVOID,
                wintypes.DWORD,
                wintypes.DWORD,
                ctypes.POINTER(ctypes.c_size_t),
            ],
        )
        update = runner.define(
            kernel,
            "UpdateProcThreadAttribute",
            [
                wintypes.LPVOID,
                wintypes.DWORD,
                ctypes.c_size_t,
                wintypes.LPVOID,
                ctypes.c_size_t,
                wintypes.LPVOID,
                ctypes.POINTER(ctypes.c_size_t),
            ],
        )
        delete = runner.define(
            kernel, "DeleteProcThreadAttributeList", [wintypes.LPVOID], None
        )
        writer = msvcrt.get_osfhandle(self.writer)
        null = msvcrt.get_osfhandle(self.null.fileno())
        size = ctypes.c_size_t()
        initialize(None, 1, 0, ctypes.byref(size))
        attributes = ctypes.create_string_buffer(wincheck(size.value))
        wincheck(initialize(attributes, 1, 0, ctypes.byref(size)))
        try:
            os.set_handle_inheritable(writer, True)
            os.set_handle_inheritable(null, True)
            handles = (wintypes.HANDLE * 2)(writer, null)
            handle_list = 0x00020002  # PROC_THREAD_ATTRIBUTE_HANDLE_LIST
            wincheck(
                update(
                    attributes,
                    0,
                    handle_list,
                    ctypes.byref(handles),
                    ctypes.sizeof(handles),
                    None,
                    None,
                )
            )
            config = StartupInfoEx()
            config.info = ctypes.cast(
                startup, ctypes.POINTER(runner.StartupInfo)
            ).contents
            config.info.cb = ctypes.sizeof(config)
            config.info.flags |= 0x0100  # STARTF_USESTDHANDLES
            config.info.std_input = config.info.std_error = null
            config.info.std_output = writer
            config.attributes = ctypes.cast(attributes, wintypes.LPVOID)
            return wincheck(
                self.original_create(
                    app,
                    argv,
                    process_attrs,
                    thread_attrs,
                    True,
                    flags | 0x00080000,  # EXTENDED_STARTUPINFO_PRESENT
                    env,
                    cwd,
                    ctypes.byref(config.info),
                    process,
                )
            )
        finally:
            delete(attributes)
            try:
                os.set_handle_inheritable(null, False)
            finally:
                self.close_writer()


def child_environment(mode, options):
    environment = {
        key: value
        for key, value in os.environ.items()
        if not key.upper().startswith(("WEBVIEW2_", "WEBRUST2_", "ASTRA_"))
    }
    environment["ASTRA_X_TAB_TRIAL"] = "servo" if mode == "servo-shared" else mode
    if mode == "servo-shared":
        environment["ASTRA_SERVO_NONINTERACTIVE"] = "1"
        if options.verify_slots:
            environment["ASTRA_SERVO_VERIFY_SLOTS"] = "1"
        if options.tab_pool:
            environment["ASTRA_SERVO_TAB_POOL"] = options.tab_pool
        if options.tab_memory:
            environment["ASTRA_SERVO_TAB_MEMORY"] = options.tab_memory
        if options.tab_report:
            environment["ASTRA_SERVO_TAB_REPORT"] = "1"
    if options.cycle:
        environment["ASTRA_SERVO_CYCLE"] = "1"
        if options.late_cycle:
            environment["ASTRA_SERVO_LATE_CYCLE"] = "1"
    if mode == "servo":
        environment["ASTRA_SERVO_ISOLATE"] = "1"
    if len(options.urls) > 1:
        environment["ASTRA_SERVO_BENCH_ALL"] = "1"
    elif options.profile_memory and mode == "webview2":
        environment["ASTRA_X_MEMORY_ONCE"] = "1"
        if options.x_diagnostic_delay:
            environment["ASTRA_X_SETTLED_ONCE"] = options.x_diagnostic_delay
    return environment


def process_rows(job, pids, metrics):
    """Read memory and a recognized image basename only after checking job membership."""
    rows = []
    kernel = metrics._kernel
    for pid in sorted(pids):
        handle = job.api.open_process(
            0x1000, False, pid
        )  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            continue
        try:
            member = wintypes.BOOL()
            if (
                not kernel.IsProcessInJob(handle, job.handle, ctypes.byref(member))
                or not member.value
            ):
                continue
            try:
                memory = servo_memory._memory_counters(
                    kernel.K32GetProcessMemoryInfo, handle
                )
            except OSError:
                memory = {}
            image_path = ctypes.create_unicode_buffer(32768)
            size = wintypes.DWORD(len(image_path))
            image = None
            if job.api.process_image(handle, 0, image_path, ctypes.byref(size)):
                basename = Path(image_path.value).name.casefold()
                image = basename if basename in IMAGE_NAMES else "other"
            rows.append(
                {
                    "pid": pid,
                    "image": image,
                    "ws_bytes": memory.get("working_set_bytes"),
                    "private_ws_bytes": memory.get("working_set_private_bytes"),
                    "private_commit_bytes": memory.get("private_commit_bytes"),
                }
            )
        finally:
            job.api.close(handle)
    return rows


def measure(job, pids, metrics, previous_cpu):
    cpu = job.cpu_sample()
    processes = process_rows(job, pids, metrics)
    measured_pids = {row["pid"] for row in processes}
    gpu = metrics._gpu
    gpu_values = gpu.sample(measured_pids)
    vram = gpu._array(counters._GPU_DEDICATED)
    shared = gpu._array(counters._GPU_SHARED)
    for row in processes:
        pid = {row["pid"]}
        row["dedicated_vram_bytes"], row["dedicated_vram_lower_bound_bytes"] = (
            counters._gpu_memory(vram, pid)
        )
        row["shared_gpu_memory_bytes"], row["shared_gpu_memory_lower_bound_bytes"] = (
            counters._gpu_memory(shared, pid)
        )
    sample = {
        "elapsed_seconds": round(cpu.at - job.started, 3),
        "cpu_percent": cpu.percent_since(previous_cpu, os.cpu_count() or 1)
        if previous_cpu
        else None,
        "expected_pids": len(pids),
        "processes": processes,
        **gpu_values,
    }
    for key in ("ws_bytes", "private_ws_bytes", "private_commit_bytes"):
        values = [row[key] for row in processes if row[key] is not None]
        sample[key] = sum(values) if len(values) == len(pids) else None
        sample[key.removesuffix("_bytes") + "_pids_measured"] = len(values)
    # Windows can charge the same shared allocation to more than one PID.
    # Keep the sum separate from the deduplicated reading and the lower bound.
    charges = [row["dedicated_vram_bytes"] for row in processes]
    sample["dedicated_process_sum_bytes"] = (
        sum(charges) if measured_pids == pids and None not in charges else None
    )
    if measured_pids != pids:
        sample["dedicated_vram_bytes"] = None
        sample["shared_gpu_memory_bytes"] = None
    return sample, cpu


def sample_summary(samples):
    summary = {}
    for field in SUMMARY_FIELDS:
        values = [sample[field] for sample in samples if sample.get(field) is not None]
        summary[field] = {
            "samples": len(values),
            "median": statistics.median(values) if values else None,
            "peak": max(values) if values else None,
        }
    return summary


def servo_slot(api, hwnd, title):
    match = SERVO_SLOT_TITLE.fullmatch(title)
    if match is None:
        # Docking removes WS_CAPTION, so GetWindowTextW may return nothing
        # for this cross-process child. Use a bounded WM_GETTEXT fallback.
        buffer = ctypes.create_unicode_buffer(64)
        flags = 0x22  # SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT
        if api.send(
            hwnd, WM_GETTEXT, len(buffer), ctypes.addressof(buffer), flags, 100, None
        ):
            match = SERVO_SLOT_TITLE.fullmatch(buffer.value)
    return int(match[1]) if match else None


def snapshot_windows(job, pids, servo_pids=None):
    """Read relevant owned window classes. Handles and title markers stay in memory."""
    api = job.api
    user = ctypes.WinDLL("user32", use_last_error=True)
    enum_child = runner.define(
        user, "EnumChildWindows", [wintypes.HWND, api.callback, wintypes.LPARAM]
    )
    ancestor = runner.define(
        user, "GetAncestor", [wintypes.HWND, wintypes.UINT], wintypes.HWND
    )
    get_prop = runner.define(
        user, "GetPropW", [wintypes.HWND, wintypes.LPCWSTR], wintypes.HANDLE
    )
    rows = []

    def record(hwnd, pid, window_class, parent):
        bounds = api.bounds(hwnd)
        if bounds is None:
            return
        title = api.title(hwnd)
        row = {
            "hwnd": hwnd,
            "pid": pid,
            "class": window_class,
            "parent": parent,
            "visible_style": bool(api.visible(hwnd)),
            "width": bounds[2],
            "height": bounds[3],
            "unsupported_marker": bool(UNSUPPORTED.search(title)),
            "x_title_marker": bool(X_TITLE.search(title)) or title.casefold() == "x",
        }
        if window_class == SERVO_PLAYER:
            row["servo_slot"] = servo_slot(api, hwnd, title)
            for tag in ("TestWrite", "TestRead", "TestSource", "TestPixel"):
                row[tag] = bool(get_prop(hwnd, "WebRust2." + tag))
            row["content_ready"] = bool(get_prop(hwnd, "WebRust2.ContentReady"))
            row["pooled_present"] = bool(get_prop(hwnd, "WebRust2.PooledPresent"))
            row["x_load_complete"] = bool(get_prop(hwnd, "WebRust2.XLoadComplete"))
            if get_prop(hwnd, "WebRust2.Runtimes"):
                row["allocation_report"] = {
                    k: get_prop(hwnd, "WebRust2." + k)
                    for k in (
                        "Runtimes",
                        "JsMalloc",
                        "JsNonHeap",
                        "JsUsed",
                        "JsUnused",
                        "JsAdmin",
                        "HttpCache",
                        "Images",
                        "RenderImages",
                        "Dom",
                        "Layout",
                        "HeapLive",
                        "HeapCommit",
                    )
                }
        rows.append(row)

    @api.callback
    def child(hwnd, _):
        pid = api.pid(hwnd)
        if pid in pids:
            window_class = api.class_name(hwnd)
            if servo_pids is None and window_class in WEBVIEW_CLASSES:
                record(hwnd, pid, window_class, ancestor(hwnd, 1))
            elif servo_pids is not None:
                if pid in servo_pids and window_class == SERVO_PLAYER:
                    record(hwnd, pid, window_class, ancestor(hwnd, 1))
                elif (
                    pid == job.process.pid
                    and window_class.casefold() == SERVO_CONTAINER
                ):
                    record(hwnd, pid, SERVO_CONTAINER, ancestor(hwnd, 1))
        return True

    @api.callback
    def top(hwnd, _):
        if api.pid(hwnd) == job.process.pid and api.class_name(hwnd) == FRAME_CLASS:
            record(hwnd, job.process.pid, FRAME_CLASS, None)
            enum_child(hwnd, child, 0)
        return True

    wincheck(api.enum_windows(top, 0))
    return rows


def webview_widget_evidence(root_pid, sample, windows, expected_tabs, visited=None):
    """Count attached WebView2 surfaces and verify one job-owned X surface is visible."""
    frames = [
        row
        for row in windows
        if row["pid"] == root_pid
        and row["class"] == FRAME_CLASS
        and row["parent"] is None
        and row["visible_style"]
        and row["x_title_marker"]
        and not row["unsupported_marker"]
    ]
    frame_handles = {row["hwnd"] for row in frames}
    hosts = {row["pid"] for row in sample["processes"] if row["image"] == WEBVIEW_IMAGE}
    wrappers = {
        row["hwnd"]
        for row in windows
        if row["pid"] == root_pid
        and row["class"] == WEBVIEW_WRAPPER
        and row["parent"] in frame_handles
    }
    controllers = {
        row["hwnd"]: row
        for row in windows
        if row["pid"] in hosts
        and row["class"] == WEBVIEW_CONTROLLER
        and row["parent"] in wrappers
        and row["x_title_marker"]
        and not row["unsupported_marker"]
    }
    widgets = [
        row
        for row in windows
        if row["pid"] in hosts
        and row["class"] == WEBVIEW_WIDGET
        and row["parent"] in controllers
        and row["width"] > 0
        and row["height"] > 0
    ]
    visible_count = sum(
        row["visible_style"] and controllers[row["parent"]]["visible_style"]
        for row in widgets
    )
    # Chromium can retire a hidden render widget after switching away.
    # In cycle mode require the exact same eight controllers that each
    # displayed a live widget during the traversal to still be attached.
    complete = len(widgets) == expected_tabs and {
        row["parent"] for row in widgets
    } == set(controllers)
    matched = set(controllers) == set(visited) if visited is not None else None
    return {
        "elapsed_seconds": sample["elapsed_seconds"],
        "x_frame_count": len(frames),
        "x_controller_count": len(controllers),
        "render_widget_count": len(widgets),
        "visible_render_widget_count": visible_count,
        "all_widgets_attached": complete,
        "matches_visited_controllers": matched,
        "widget_owner_pids": sorted({row["pid"] for row in widgets}),
        "ready": (
            len(frames) == 1
            and len(controllers) == expected_tabs
            and (matched if visited is not None else complete)
            and visible_count == 1
        ),
    }


def read_session_rows(profile, kinds):
    database = profile / "data" / "profiles" / "Default" / "session.sqlite3"
    if not database.is_file():
        return None
    placeholders = ", ".join("?" for _ in kinds)
    with closing(
        sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)
    ) as connection:
        return [
            (kind, json.loads(payload))
            for kind, payload in connection.execute(
                f"SELECT kind, payload FROM session_rows WHERE kind IN ({placeholders})",
                kinds,
            )
        ]


def webview_navigation_history(profile, launch_urls):
    """Count successful requested pages in the closed disposable profile."""
    try:
        records = read_session_rows(profile, (4, 11))
        if records is None:
            return {"status": "unavailable"}
        successful = {
            record["url"]
            for kind, record in records
            if kind == 11 and record.get("url")
        }
        tabs = [
            record["url"] for kind, record in records if kind == 4 and record.get("url")
        ]
        parsed_tabs = [urlsplit(url) for url in tabs]
        x_count = sum(
            url.scheme == "https" and url.hostname == "x.com" for url in parsed_tabs
        )
    except (sqlite3.Error, ValueError, OSError) as error:
        return {"status": "unavailable", "error_type": type(error).__name__}

    return {
        "status": "observed",
        "persisted_tab_count": len(tabs),
        "persisted_x_tab_count": x_count,
        "successful_navigation_count": len(successful),
        "successful_requested_navigation_count": len(
            successful.intersection(launch_urls)
        ),
        "unique_successful_final_tab_count": len(successful.intersection(tabs)),
    }


def webview_workload_validation(history, widget_samples, expected_tabs):
    history_ready = (
        history.get("status") == "observed"
        and history["successful_requested_navigation_count"] == expected_tabs
        and history["persisted_tab_count"] == expected_tabs
        and history["persisted_x_tab_count"] == expected_tabs
    )
    widgets_ready = len(widget_samples) >= 2 and all(
        sample["ready"] for sample in widget_samples
    )
    return {
        "ready": history_ready and widgets_ready,
        "method": "navigation_history_and_live_webview_widgets",
        "history_ready": history_ready,
        "widget_samples_ready": widgets_ready,
    }


def docked_servo_pids(events, pids):
    return sorted(
        {
            event["pid"] for event in events if event["event"] == "servo_docked"
        }.intersection(pids)
    )


def shared_servo_evidence(root_pid, sample, windows, events, servo_pids, expected_tabs):
    frame_handles = {
        row["hwnd"]
        for row in windows
        if row["pid"] == root_pid
        and row["class"] == FRAME_CLASS
        and row["parent"] is None
        and row["visible_style"]
    }
    containers = {
        row["hwnd"]
        for row in windows
        if row["pid"] == root_pid
        and row["class"] == SERVO_CONTAINER
        and row["parent"] in frame_handles
    }
    players = {
        row["hwnd"]: row
        for row in windows
        if row["pid"] in servo_pids
        and row["class"] == SERVO_PLAYER
        and row["parent"] in containers
        and row["width"] > 0
        and row["height"] > 0
    }
    live_docks = {
        (row["pid"], row["servo_slot"])
        for row in players.values()
        if row["servo_slot"] is not None
    }
    reported_docks = {
        (event["pid"], event["slot"])
        for event in events
        if event["event"] == "servo_docked" and event.get("slot", 0) > 0
    }
    occupied_containers = {row["parent"] for row in players.values()}
    visible_count = sum(row["visible_style"] for row in players.values())
    identity = {
        (row["pid"], row["servo_slot"], hwnd, row["parent"])
        for hwnd, row in players.items()
    }
    return {
        "elapsed_seconds": sample["elapsed_seconds"],
        "servo_job_pids": sorted(servo_pids),
        "servo_attached_job_pids": sorted({pid for pid, _ in live_docks}),
        "servo_docked_slots": sorted(slot for _, slot in live_docks),
        "content_ready": sum(
            row.get("content_ready", False) for row in players.values()
        ),
        "missing_probe_slots": [
            row["servo_slot"]
            for row in players.values()
            if row.get("TestRead") and not row.get("TestPixel")
        ],
        "slot_checks": {
            tag: sum(row.get(tag, False) for row in players.values())
            for tag in ("TestWrite", "TestRead", "TestSource", "TestPixel")
        },
        "pooled_presents": sum(
            row.get("pooled_present", False) for row in players.values()
        ),
        "completed_x_loads": sum(
            row.get("x_load_complete", False) for row in players.values()
        ),
        "allocation_report": next(
            (
                row["allocation_report"]
                for row in players.values()
                if "allocation_report" in row
            ),
            None,
        ),
        "docked_window_count": len(players),
        "occupied_container_count": len(occupied_containers),
        "visible_docked_window_count": visible_count,
        "docks_match_diagnostics": live_docks == reported_docks,
        "ready": (
            len(frame_handles) == len(servo_pids) == visible_count == 1
            and len(players)
            == len(occupied_containers)
            == len(live_docks)
            == expected_tabs
            and live_docks == reported_docks
        ),
    }, identity


def servo_tab_persistence(profile, launch_urls):
    try:
        records = read_session_rows(profile, (4,))
        if records is None:
            return {"status": "unavailable"}
        ids = {record["id"] for _, record in records}
        urls = {record["url"] for _, record in records}
    except (sqlite3.Error, ValueError, OSError, TypeError, KeyError) as error:
        return {"status": "unavailable", "error_type": type(error).__name__}
    return {
        "status": "observed",
        "persisted_tab_count": len(records),
        "persisted_distinct_tab_count": len(ids),
        "persisted_requested_url_count": len(urls.intersection(launch_urls)),
        "ready": len(records) == len(ids) == len(launch_urls)
        and urls == set(launch_urls),
    }


def read_memory_profile(job, metrics, pid):
    handle = job.api.open_process(
        0x1000, False, pid
    )  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return {"status": "unavailable", "pid": pid}
    try:
        member = wintypes.BOOL()
        if (
            not metrics._kernel.IsProcessInJob(handle, job.handle, ctypes.byref(member))
            or not member.value
        ):
            return {"status": "unavailable", "pid": pid}
        # Keep the verified process object alive while the profiler opens its own handle.
        return {"status": "profiled", "pid": pid, "details": servo_memory.profile(pid)}
    except (OSError, RuntimeError) as error:
        return {
            "status": "unavailable",
            "pid": pid,
            "error_type": type(error).__name__,
            "winerror": getattr(error, "winerror", None),
        }
    finally:
        job.api.close(handle)


def profile_page_renderer(job, metrics, events, mode):
    kind = "servo_docked" if mode == "servo" else "x_main_renderer"
    pids = {event["pid"] for event in events if event["event"] == kind}.intersection(
        job.pids()
    )
    if len(pids) != 1:
        return {"status": "unavailable", "observed_live_renderer_pids": sorted(pids)}
    return read_memory_profile(job, metrics, pids.pop())


def servo_executable_images(job, metrics, pids):
    image_rows = []
    for pid in pids:
        profile = read_memory_profile(job, metrics, pid)
        details = profile.pop("details", {})
        profile["image"] = details.get("by_image_module", {}).get(SERVO_IMAGE)
        image_rows.append(profile)
    return image_rows


def collect_samples(options, mode, job, metrics, output, report):
    samples = report["samples"] = []
    evidence = report["widget_samples" if mode == "webview2" else "servo_samples"] = []
    deadline = job.started + options.settle
    previous_cpu = None
    if mode in ("servo-shared", "webview2") and options.cycle:
        ids = {}
        transitions = report["slot_transitions"] = []
        time.sleep(max(0, job.started + 6 - time.perf_counter()))
        while time.perf_counter() < deadline:
            pids = set(job.pids())
            hosts = set(docked_servo_pids(output.events, pids))
            if mode == "webview2":
                rows = snapshot_windows(job, pids)
                visible = {
                    r["hwnd"]
                    for r in rows
                    if r["class"] == WEBVIEW_CONTROLLER and r["visible_style"]
                }
                active = [
                    ids.setdefault(r["parent"], len(ids) + 1)
                    for r in rows
                    if r["class"] == WEBVIEW_WIDGET
                    and r["visible_style"]
                    and r["width"] > 0
                    and r["height"] > 0
                    and r["parent"] in visible
                ]
            elif len(hosts) == 1:
                rows = snapshot_windows(job, pids, hosts)
                if options.late_cycle and time.perf_counter() < job.started + 23:
                    report["x_load_markers_before_cycle"] = sum(
                        row.get("x_load_complete", False) for row in rows
                    )
                active = [
                    row["servo_slot"]
                    for row in rows
                    if row["class"] == SERVO_PLAYER
                    and row["visible_style"]
                    and row.get("servo_slot")
                ]
            else:
                active = []
            if len(active) == 1 and (not transitions or transitions[-1] != active[0]):
                transitions.append(active[0])
            time.sleep(0.15)
    initial_docks = None
    expected_tabs = len(options.urls)
    for _ in range(1 + int(options.seconds / options.interval)):
        time.sleep(max(0, deadline - time.perf_counter()))
        pids = set(job.pids())
        if job.process.pid not in pids:
            report["root_exited_during_sample"] = True
            break
        sample, previous_cpu = measure(job, pids, metrics, previous_cpu)
        samples.append(sample)
        if mode == "webview2":
            windows = snapshot_windows(job, pids)
            evidence.append(
                webview_widget_evidence(
                    job.process.pid,
                    sample,
                    windows,
                    expected_tabs,
                    ids if options.cycle else None,
                )
            )
        elif mode == "servo-shared":
            servo_pids = {
                row["pid"] for row in sample["processes"] if row["image"] == SERVO_IMAGE
            }
            windows = snapshot_windows(job, pids, servo_pids)
            docks, identity = shared_servo_evidence(
                job.process.pid,
                sample,
                windows,
                output.events,
                servo_pids,
                expected_tabs,
            )
            if initial_docks is None:
                initial_docks = identity
            docks["matches_initial_docks"] = identity == initial_docks
            evidence.append(docks)
        else:
            live = docked_servo_pids(output.events, pids)
            evidence.append(
                {
                    "elapsed_seconds": sample["elapsed_seconds"],
                    "servo_attached_job_pids": live,
                    "ready": len(live) == expected_tabs,
                }
            )
        deadline += options.interval


def run_mode(options, mode, desktop, report):
    profile = runner.disposable_profile()
    try:
        api = runner.Windows()
        desktop, handle = desktop
        enum = runner.define(
            ctypes.WinDLL("user32", use_last_error=True),
            "EnumDesktopWindows",
            [wintypes.HANDLE, api.callback, wintypes.LPARAM],
        )

        def station_windows(callback, arg):
            return enum(handle, callback, arg)

        api.enum_windows = station_windows
        # A noninteractive desktop is hidden by definition. Check WS_VISIBLE
        # for the entire child chain through the root Astra frame instead.
        user = ctypes.WinDLL("user32", use_last_error=True)
        style = runner.define(
            user, "GetWindowLongW", [wintypes.HWND, ctypes.c_int], ctypes.c_long
        )
        parent = runner.define(
            user, "GetAncestor", [wintypes.HWND, wintypes.UINT], wintypes.HWND
        )

        def shown(hwnd):
            for _ in range(20):
                if not hwnd or not style(hwnd, -16) & 0x10000000:
                    return False
                if api.class_name(hwnd) == FRAME_CLASS:
                    return True
                hwnd = parent(hwnd, 1)
            return False

        api.visible = shown
        environment = child_environment(mode, options)
        argv = [
            str(options.exe),
            "--data-dir",
            str(profile / "data"),
            "--no-first-run",
            "--no-restore",
            "--size",
            "1280x800",
            *options.urls,
        ]
        with (
            DiagnosticOutput(api) as output,
            runner.Job(api, argv, environment, desktop=desktop) as job,
            counters.WindowsMetrics() as metrics,
        ):
            report["root_pid"] = job.process.pid
            report["diagnostics"] = output.events
            collect_samples(options, mode, job, metrics, output, report)
            if mode != "webview2" and len(options.urls) > 1:
                pids = docked_servo_pids(output.events, set(job.pids()))
                report["servo_executable_images"] = servo_executable_images(
                    job, metrics, pids
                )
            if options.regions:
                # Measure after the timed interval. Never log page contents,
                # command lines, file names or paths from process mappings.
                regions = report["resident_regions"] = []
                for proc in (
                    report["samples"][-1]["processes"] if report["samples"] else []
                ):
                    data = read_memory_profile(job, metrics, proc["pid"])
                    details = data.pop("details", {})
                    regions.append(
                        {
                            "image": proc["image"],
                            "pid": proc["pid"],
                            "status": data["status"],
                            "by_type_and_protection": details.get(
                                "by_type_and_protection", {}
                            ),
                        }
                    )
            if options.profile_memory:
                report["renderer_memory_profile"] = profile_page_renderer(
                    job, metrics, output.events, mode
                )

            frame = next(
                (
                    window
                    for window in api.windows({job.process.pid})
                    if api.class_name(window) == FRAME_CLASS
                ),
                None,
            )
            # Close only the Astra root frame enumerated on the hidden desktop.
            report["graceful_close"] = bool(
                frame
                and api.pid(frame) == job.process.pid
                and job.post_owned(frame, WM_CLOSE)
                and runner.wait_for(lambda: job.process.pid not in job.pids(), 8)
            )

            # A WebView2 utility may outlive Astra. Track it separately from
            # root shutdown and keep cleanup inside the disposable job.
            report["job_quiescent_before_cleanup"] = runner.wait_for(
                lambda: not job.pids(), 2
            )
        expected_tabs = len(options.urls)
        seq = report.get("slot_transitions", [])
        cycle_ok = not options.cycle or (
            len(seq) == expected_tabs + 1
            and len(set(seq)) == expected_tabs
            and seq[0] == seq[-1]
        )
        if mode == "webview2":
            history = (
                webview_navigation_history(profile, options.urls)
                if report["graceful_close"]
                else {}
            )
            report["webview_navigation_history"] = history
            report["workload_validation"] = webview_workload_validation(
                history,
                report["widget_samples"],
                expected_tabs,
            )
            if options.cycle:
                report["workload_validation"]["method"] = (
                    "navigation_history_and_same_visited_controllers"
                )
                report["workload_validation"]["cycle_verified"] = cycle_ok
                report["workload_validation"]["ready"] &= cycle_ok
        elif mode == "servo-shared":
            persistence = (
                servo_tab_persistence(profile, options.urls)
                if report["graceful_close"]
                else {"status": "unavailable"}
            )
            report["servo_tab_persistence"] = persistence
            evidence = report["servo_samples"]
            live_docks_ready = len(evidence) >= 2 and all(
                sample["ready"] and sample["matches_initial_docks"]
                for sample in evidence
            )
            report["workload_validation"] = {
                "ready": live_docks_ready
                and (
                    not options.late_cycle
                    or (
                        report.get("x_load_markers_before_cycle") == expected_tabs
                        and evidence[-1]["content_ready"] == expected_tabs
                    )
                )
                and (
                    not options.verify_slots
                    or all(
                        n == expected_tabs for n in evidence[-1]["slot_checks"].values()
                    )
                )
                and (
                    options.tab_pool not in ("both", "gpu")
                    or evidence[-1]["pooled_presents"] == expected_tabs
                )
                and (
                    not options.tab_pool
                    or evidence[-1]["completed_x_loads"] == expected_tabs
                )
                and persistence.get("ready", False)
                and cycle_ok,
                "cycle_verified": cycle_ok if options.cycle else None,
                "method": "stable_shared_servo_windows_and_persisted_tabs",
                "live_docks_ready": live_docks_ready,
                "persistence_ready": persistence.get("ready", False),
                "all_reported_x_load_complete": live_docks_ready
                and evidence[-1]["completed_x_loads"] == expected_tabs,
                "document_completion_verified": False,
            }
        else:
            evidence = report["servo_samples"]
            report["workload_validation"] = {
                "ready": len(evidence) >= 2
                and all(sample["ready"] for sample in evidence),
                "method": "servo_docking",
                "document_completion_verified": False,
            }
        report["summary"] = sample_summary(report["samples"])
        sampled_all = len(report["samples"]) == 1 + int(
            options.seconds / options.interval
        )
        report["status"] = "sampled" if sampled_all else "incomplete"
    finally:
        report["disposable_directory_removed"] = runner.remove_profile(profile)


def parse_options():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--exe", type=Path, required=True, help="Astra executable to run."
    )
    parser.add_argument("--out", type=Path, required=True, help="New JSON report path.")
    parser.add_argument(
        "--mode",
        action="append",
        choices=("servo", "servo-shared", "webview2"),
        help="Engine to measure. Defaults to isolated Servo and WebView2.",
    )
    parser.add_argument("--workload", choices=WORKLOADS, default="x-eight")
    parser.add_argument(
        "--profile-memory",
        action="store_true",
        help="Profile the identified X Home process after sampling.",
    )
    parser.add_argument(
        "--x-diagnostic-delay",
        choices=("1", "aged"),
        help="Use Astra's 24- or 72-second attribution probe for WebView2 memory profiles.",
    )
    parser.add_argument(
        "--late-cycle",
        action="store_true",
        help="Begin switching at 24 seconds, after initial loading.",
    )
    parser.add_argument("--verify-slots", action="store_true")
    parser.add_argument("--tab-pool", choices=("script", "gpu", "both"))
    parser.add_argument("--tab-memory", choices=("baseline", "balanced", "lean"))
    parser.add_argument(
        "--tab-report",
        action="store_true",
        help="Request one aggregate Servo allocation report. Profile separately from timing runs.",
    )
    parser.add_argument(
        "--cycle",
        action="store_true",
        help="Cycle eight WebView2 or shared Servo tabs and check their native visibility before sampling.",
    )
    parser.add_argument(
        "--regions",
        action="store_true",
        help="Classify private resident memory by region after sampling each job.",
    )
    parser.add_argument("--settle", type=float)
    parser.add_argument("--seconds", type=float, default=4)
    parser.add_argument("--interval", type=float, default=1)
    options = parser.parse_args()
    options.urls = WORKLOADS[options.workload]
    if options.settle is None:
        options.settle = 12 if options.workload == "x-home" else 21
        if options.x_diagnostic_delay:
            options.settle = 26 if options.x_diagnostic_delay == "1" else 74
    if options.workload != "x-home" and options.profile_memory:
        parser.error("--profile-memory requires --workload x-home")
    if "servo-shared" in (options.mode or ()) and options.workload != "x-public":
        parser.error("--mode servo-shared requires --workload x-public")
    if options.x_diagnostic_delay and not options.profile_memory:
        parser.error("--x-diagnostic-delay requires --profile-memory")
    if options.late_cycle and (not options.cycle or options.settle < 33):
        parser.error("--late-cycle requires --cycle and --settle 33 or greater")
    if options.verify_slots and (
        options.settle < 43
        or not options.late_cycle
        or options.tab_pool != "both"
        or options.mode != ["servo-shared"]
    ):
        parser.error(
            "--verify-slots requires --settle >=43 --late-cycle --tab-pool both and only servo-shared"
        )
    if options.tab_pool and not options.cycle:
        parser.error("--tab-pool requires --cycle")
    if (
        options.tab_memory or options.tab_report or options.tab_pool
    ) and "servo-shared" not in (options.mode or ()):
        parser.error("Shared host diagnostics require --mode servo-shared")
    if options.cycle and (
        options.workload != "x-public" or not options.mode or "servo" in options.mode
    ):
        parser.error(
            "--cycle requires x-public and explicit webview2 or servo-shared modes"
        )
    if sys.platform != "win32" or ctypes.sizeof(wintypes.HANDLE) != 8:
        parser.error("use 64-bit Python on Windows")
    if not options.exe.is_file() or options.exe.name.casefold() != "astra.exe":
        parser.error("--exe must identify an existing astra.exe")
    if options.out.exists() or not options.out.parent.is_dir():
        parser.error("--out must be a new file in an existing directory")
    if not (
        math.isfinite(options.settle)
        and 0 <= options.settle <= 90
        and math.isfinite(options.seconds)
        and 1 <= options.seconds <= 30
        and math.isfinite(options.interval)
        and 1 <= options.interval <= options.seconds
    ):
        parser.error(
            "require settle 0–90 seconds, run 1–30 seconds and interval 1 second or longer"
        )
    options.exe = options.exe.resolve()
    return options


def main():
    options = parse_options()
    with options.exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {
        "format": 3,
        "workload": options.workload,
        "verify_slots": options.verify_slots,
        "tab_pool": options.tab_pool,
        "tab_memory": options.tab_memory,
        "tab_report": options.tab_report,
        "cycle": options.cycle,
        "late_cycle": options.late_cycle,
        "expected_tabs": len(options.urls),
        "exe_sha256": digest,
        "desktop": "noninteractive_station",
        "viewport": [1280, 800],
        "logical_cpus": os.cpu_count(),
        "settle_seconds": options.settle,
        "window_seconds": options.seconds,
        "sample_interval_seconds": options.interval,
        "metric_notes": [
            "CPU is Windows Job Object kernel plus user time divided by all logical CPUs.",
            "Raw working-set sums can include pages mapped by multiple processes.",
            "Dedicated process sums may count shared allocations more than once.",
            "Dedicated and shared GPU memory may have only a lower bound when allocations are shared.",
            "WebView2 validation combines successful launch history after close with live owned tab widgets.",
            "A WebView2 widget owner is a window host; it does not identify the Chromium script renderer.",
            "Servo attachment establishes a live docked runtime. X load markers record Servo LoadStatus::Complete with an X URL, which can include error pages or login prompts.",
            "Shared Servo requires stable docked windows in one verified process and all requested tabs persisted at close.",
        ],
        "runs": [],
    }
    runs = report["runs"]
    for mode in options.mode or ("servo", "webview2"):
        result = {"mode": mode, "status": "incomplete"}
        runs.append(result)
        try:
            on_private_desktop(lambda desktop: run_mode(options, mode, desktop, result))
        except (OSError, RuntimeError) as error:
            result["error_type"] = type(error).__name__
            if getattr(error, "winerror", None) is not None:
                result["winerror"] = error.winerror

    with options.out.open("x", encoding="utf-8") as file:
        json.dump(report, file, indent=2)
        file.write("\n")
    print("Benchmark report written.")
    passed = all(
        result["status"] == "sampled"
        and all(sample["private_ws_bytes"] is not None for sample in result["samples"])
        and result.get("graceful_close")
        and result.get("disposable_directory_removed")
        and result.get("workload_validation", {}).get("ready")
        and (
            not options.profile_memory
            or result.get("renderer_memory_profile", {}).get("status") == "profiled"
        )
        for result in runs
    )
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
