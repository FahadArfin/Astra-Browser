"""Profile a local Windows benchmark process by PID using 64-bit Python.

Run python benchmarks/servo_memory.py PID while the target is still running.
The JSON report contains byte counts and executable image basenames.
Mapped data filenames, process memory contents, and addresses are omitted.

The scan is sequential, so working-set figures can change during collection.
Private resident pages have the Shared flag clear. Shareable resident pages
have that flag set, and shared_with_others counts the subset with a reported
share count of at least two. Large pages have their own resident byte count.
Virtual committed bytes include mapped regions. Windows provides the process
private commit counter separately. Heap and stack bytes remain unattributed.
"""

import argparse
import ctypes as ct
from ctypes import wintypes as wt
import json
import mmap
import ntpath
import os


MEM_COMMIT = 0x1000
MEM_IMAGE = 0x1000000
MEM_MAPPED = 0x40000
MEM_PRIVATE = 0x20000
PROCESS_QUERY_INFORMATION = 0x0400
PROCESS_VM_READ = 0x0010
ERROR_INVALID_PARAMETER = 87
VALID = 1 << 0
SHARE_COUNT_SHIFT = 1
SHARE_COUNT_MASK = 0b111
SHARED = 1 << 15
LARGE_PAGE = 1 << 23
PAGES_PER_QUERY = 32768

MEMORY_TYPES = {
    MEM_IMAGE: "MEM_IMAGE",
    MEM_MAPPED: "MEM_MAPPED",
    MEM_PRIVATE: "MEM_PRIVATE",
}
PROTECTIONS = {
    0x01: "PAGE_NOACCESS",
    0x02: "PAGE_READONLY",
    0x04: "PAGE_READWRITE",
    0x08: "PAGE_WRITECOPY",
    0x10: "PAGE_EXECUTE",
    0x20: "PAGE_EXECUTE_READ",
    0x40: "PAGE_EXECUTE_READWRITE",
    0x80: "PAGE_EXECUTE_WRITECOPY",
}
IMAGE_EXTENSIONS = (".exe", ".dll", ".pyd", ".drv", ".ocx")
PROTECTION_MODIFIERS = {
    0x100: "PAGE_GUARD",
    0x200: "PAGE_NOCACHE",
    0x400: "PAGE_WRITECOMBINE",
    0x40000000: "PAGE_TARGETS_INVALID",
}


class SystemInfo(ct.Structure):
    _fields_ = [
        ("processor_description", wt.DWORD),
        ("page_size", wt.DWORD),
        ("minimum_address", ct.c_void_p),
        ("maximum_address", ct.c_void_p),
        ("active_processor_mask", ct.c_size_t),
        ("processor_count", wt.DWORD),
        ("processor_type", wt.DWORD),
        ("allocation_granularity", wt.DWORD),
        ("processor_level", wt.WORD),
        ("processor_revision", wt.WORD),
    ]


class Region(ct.Structure):
    _fields_ = [
        ("base_address", ct.c_void_p),
        ("allocation_base", ct.c_void_p),
        ("allocation_protection", wt.DWORD),
        ("partition_id", wt.WORD),
        ("size", ct.c_size_t),
        ("state", wt.DWORD),
        ("protection", wt.DWORD),
        ("type", wt.DWORD),
    ]


class Page(ct.Structure):
    _fields_ = [("address", ct.c_size_t), ("flags", ct.c_size_t)]


class ProcessMemoryCounters(ct.Structure):
    _fields_ = [
        ("size", wt.DWORD),
        ("page_fault_count", wt.DWORD),
        ("peak_working_set", ct.c_size_t),
        ("working_set", ct.c_size_t),
        ("quota_peak_paged_pool", ct.c_size_t),
        ("quota_paged_pool", ct.c_size_t),
        ("quota_peak_nonpaged_pool", ct.c_size_t),
        ("quota_nonpaged_pool", ct.c_size_t),
        ("commit", ct.c_size_t),
        ("peak_commit", ct.c_size_t),
        ("private_commit", ct.c_size_t),
    ]


class ProcessMemoryCountersEx2(ProcessMemoryCounters):
    _fields_ = [
        ("private_working_set", ct.c_size_t),
        ("shared_commit", ct.c_uint64),
    ]


def _bind(dll, name, result, *arguments):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = arguments
    return function


def _memory_counters(query, process):
    counters = ProcessMemoryCountersEx2()
    counters.size = ct.sizeof(counters)
    if query(process, ct.byref(counters), counters.size):
        return {
            "working_set_bytes": counters.working_set,
            "working_set_private_bytes": counters.private_working_set,
            "private_commit_bytes": counters.private_commit,
        }

    counters = ProcessMemoryCounters()
    counters.size = ct.sizeof(counters)
    if not query(process, ct.byref(counters), counters.size):
        raise ct.WinError(ct.get_last_error())
    return {
        "working_set_bytes": counters.working_set,
        "working_set_private_bytes": None,
        "private_commit_bytes": counters.private_commit,
    }


def _protection_label(protection):
    base = protection & 0xFF
    if not base:
        return "UNSPECIFIED"
    parts = [PROTECTIONS.get(base, f"0x{base:X}")]
    remaining = protection & ~0xFF
    for flag, name in PROTECTION_MODIFIERS.items():
        if remaining & flag:
            parts.append(name)
            remaining &= ~flag
    if remaining:
        parts.append(f"0x{remaining:X}")
    return "|".join(parts)


def _update(summary, committed, resident, private, large, shared_bytes):
    summary["shared_with_others"] = summary.get("shared_with_others", 0) + shared_bytes
    summary["committed_bytes"] = summary.get("committed_bytes", 0) + committed
    summary["working_set_bytes"] = summary.get("working_set_bytes", 0) + resident
    summary["working_set_private_bytes"] = (
        summary.get("working_set_private_bytes", 0) + private
    )
    summary["working_set_shareable_bytes"] = (
        summary["working_set_bytes"] - summary["working_set_private_bytes"]
    )
    summary["large_page_resident_bytes"] = (
        summary.get("large_page_resident_bytes", 0) + large
    )


def _region_pages(query, process, pages, start, stop, page_size):
    resident = private = large = shared_bytes = 0
    while start < stop:
        count = min(len(pages), (stop - start) // page_size)
        for index, address in enumerate(
            range(start, start + count * page_size, page_size)
        ):
            pages[index].address = address

        if not query(process, pages, count * ct.sizeof(Page)):
            raise ct.WinError(ct.get_last_error())

        for index in range(count):
            flags = pages[index].flags
            if not flags & VALID:
                continue
            if flags & LARGE_PAGE:
                large += page_size
                continue
            resident += page_size
            if not flags & SHARED:
                private += page_size
            elif ((flags >> SHARE_COUNT_SHIFT) & SHARE_COUNT_MASK) >= 2:
                shared_bytes += page_size

        start += count * page_size
    return resident, private, large, shared_bytes


def profile(pid):
    """Return a JSON-serializable memory report with byte counts for a Windows PID."""
    if os.name != "nt" or ct.sizeof(ct.c_void_p) != 8:
        raise RuntimeError("This profiler requires 64-bit Python on Windows.")

    pid = int(pid)
    if not 0 < pid < 2**32:
        raise ValueError("Expected a positive Windows process ID.")

    kernel = ct.WinDLL("kernel32", use_last_error=True)
    get_system_info = _bind(kernel, "GetSystemInfo", None, ct.POINTER(SystemInfo))
    open_process = _bind(kernel, "OpenProcess", wt.HANDLE, wt.DWORD, wt.BOOL, wt.DWORD)
    close_handle = _bind(kernel, "CloseHandle", wt.BOOL, wt.HANDLE)
    query_region = _bind(
        kernel,
        "VirtualQueryEx",
        ct.c_size_t,
        wt.HANDLE,
        ct.c_void_p,
        ct.POINTER(Region),
        ct.c_size_t,
    )
    query_pages = _bind(
        kernel, "K32QueryWorkingSetEx", wt.BOOL, wt.HANDLE, ct.POINTER(Page), wt.DWORD
    )
    query_counters = _bind(
        kernel, "K32GetProcessMemoryInfo", wt.BOOL, wt.HANDLE, ct.c_void_p, wt.DWORD
    )
    query_file = _bind(
        kernel,
        "K32GetMappedFileNameW",
        wt.DWORD,
        wt.HANDLE,
        ct.c_void_p,
        wt.LPWSTR,
        wt.DWORD,
    )

    system = SystemInfo()
    get_system_info(ct.byref(system))
    page_size = system.page_size
    pages = (Page * PAGES_PER_QUERY)()
    region = Region()
    file_buffer = ct.create_unicode_buffer(32768)
    mapped_images = {}
    result = {
        "pid": pid,
        "page_size_bytes": page_size,
        "by_type": {},
        "by_protection": {},
        "by_type_and_protection": {},
        "by_image_module": {},
        "by_mapping_backing": {},
    }
    _update(result, 0, 0, 0, 0, 0)

    process = open_process(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, pid)
    if not process:
        raise ct.WinError(ct.get_last_error())

    try:
        result["windows_counters"] = _memory_counters(query_counters, process)
        cursor = system.minimum_address
        while cursor <= system.maximum_address:
            if not query_region(process, cursor, ct.byref(region), ct.sizeof(region)):
                error = ct.get_last_error()
                if error == ERROR_INVALID_PARAMETER and cursor > system.minimum_address:
                    break
                raise ct.WinError(error)

            start = max(cursor, region.base_address or 0)
            stop = (region.base_address or 0) + region.size
            if stop <= start or (stop - start) % page_size:
                raise RuntimeError(
                    "Windows returned a malformed virtual-memory region."
                )
            cursor = stop
            if region.state != MEM_COMMIT:
                continue

            committed = stop - start
            counts = (
                committed,
                *_region_pages(query_pages, process, pages, start, stop, page_size),
            )
            memory_type = MEMORY_TYPES.get(region.type, "UNKNOWN")
            protection = _protection_label(region.protection)
            _update(result, *counts)
            _update(result["by_type"].setdefault(memory_type, {}), *counts)
            _update(result["by_protection"].setdefault(protection, {}), *counts)
            by_type_and_protection = result["by_type_and_protection"].setdefault(
                memory_type, {}
            )
            _update(by_type_and_protection.setdefault(protection, {}), *counts)

            if region.type == MEM_IMAGE:
                image_base = region.allocation_base
                if image_base not in mapped_images:
                    length = query_file(process, start, file_buffer, len(file_buffer))
                    name = ""
                    if 0 < length < len(file_buffer):
                        name = ntpath.basename(file_buffer[:length]).lower()
                    mapped_images[image_base] = (
                        name
                        if name.endswith(IMAGE_EXTENSIONS)
                        else "(unidentified image)"
                    )
                _update(
                    result["by_image_module"].setdefault(mapped_images[image_base], {}),
                    *counts,
                )
            elif region.type == MEM_MAPPED:
                length = query_file(process, start, file_buffer, len(file_buffer))
                backing = "file_backed" if length else "unnamed_or_undetermined"
                _update(result["by_mapping_backing"].setdefault(backing, {}), *counts)

        result["windows_counters_after"] = _memory_counters(query_counters, process)
        return result
    finally:
        close_handle(process)


def _self_test():
    pid = os.getpid()
    size = 8 * 1024 * 1024
    with mmap.mmap(-1, size, access=mmap.ACCESS_COPY) as mapping:
        before = profile(pid)
        for offset in range(0, size, before["page_size_bytes"]):
            mapping[offset] = 1
        after = profile(pid)

    metric = "working_set_private_bytes"
    baseline = before["by_type"].get("MEM_MAPPED", {}).get(metric, 0)
    observed = after["by_type"].get("MEM_MAPPED", {}).get(metric, 0) - baseline
    if observed != size:
        raise RuntimeError(
            f"Expected {size} private mapped bytes and observed {observed}."
        )
    return {
        "expected_private_mapped_bytes": size,
        "observed_private_mapped_bytes": observed,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "pid", nargs="?", type=int, help="PID of the local benchmark process"
    )
    mode.add_argument(
        "--self-test", action="store_true", help="check a copy-on-write mapping"
    )
    arguments = parser.parse_args()
    try:
        report = _self_test() if arguments.self_test else profile(arguments.pid)
    except (OSError, RuntimeError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
