"""Read native Windows memory and GPU counters for benchmark-owned processes."""

from __future__ import annotations

import ctypes
import math
import os
import re
from ctypes import wintypes
from typing import Iterable


Metric = int | float | None
CounterRows = list[tuple[str, Metric]]

METRIC_FIELDS = (
    "process_count",
    "private_ws_bytes",
    "private_ws_processes_sampled",
    "private_commit_bytes",
    "private_commit_processes_sampled",
    "unique_tree_ws_bytes",
    "unique_tree_ws_lower_bound_bytes",
    "dedicated_vram_bytes",
    "dedicated_vram_lower_bound_bytes",
    "shared_gpu_memory_bytes",
    "shared_gpu_memory_lower_bound_bytes",
    "gpu_percent",
    "video_decode_percent",
    "video_codec_percent",
)

_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
_PDH_MORE_DATA = 0x800007D2
_PDH_VALID_STATUSES = {0, 1}  # PDH_CSTATUS_VALID_DATA and PDH_CSTATUS_NEW_DATA
_PDH_FMT_DOUBLE = 0x200
_PDH_FMT_LARGE = 0x400
_PDH_FMT_NOSCALE = 0x1000
_PDH_FMT_NOCAP100 = 0x8000

_GPU_DEDICATED = "dedicated_vram_bytes"
_GPU_SHARED = "shared_gpu_memory_bytes"
_GPU_ENGINE = "gpu_percent"
_VIDEO_DECODE_ENGINE = "video_decode_percent"
_VIDEO_CODEC_ENGINE = "video_codec_percent"
_ENGINE_METRICS = (_GPU_ENGINE, _VIDEO_DECODE_ENGINE, _VIDEO_CODEC_ENGINE)
_GPU_PATHS = {
    _GPU_DEDICATED: r"\GPU Process Memory(*)\Dedicated Usage",
    _GPU_SHARED: r"\GPU Process Memory(*)\Shared Usage",
    _GPU_ENGINE: r"\GPU Engine(*)\Utilization Percentage",
}
_GPU_PID_PATTERN = re.compile(r"pid_(?P<pid>\d+)_", re.IGNORECASE)
_GPU_ADAPTER_PATTERN = r"luid_0x[0-9a-f]+_0x[0-9a-f]+_phys_\d+"
_GPU_ENGINE_PATTERN = re.compile(
    _GPU_PID_PATTERN.pattern
    + rf"(?P<engine>(?P<adapter>{_GPU_ADAPTER_PATTERN})_eng_\d+)_engtype_(?P<kind>[^#]+)(?:#\d+)?",
    re.IGNORECASE,
)
_GPU_MEMORY_PATTERN = re.compile(
    _GPU_PID_PATTERN.pattern + rf"{_GPU_ADAPTER_PATTERN}(?:#\d+)?", re.IGNORECASE
)


class _ProcessMemoryCountersEx(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("page_fault_count", wintypes.DWORD),
        ("peak_working_set_size", ctypes.c_size_t),
        ("working_set_size", ctypes.c_size_t),
        ("quota_peak_paged_pool_usage", ctypes.c_size_t),
        ("quota_paged_pool_usage", ctypes.c_size_t),
        ("quota_peak_non_paged_pool_usage", ctypes.c_size_t),
        ("quota_non_paged_pool_usage", ctypes.c_size_t),
        ("pagefile_usage", ctypes.c_size_t),
        ("peak_pagefile_usage", ctypes.c_size_t),
        ("private_usage", ctypes.c_size_t),
    ]


class _ProcessMemoryCountersEx2(_ProcessMemoryCountersEx):
    _fields_ = [
        ("private_working_set_size", ctypes.c_size_t),
        ("shared_commit_usage", ctypes.c_uint64),
    ]


class _PdhNumber(ctypes.Union):
    _fields_ = [("double", ctypes.c_double), ("large", ctypes.c_int64)]


class _PdhValue(ctypes.Structure):
    _fields_ = [("status", wintypes.DWORD), ("number", _PdhNumber)]


class _PdhItem(ctypes.Structure):
    _fields_ = [("name", wintypes.LPWSTR), ("value", _PdhValue)]


def _owned_pid(name: str, pids: set[int]) -> bool:
    match = _GPU_PID_PATTERN.match(name)
    return match is not None and int(match["pid"]) in pids


def _gpu_memory(rows: CounterRows | None, pids: set[int]) -> tuple[Metric, Metric]:
    """Return exact bytes if known, and a lower bound without shared-page duplication."""
    if rows is None:
        return None, None
    lower_bound = 0
    positive_instances = 0
    known_instance_seen = False
    incomplete = False
    for name, size in rows:
        match = _GPU_MEMORY_PATTERN.fullmatch(name)
        if match is None:
            if _owned_pid(name, pids):
                incomplete = True
            continue
        known_instance_seen = known_instance_seen or size is not None
        if int(match["pid"]) not in pids:
            continue
        if size is None:
            incomplete = True
        elif size > 0:
            positive_instances += 1
            lower_bound = max(lower_bound, size)
    if not known_instance_seen:
        return None, None
    if incomplete:
        # A proven positive owned reading still bounds the total from below.
        return None, lower_bound if lower_bound > 0 else None
    return (lower_bound if positive_instances <= 1 else None), lower_bound


def _gpu_utilization(rows: CounterRows | None, pids: set[int]) -> dict[str, Metric]:
    """Sum workload contributions on each engine and take the busiest engine."""
    if rows is None:
        return dict.fromkeys(_ENGINE_METRICS)

    usage: dict[str, dict[str, float]] = {key: {} for key in _ENGINE_METRICS}
    available = set()
    incomplete = set()
    owned_adapters = set()
    decoder_adapters = set()
    for name, percent in rows:
        match = _GPU_ENGINE_PATTERN.fullmatch(name)
        if match is None:
            if _owned_pid(name, pids):
                incomplete.update(_ENGINE_METRICS)
            continue

        categories = [_GPU_ENGINE]
        adapter = match["adapter"].casefold()
        kind = re.sub(r"[\s_-]+", "", match["kind"].casefold())
        if re.fullmatch(r"videodecode\d*", kind):
            categories.append(_VIDEO_DECODE_ENGINE)
            if percent is not None:
                decoder_adapters.add(adapter)
        elif re.fullmatch(r"videocodec(?:engine)?\d*", kind):
            # Some WDDM drivers, including AMD's RX 9070 XT, expose a combined codec engine.
            categories.append(_VIDEO_CODEC_ENGINE)

        if percent is not None:
            available.update(categories)
        if int(match["pid"]) not in pids:
            continue
        owned_adapters.add(adapter)
        if percent is None:
            incomplete.update(categories)
            continue

        engine = match["engine"].casefold()
        for category in categories:
            engines = usage[category]
            engines[engine] = engines.get(engine, 0.0) + percent

    # Decode-only coverage on one adapter does not imply coverage on another.
    if not owned_adapters.issubset(decoder_adapters):
        incomplete.add(_VIDEO_DECODE_ENGINE)

    return {
        category: min(100.0, max(usage[category].values(), default=0.0))
        if category in available and category not in incomplete
        else None
        for category in _ENGINE_METRICS
    }


def _gpu_3d_utilization(rows: CounterRows | None, pids: set[int]) -> Metric:
    """Return the busiest 3D engine's combined utilization by these processes."""
    if rows is None:
        return None
    engines: dict[str, float] = {}
    for name, percent in rows:
        match = _GPU_ENGINE_PATTERN.fullmatch(name)
        if not match or int(match["pid"]) not in pids:
            continue
        kind = re.sub(r"[\s_-]+", "", match["kind"].casefold())
        if not re.fullmatch(r"3d\d*", kind):
            continue
        if percent is None or percent > 100:
            return None
        engine = match["engine"].casefold()
        engines[engine] = engines.get(engine, 0.0) + percent
    return min(100.0, max(engines.values())) if engines else None


def _sum_complete(values: Iterable[int | None]) -> int | None:
    total = 0
    for value in values:
        if value is None:
            return None
        total += value
    return total


class _GpuCounters:
    def __init__(self) -> None:
        self._pdh = ctypes.WinDLL("pdh")
        self._pdh.PdhOpenQueryW.argtypes = (
            wintypes.LPCWSTR,
            ctypes.c_size_t,
            ctypes.POINTER(wintypes.HANDLE),
        )
        self._pdh.PdhAddEnglishCounterW.argtypes = (
            wintypes.HANDLE,
            wintypes.LPCWSTR,
            ctypes.c_size_t,
            ctypes.POINTER(wintypes.HANDLE),
        )
        self._pdh.PdhCollectQueryData.argtypes = (wintypes.HANDLE,)
        self._pdh.PdhGetFormattedCounterArrayW.argtypes = (
            wintypes.HANDLE,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
            ctypes.POINTER(wintypes.DWORD),
            ctypes.c_void_p,
        )
        self._pdh.PdhCloseQuery.argtypes = (wintypes.HANDLE,)
        for name in (
            "PdhOpenQueryW",
            "PdhAddEnglishCounterW",
            "PdhCollectQueryData",
            "PdhGetFormattedCounterArrayW",
            "PdhCloseQuery",
        ):
            getattr(self._pdh, name).restype = wintypes.DWORD

        self._query = wintypes.HANDLE()
        self._counters: dict[str, wintypes.HANDLE] = {}
        self._has_baseline = False
        if self._pdh.PdhOpenQueryW(None, 0, ctypes.byref(self._query)) != 0:
            return
        try:
            for key, path in _GPU_PATHS.items():
                handle = wintypes.HANDLE()
                # Keep the wildcard on the query so newly started GPU clients appear.
                if self._pdh.PdhAddEnglishCounterW(self._query, path, 0, ctypes.byref(handle)) == 0:
                    self._counters[key] = handle
        except BaseException:
            self.close()
            raise

    def close(self) -> None:
        if self._query:
            self._pdh.PdhCloseQuery(self._query)
            self._query = wintypes.HANDLE()

    def _array(self, key: str) -> CounterRows | None:
        counter = self._counters.get(key)
        if counter is None:
            return None
        is_rate = key == _GPU_ENGINE
        fmt = (_PDH_FMT_DOUBLE if is_rate else _PDH_FMT_LARGE) | _PDH_FMT_NOSCALE | _PDH_FMT_NOCAP100
        read = self._pdh.PdhGetFormattedCounterArrayW
        size = wintypes.DWORD()
        count = wintypes.DWORD()
        for _ in range(3):
            size.value = 0
            status = read(counter, fmt, ctypes.byref(size), ctypes.byref(count), None)
            if status != _PDH_MORE_DATA or size.value == 0:
                return None
            buffer = ctypes.create_string_buffer(size.value)
            status = read(counter, fmt, ctypes.byref(size), ctypes.byref(count), buffer)
            if status == _PDH_MORE_DATA:
                continue
            if status != 0 or count.value * ctypes.sizeof(_PdhItem) > len(buffer):
                return None

            items = ctypes.cast(buffer, ctypes.POINTER(_PdhItem))
            rows: CounterRows = []
            for index in range(count.value):
                item = items[index]
                if item.name is None:
                    continue
                value = item.value.number.double if is_rate else item.value.number.large
                valid = item.value.status in _PDH_VALID_STATUSES and value >= 0 and math.isfinite(value)
                rows.append((item.name, value if valid else None))
            return rows
        return None

    def sample(self, pids: set[int], *, graphics_pids: set[int] | None = None) -> dict[str, Metric]:
        result = dict.fromkeys(
            (
                _GPU_DEDICATED,
                "dedicated_vram_lower_bound_bytes",
                _GPU_SHARED,
                "shared_gpu_memory_lower_bound_bytes",
                *_ENGINE_METRICS,
            ),
            None,
        )
        if graphics_pids is not None:
            result["gpu_3d_percent"] = None
        if not self._query or not self._counters:
            return result
        if self._pdh.PdhCollectQueryData(self._query) != 0:
            self._has_baseline = False
            return result

        result[_GPU_DEDICATED], result["dedicated_vram_lower_bound_bytes"] = _gpu_memory(
            self._array(_GPU_DEDICATED), pids
        )
        result[_GPU_SHARED], result["shared_gpu_memory_lower_bound_bytes"] = _gpu_memory(
            self._array(_GPU_SHARED), pids
        )
        if self._has_baseline:
            rows = self._array(_GPU_ENGINE)
            result.update(_gpu_utilization(rows, pids))
            if graphics_pids is not None:
                result["gpu_3d_percent"] = _gpu_3d_utilization(rows, graphics_pids)
        self._has_baseline = True
        return result


class WindowsMetrics:
    """Sample native memory and GPU telemetry for a caller-owned set of PIDs.

    Take samples at least one second apart. GPU rate counters require a baseline
    and a second sample. CPU belongs to the caller's Windows Job Object because
    GetProcessTimes on live PIDs would miss children that have already exited.
    Null marks insufficient coverage, unsupported telemetry, or an unavailable
    deduplicated total.
    """

    def __init__(self) -> None:
        if os.name != "nt":
            raise OSError("Windows benchmark counters require Windows")
        self._kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self._kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        self._kernel.OpenProcess.restype = wintypes.HANDLE
        self._kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        self._kernel.CloseHandle.restype = wintypes.BOOL
        self._kernel.IsProcessInJob.argtypes = (
            wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL)
        )
        self._kernel.IsProcessInJob.restype = wintypes.BOOL
        self._kernel.K32GetProcessMemoryInfo.argtypes = (
            wintypes.HANDLE,
            ctypes.c_void_p,
            wintypes.DWORD,
        )
        self._kernel.K32GetProcessMemoryInfo.restype = wintypes.BOOL
        self._gpu = _GpuCounters()

    def __enter__(self) -> WindowsMetrics:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> None:
        self._gpu.close()

    def _process_memory(
        self, pid: int, job_handle: int | None
    ) -> tuple[int | None, int | None]:
        process = self._kernel.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not process:
            return None, None
        try:
            if job_handle is not None:
                # The PID list can race with exit and reuse before OpenProcess.
                member = wintypes.BOOL()
                checked = self._kernel.IsProcessInJob(process, job_handle, ctypes.byref(member))
                if not checked or not member.value:
                    return None, None
            read = self._kernel.K32GetProcessMemoryInfo
            extended = _ProcessMemoryCountersEx2()
            extended.cb = ctypes.sizeof(extended)
            if read(process, ctypes.byref(extended), extended.cb) and extended.cb == ctypes.sizeof(extended):
                return extended.private_working_set_size, extended.private_usage

            # Older Windows builds support EX but do not expose private WS here.
            basic = _ProcessMemoryCountersEx()
            basic.cb = ctypes.sizeof(basic)
            if read(process, ctypes.byref(basic), basic.cb):
                return None, basic.private_usage
            return None, None
        finally:
            self._kernel.CloseHandle(process)

    def active_gpu_engines(self, pids: Iterable[int]) -> list[dict]:
        """Read positive, process-attributed engine instances from the previous sample."""
        owned = set(pids)
        if not self._gpu._has_baseline:
            return []
        readings = []
        for name, percent in self._gpu._array(_GPU_ENGINE) or []:
            match = _GPU_ENGINE_PATTERN.fullmatch(name)
            if not match or percent is None or not 0 < percent <= 100:
                continue
            pid = int(match["pid"])
            if pid not in owned:
                continue
            _, high, low, _, node = match["adapter"].split("_")
            kind = re.sub(r"[\s_-]+", "", match["kind"].casefold())
            readings.append({
                "pid": pid, "adapter_luid": (int(high, 16) << 32) | int(low, 16),
                "physical_node": int(node), "kind": kind, "percent": percent,
            })
        return readings

    def sample(
        self, pids: Iterable[int], *, graphics_pids: Iterable[int] | None = None,
        job_handle: int | None = None,
    ) -> dict[str, Metric]:
        """Sample distinct PIDs, verifying memory-counter job membership when supplied."""
        owned_pids = set(pids)
        memory = [self._process_memory(pid, job_handle) for pid in sorted(owned_pids)]
        private_working_sets = [private_ws for private_ws, _ in memory if private_ws is not None]
        gpu = (
            self._gpu.sample(owned_pids)
            if graphics_pids is None
            else self._gpu.sample(owned_pids, graphics_pids=owned_pids.intersection(graphics_pids))
        )
        return {
            "process_count": len(owned_pids),
            "private_ws_bytes": _sum_complete(private_ws for private_ws, _ in memory),
            "private_ws_processes_sampled": len(private_working_sets),
            "private_commit_bytes": _sum_complete(commit for _, commit in memory),
            "private_commit_processes_sampled": sum(commit is not None for _, commit in memory),
            # Process working sets do not identify physical pages shared across PIDs.
            "unique_tree_ws_bytes": None,
            "unique_tree_ws_lower_bound_bytes": sum(private_working_sets) if private_working_sets else None,
            **gpu,
        }
