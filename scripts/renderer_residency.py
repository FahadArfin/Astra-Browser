"""Sample a live Astra WebView2 renderer's private working set on Windows.

Usage: python scripts/renderer_residency.py PID
"""

import argparse
import ctypes
from ctypes import wintypes as w
import json
import subprocess
import sys
import time


PROCESS_QUERY_INFORMATION = 0x0400
STILL_ACTIVE = 259
MEM_COMMIT = 0x1000
MEM_PRIVATE = 0x20000
MEM_MAPPED = 0x40000
MEM_IMAGE = 0x1000000
WS_VALID = 1
WS_SHARED = 1 << 15
EXECUTE = {0x10, 0x20, 0x40, 0x80}
DATA = {0x01, 0x02, 0x04, 0x08}
BATCH_PAGES = 16384
MAX_PAGES = 2097152
MAX_SECONDS = 2.0


class SystemInfo(ctypes.Structure):
    _fields_ = [
        ("processor", w.DWORD),
        ("page_size", w.DWORD),
        ("min_address", ctypes.c_void_p),
        ("max_address", ctypes.c_void_p),
        ("processor_mask", ctypes.c_size_t),
        ("processor_count", w.DWORD),
        ("processor_type", w.DWORD),
        ("allocation_granularity", w.DWORD),
        ("processor_level", w.WORD),
        ("processor_revision", w.WORD),
    ]


class Region(ctypes.Structure):
    _fields_ = [
        ("base_address", ctypes.c_void_p),
        ("allocation_base", ctypes.c_void_p),
        ("allocation_protect", w.DWORD),
        ("partition_id", w.WORD),
        ("size", ctypes.c_size_t),
        ("state", w.DWORD),
        ("protect", w.DWORD),
        ("kind", w.DWORD),
    ]


class WorkingSetPage(ctypes.Structure):
    _fields_ = [("address", ctypes.c_void_p), ("attributes", ctypes.c_size_t)]


class Windows:
    def __init__(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)

        def bind(name, result, *arguments):
            function = getattr(kernel, name)
            function.restype = result
            function.argtypes = arguments
            return function

        self.open_process = bind("OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        self.close_handle = bind("CloseHandle", w.BOOL, w.HANDLE)
        self.get_exit_code = bind("GetExitCodeProcess", w.BOOL, w.HANDLE, ctypes.POINTER(w.DWORD))
        self.is_wow64 = bind("IsWow64Process", w.BOOL, w.HANDLE, ctypes.POINTER(w.BOOL))
        self.virtual_query = bind(
            "VirtualQueryEx", ctypes.c_size_t, w.HANDLE, ctypes.c_void_p,
            ctypes.POINTER(Region), ctypes.c_size_t,
        )
        self.query_working_set = bind("K32QueryWorkingSetEx", w.BOOL, w.HANDLE, ctypes.c_void_p, w.DWORD)
        self.system = SystemInfo()
        bind("GetNativeSystemInfo", None, ctypes.POINTER(SystemInfo))(ctypes.byref(self.system))


def verify_renderer(pid):
    # Check only ownership and role metadata. The child prints no process data.
    command = f"$targetId = {pid}\n" + r"""
$ErrorActionPreference = 'Stop'
$child = Get-CimInstance Win32_Process -Filter "ProcessId=$targetId"
if (!$child -or $child.Name -ne 'msedgewebview2.exe' -or
    $child.CommandLine -notmatch '(?:^|\s)--type=renderer(?:\s|$)') { exit 1 }
for ($depth = 0; $depth -lt 8; $depth++) {
    $parentId = $child.ParentProcessId
    $parent = Get-CimInstance Win32_Process -Filter "ProcessId=$parentId"
    if (!$parent -or $parent.CreationDate -gt $child.CreationDate) { exit 1 }
    if ($parent.Name -eq 'astra.exe' -and $depth -gt 0) { exit 0 }
    if ($parent.Name -ne 'msedgewebview2.exe') { exit 1 }
    $child = $parent
}
exit 1
"""
    try:
        result = subprocess.run(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    except (OSError, subprocess.TimeoutExpired):
        raise SystemExit("Could not verify Astra renderer ownership via Windows process metadata.") from None
    if result.returncode:
        raise SystemExit("PID could not be verified as a live Astra WebView2 renderer.")


def category(kind, protect):
    if kind == MEM_IMAGE:
        return "image"
    if kind == MEM_MAPPED:
        return "mapped"
    if kind == MEM_PRIVATE:
        base_protection = protect & 0xff
        if base_protection in EXECUTE:
            return "private_executable"
        if base_protection in DATA:
            return "private_data"
    return "other"


def snapshot(windows, handle, pid):
    totals = dict.fromkeys(("image", "mapped", "private_executable", "private_data", "other"), 0)
    start = time.perf_counter()
    page_size = windows.system.page_size
    pages = (WorkingSetPage * BATCH_PAGES)()
    entry_size = ctypes.sizeof(WorkingSetPage)
    region = Region()
    region_size = ctypes.sizeof(region)
    cursor = windows.system.min_address
    queried = resident = 0
    status = "complete"

    while cursor <= windows.system.max_address:
        if time.perf_counter() - start >= MAX_SECONDS:
            status = "time_limit"
            break
        if windows.virtual_query(handle, cursor, ctypes.byref(region), region_size) != region_size:
            raise ctypes.WinError(ctypes.get_last_error())
        end = (region.base_address or 0) + region.size
        if end <= cursor or end % page_size:
            raise SystemExit("Windows returned an invalid virtual memory region.")
        if region.state != MEM_COMMIT:
            cursor = end
            continue
        count = min((end - cursor) // page_size, BATCH_PAGES, MAX_PAGES - queried)
        if not count:
            status = "page_limit"
            break
        for index in range(count):
            pages[index].address = cursor + index * page_size
        if not windows.query_working_set(handle, pages, count * entry_size):
            raise ctypes.WinError(ctypes.get_last_error())
        bucket = category(region.kind, region.protect)
        private = 0
        for index in range(count):
            flags = pages[index].attributes
            if flags & WS_VALID:
                resident += 1
                if not flags & WS_SHARED:
                    private += 1

        totals[bucket] += private * page_size
        cursor += count * page_size
        queried += count

    return {
        "pid": pid,
        "status": status,
        "sample_duration_ms": round((time.perf_counter() - start) * 1000),
        "committed_pages_queried": queried,
        "resident_bytes_observed": resident * page_size,
        "private_resident_bytes_observed": sum(totals.values()),
        "private_resident_bytes_by_region": totals,
        "method": "VirtualQueryEx committed regions and QueryWorkingSetEx valid, nonshareable pages",
        "coverage": "Sequential live sample. Region type includes copy-on-write image and mapped pages.",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pid", type=int, help="live Astra WebView2 renderer process ID")
    args = parser.parse_args()
    if not 0 < args.pid <= 0xffffffff:
        parser.error("PID must be a positive Windows process ID")
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8:
        parser.error("64-bit Windows Python is required")

    windows = Windows()
    handle = windows.open_process(PROCESS_QUERY_INFORMATION, False, args.pid)
    try:
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())
        verify_renderer(args.pid)
        wow64 = w.BOOL()
        if not windows.is_wow64(handle, ctypes.byref(wow64)):
            raise ctypes.WinError(ctypes.get_last_error())
        if wow64.value:
            raise SystemExit("The renderer must use a native 64-bit address space.")
        reading = snapshot(windows, handle, args.pid)
        exit_code = w.DWORD()
        if not windows.get_exit_code(handle, ctypes.byref(exit_code)):
            raise ctypes.WinError(ctypes.get_last_error())
        if exit_code.value != STILL_ACTIVE:
            raise SystemExit("The renderer exited during the sample.")
    except OSError as error:
        raise SystemExit(f"Windows could not sample this process (error {error.winerror}).") from None
    finally:
        if handle:
            windows.close_handle(handle)
    print(json.dumps(reading, indent=2))


if __name__ == "__main__":
    main()
