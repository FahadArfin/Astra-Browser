"""One opt-in Windows x64 memory snapshot of a disposable benchmark job."""

from bisect import bisect_right
from collections import Counter, defaultdict
import ctypes
from ctypes import wintypes as w
from dataclasses import dataclass
from heapq import nlargest
import os
import time

from counters import _ProcessMemoryCountersEx, _ProcessMemoryCountersEx2
from runner import define


_PROCESS_QUERY_INFORMATION = 0x0400
_PROCESS_VM_READ = 0x0010  # Required by QueryWorkingSet. We never read page contents.
_SYNCHRONIZE = 0x100000
_WAIT_TIMEOUT = 258
_ERROR_BAD_LENGTH = 24
_MEM_COMMIT = 0x1000
_MEM_RESERVE = 0x2000
_MEM_PRIVATE = 0x20000
_KINDS = {_MEM_PRIVATE: "anonymous_private", 0x40000: "mapped", 0x1000000: "image"}
_EXECUTE = {0x10, 0x20, 0x40, 0x80}
_NONEXECUTE = {0x01, 0x02, 0x04, 0x08}
_WS_FIELDS = (
    "working_set_bytes", "shareable_ws_bytes", "nonshareable_ws_bytes",
    "share_count_at_least_two_ws_bytes",
)
_COUNTER_FIELDS = ("working_set_bytes", "private_ws_bytes", "private_commit_bytes")
_LIMITS = {
    "processes": 24,
    "region_queries": 24000,
    "working_set_pages": 1048576,
    "working_set_pages_per_process": 524288,
    "seconds": 1.5,
    "large_regions_per_process": 8,
    "minimum_large_region_bytes": 8 * 1024 * 1024,
    "private_allocations_per_process": 16,
    "private_reservation_sizes_per_process": 16,
}
_CAVEATS = [
    "This is a sequential live snapshot. A mapping may change between region and "
    "working-set queries. The process counters are read immediately before the working-set query.",
    "Region bytes describe virtual mappings. Committed region bytes include shared or file-backed "
    "mappings and do not measure the process private commit charge.",
    "Image means any MEM_IMAGE mapping, including DLLs. Mapped views may be file- or pagefile-backed. "
    "Copy-on-write pages keep their original mapped or image region type after becoming private.",
    "QueryWorkingSet covers ordinary working sets and omits allocations outside them, such as "
    "AWE and large pages. The reported large regions are contiguous attribute ranges.",
    "Shareable is the Shared bit. Share-count-at-least-two is a subset of shareable. "
    "These observations do not deduplicate physical memory across mappings or processes.",
    "Private allocations group observed MEM_PRIVATE regions by allocation base. Reservation "
    "bytes include committed and uncommitted ranges. Executable means at least one committed "
    "range had executable protection. The ranking uses nonshareable working-set bytes.",
    "Partial snapshots retain observed bytes. Coverage limits and unmapped working-set bytes "
    "must be considered before comparing categories.",
    "The time budget stops new work between calls. An in-progress Windows query can exceed it.",
    "Job counters sum process values only when the roster stayed stable and every member "
    "contributed that counter. Private working set is unavailable on older Windows builds.",
]


class _SystemInfo(ctypes.Structure):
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


class _MemoryBasicInformation(ctypes.Structure):
    _fields_ = [
        ("base_address", ctypes.c_void_p),
        ("allocation_base", ctypes.c_void_p),
        ("allocation_protect", w.DWORD),
        ("partition_id", w.WORD),
        ("region_size", ctypes.c_size_t),
        ("state", w.DWORD),
        ("protect", w.DWORD),
        ("kind", w.DWORD),
    ]


@dataclass(slots=True)
class _PrivateAllocation:
    committed_bytes: int = 0
    reserved_uncommitted_bytes: int = 0
    committed_regions: int = 0
    reserved_regions: int = 0
    working_set_bytes: int = 0
    nonshareable_ws_bytes: int = 0
    executable: bool = False

    @property
    def reservation_bytes(self):
        return self.committed_bytes + self.reserved_uncommitted_bytes


class _Windows:
    def __init__(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        h = w.HANDLE
        self.in_job = define(kernel, "IsProcessInJob", [h, h, ctypes.POINTER(w.BOOL)])
        self.virtual_query = define(
            kernel, "VirtualQueryEx",
            [h, ctypes.c_void_p, ctypes.POINTER(_MemoryBasicInformation), ctypes.c_size_t],
            ctypes.c_size_t,
        )
        query_args = [h, ctypes.c_void_p, w.DWORD]
        self.working_set = define(kernel, "K32QueryWorkingSet", query_args)
        self.memory_info = define(kernel, "K32GetProcessMemoryInfo", query_args)
        self.system = _SystemInfo()
        get_system_info = define(
            kernel, "GetSystemInfo", [ctypes.POINTER(_SystemInfo)], None,
        )
        get_system_info(ctypes.byref(self.system))


def _failure(reason, *, last_error=False):
    result = {"status": reason}
    if last_error:
        result["winerror"] = ctypes.get_last_error()
    return result


def _process_counters(read, handle):
    extended = _ProcessMemoryCountersEx2()
    extended.cb = ctypes.sizeof(extended)
    if read(handle, ctypes.byref(extended), extended.cb) and extended.cb == ctypes.sizeof(extended):
        return {
            "working_set_bytes": extended.working_set_size,
            "private_ws_bytes": extended.private_working_set_size,
            "private_commit_bytes": extended.private_usage,
        }
    basic = _ProcessMemoryCountersEx()
    basic.cb = ctypes.sizeof(basic)
    if read(handle, ctypes.byref(basic), basic.cb):
        return {
            "working_set_bytes": basic.working_set_size,
            "private_ws_bytes": None,
            "private_commit_bytes": basic.private_usage,
        }
    return dict.fromkeys(_COUNTER_FIELDS)


def _regions(windows, handle, deadline, remaining_queries):
    info = _MemoryBasicInformation()
    size = ctypes.sizeof(info)
    cursor = windows.system.min_address
    regions = []
    reserved = []
    allocations = defaultdict(_PrivateAllocation)
    queries = 0
    status = {"status": "complete"}
    while cursor <= windows.system.max_address:
        if queries >= remaining_queries:
            status = _failure("region_query_limit")
            break
        if time.perf_counter() >= deadline:
            status = _failure("time_limit")
            break
        queries += 1
        if windows.virtual_query(handle, cursor, ctypes.byref(info), size) != size:
            status = _failure("virtual_query_failed", last_error=True)
            break
        start = info.base_address or 0
        region_size = info.region_size
        end = start + region_size
        if not start <= cursor < end:
            status = _failure("invalid_region_range")
            break
        region_type = info.kind
        kind = _KINDS.get(region_type, "unknown")
        state = info.state
        allocation = None
        if region_type == _MEM_PRIVATE and state in (_MEM_COMMIT, _MEM_RESERVE):
            allocation_base = info.allocation_base
            if allocation_base is not None:
                allocation = allocations[allocation_base]
        if state == _MEM_COMMIT:
            protection = info.protect & 0xff
            execution = "unknown"
            if protection in _EXECUTE:
                execution = "executable"
            elif protection in _NONEXECUTE:
                execution = "non_executable"
            regions.append((start, end, kind, execution, allocation))
            if allocation is not None:
                allocation.committed_bytes += region_size
                allocation.committed_regions += 1
                allocation.executable = allocation.executable or execution == "executable"
        elif state == _MEM_RESERVE:
            if allocation is not None:
                allocation.reserved_uncommitted_bytes += region_size
                allocation.reserved_regions += 1
            if region_size >= _LIMITS["minimum_large_region_bytes"]:
                reserved.append((region_size, "reserved", kind, "unknown"))
        cursor = end
    return regions, reserved, list(allocations.values()), {"queries": queries, **status}


def _working_set(read, handle, estimated_pages, page_limit, deadline):
    capacity = min(page_limit, estimated_pages + max(4096, estimated_pages // 8))
    if not capacity:
        return None, _failure("working_set_page_limit")
    for _ in range(2):
        if time.perf_counter() >= deadline:
            return None, _failure("time_limit")
        entries = (ctypes.c_size_t * (capacity + 1))()
        if read(handle, entries, ctypes.sizeof(entries)):
            if entries[0] <= capacity:
                return entries, {"status": "complete", "reported_pages": entries[0]}
            return None, _failure("invalid_working_set_count")
        error = ctypes.get_last_error()
        if error != _ERROR_BAD_LENGTH:
            return None, {"status": "query_working_set_failed", "winerror": error}
        required = entries[0]
        if required > page_limit or capacity == page_limit:
            return None, {"status": "working_set_page_limit", "required_pages": required or None}
        capacity = min(page_limit, max(capacity * 2, required + 4096))
    return None, _failure("working_set_changed_or_buffer_too_small")


def _breakdown(regions, entries, page_size, deadline):
    rows = defaultdict(Counter)
    for start, end, kind, execution, _ in regions:
        row = rows[kind, execution]
        row["committed_region_bytes"] += end - start
        row["committed_regions"] += 1
    if entries is None:
        return rows, 0

    starts = [region[0] for region in regions]
    observed_pages = 0
    for index in range(1, entries[0] + 1):
        if index % 4096 == 1 and time.perf_counter() >= deadline:
            break
        flags = entries[index]
        address = (flags >> 12) * page_size
        region_index = bisect_right(starts, address) - 1
        kind = "unmatched"
        allocation = None
        if region_index >= 0:
            region = regions[region_index]
            if address < region[1]:
                kind = region[2]
                allocation = region[4]
        # PSAPI's lower three protection bits encode the base access type.
        protection = flags & 7
        execution = "unknown"
        if protection in (2, 3, 6, 7):
            execution = "executable"
        elif protection:
            execution = "non_executable"
        row = rows[kind, execution]
        row["working_set_bytes"] += page_size
        if allocation is not None:
            allocation.working_set_bytes += page_size
        if flags & 0x100:
            row["shareable_ws_bytes"] += page_size
            if ((flags >> 5) & 7) >= 2:
                row["share_count_at_least_two_ws_bytes"] += page_size
        else:
            row["nonshareable_ws_bytes"] += page_size
            if allocation is not None:
                allocation.nonshareable_ws_bytes += page_size
        observed_pages += 1
    return rows, observed_pages


def _private_allocation_summary(allocations, ws_bytes_available):
    largest = nlargest(
        _LIMITS["private_allocations_per_process"],
        allocations,
        key=lambda allocation: (
            allocation.nonshareable_ws_bytes, allocation.working_set_bytes,
            allocation.reservation_bytes,
        ),
    )
    sizes = defaultdict(Counter)
    for allocation in allocations:
        row = sizes[allocation.reservation_bytes]
        row["allocation_count"] += 1
        row["committed_bytes"] += allocation.committed_bytes
        row["working_set_bytes"] += allocation.working_set_bytes
        row["nonshareable_ws_bytes"] += allocation.nonshareable_ws_bytes
    return {
        "private_allocations": [
            {
                "reservation_bytes": allocation.reservation_bytes,
                "committed_bytes": allocation.committed_bytes,
                "reserved_uncommitted_bytes": allocation.reserved_uncommitted_bytes,
                "committed_regions": allocation.committed_regions,
                "reserved_regions": allocation.reserved_regions,
                "working_set_bytes": allocation.working_set_bytes if ws_bytes_available else None,
                "nonshareable_ws_bytes": allocation.nonshareable_ws_bytes if ws_bytes_available else None,
                "executable": allocation.executable,
            }
            for allocation in largest
        ],
        "largest_private_reservation_sizes": [
            {
                "reservation_bytes": size,
                "allocation_count": sizes[size]["allocation_count"],
                "committed_bytes": sizes[size]["committed_bytes"],
                "working_set_bytes": sizes[size]["working_set_bytes"] if ws_bytes_available else None,
                "nonshareable_ws_bytes": sizes[size]["nonshareable_ws_bytes"] if ws_bytes_available else None,
            }
            for size in nlargest(_LIMITS["private_reservation_sizes_per_process"], sizes)
        ],
    }


def _capture_process(job, windows, pid, deadline, remaining_queries, page_limit):
    rights = _PROCESS_QUERY_INFORMATION | _PROCESS_VM_READ | _SYNCHRONIZE
    handle = job.api.open_process(rights, False, pid)
    if not handle:
        return _failure("open_process_failed", last_error=True)
    try:
        owned = w.BOOL()
        if not windows.in_job(handle, job.handle, ctypes.byref(owned)):
            return _failure("job_membership_query_failed", last_error=True)
        if not owned.value:
            return _failure("process_outside_job")
        if job.api.wait_handle(handle, 0) != _WAIT_TIMEOUT:
            return _failure("process_not_running")

        regions, large, allocations, region_status = _regions(
            windows, handle, deadline, remaining_queries,
        )
        counters_elapsed = time.perf_counter() - job.started
        counters = _process_counters(windows.memory_info, handle)
        page_size = windows.system.page_size
        entries, ws_status = _working_set(
            windows.working_set, handle, (counters["working_set_bytes"] or 0) // page_size,
            page_limit, deadline,
        )
        rows, observed = _breakdown(regions, entries, page_size, deadline)
        ws_status["observed_pages"] = observed
        if entries is not None and observed < entries[0]:
            ws_status["status"] = "time_limit"
        ws_bytes_available = entries is not None and (observed > 0 or entries[0] == 0)
        if ws_bytes_available:
            ws_status["unmatched_bytes"] = sum(
                row["working_set_bytes"] for (kind, _), row in rows.items() if kind == "unmatched"
            )
        large.extend(
            (end - start, "committed", kind, execution)
            for start, end, kind, execution, _ in regions
            if end - start >= _LIMITS["minimum_large_region_bytes"]
        )
        running = job.api.wait_handle(handle, 0) == _WAIT_TIMEOUT
        complete = (
            running and region_status["status"] == "complete" and ws_status["status"] == "complete"
            and all(value is not None for value in counters.values())
        )
        return {
            "status": "complete" if complete else "partial",
            "running_at_end": running,
            "counters_elapsed_seconds": counters_elapsed,
            "counters": counters,
            "regions": region_status,
            "working_set": ws_status,
            "breakdown": [
                {
                    "kind": kind,
                    "execution": execution,
                    "committed_region_bytes": row["committed_region_bytes"],
                    "committed_regions": row["committed_regions"],
                    **{field: row[field] if ws_bytes_available else None for field in _WS_FIELDS},
                }
                for (kind, execution), row in sorted(rows.items())
            ],
            "largest_regions": [
                {"bytes": size, "state": state, "kind": kind, "execution": execution}
                for size, state, kind, execution
                in sorted(large, reverse=True)[:_LIMITS["large_regions_per_process"]]
            ],
            **_private_allocation_summary(allocations, ws_bytes_available),
        }
    finally:
        job.api.close(handle)


def capture_memory_map(job):
    """Capture process-scoped metadata once while the caller's trusted job is live."""
    if os.name != "nt" or ctypes.sizeof(ctypes.c_void_p) != 8:
        return _failure("requires_64_bit_windows")
    if not job.handle:
        return _failure("missing_job_handle")
    started = time.perf_counter()
    deadline = started + _LIMITS["seconds"]
    windows = _Windows()
    if windows.system.page_size != 4096 or not windows.system.max_address:
        return _failure("unsupported_address_space")
    try:
        pids = job.pids()
    except (OSError, RuntimeError) as error:
        return {"status": "job_process_list_failed", "winerror": getattr(error, "winerror", None)}
    if job.process.pid not in pids:
        return _failure("host_not_in_job")
    ordered = [job.process.pid, *(pid for pid in pids if pid != job.process.pid)]

    processes = []
    remaining_queries = _LIMITS["region_queries"]
    remaining_pages = _LIMITS["working_set_pages"]
    for pid in ordered[:_LIMITS["processes"]]:
        if time.perf_counter() >= deadline:
            break
        row = _capture_process(
            job, windows, pid, deadline, remaining_queries,
            min(remaining_pages, _LIMITS["working_set_pages_per_process"]),
        )
        processes.append({"pid": pid, **row})
        remaining_queries -= row.get("regions", {}).get("queries", 0)
        remaining_pages -= row.get("working_set", {}).get("reported_pages", 0)

    try:
        stable = pids == job.pids()
    except (OSError, RuntimeError):
        stable = None
    roster_covered = stable and len(pids) == len(processes)
    complete = roster_covered and all(row["status"] == "complete" for row in processes)
    counters = dict.fromkeys(_COUNTER_FIELDS)
    if roster_covered:
        for field in _COUNTER_FIELDS:
            values = [row.get("counters", {}).get(field) for row in processes]
            if all(value is not None for value in values):
                counters[field] = sum(values)
    return {
        "status": "complete" if complete else "partial",
        "elapsed_seconds": started - job.started,
        "duration_seconds": time.perf_counter() - started,
        "page_size_bytes": windows.system.page_size,
        "process_count_at_start": len(pids),
        "processes_attempted": len(processes),
        "job_members_stable": stable,
        "counters": counters,
        "processes": processes,
        "limits": dict(_LIMITS),
        "caveats": list(_CAVEATS),
    }
