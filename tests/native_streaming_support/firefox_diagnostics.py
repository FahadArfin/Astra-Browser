"""Collect observed Firefox exit statuses inside a disposable benchmark job."""

from collections import Counter
import ctypes
from ctypes import wintypes as w
import ntpath
import time


_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
_SYNCHRONIZE = 0x100000
_WAIT_OBJECT_0 = 0
_WAIT_TIMEOUT = 258
_MAX_TRACKED = 128
_FIREFOX_IMAGES = frozenset({"firefox.exe", "crashreporter.exe", "crashhelper.exe"})


class FirefoxDiagnostics:
    """Keep exact process handles through shutdown so the exit codes remain readable."""

    def __init__(self, job):
        self.job = job
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self._in_job = kernel.IsProcessInJob
        self._in_job.argtypes = [w.HANDLE, w.HANDLE, ctypes.POINTER(w.BOOL)]
        self._in_job.restype = w.BOOL
        self._exit_code = kernel.GetExitCodeProcess
        self._exit_code.argtypes = [w.HANDLE, ctypes.POINTER(w.DWORD)]
        self._exit_code.restype = w.BOOL
        self._tracked = {}
        self._errors = Counter()
        self._limit_reached = False

    def __enter__(self):
        return self

    def __exit__(self, *_):
        for handle, _ in self._tracked.values():
            self.job.api.close(handle)
        self._tracked.clear()

    def _capture(self, pid, elapsed):
        api = self.job.api
        handle = api.open_process(_PROCESS_QUERY_LIMITED_INFORMATION | _SYNCHRONIZE, False, pid)
        if not handle:
            self._errors["open_process", ctypes.get_last_error()] += 1
            return
        retained = False
        try:
            owned = w.BOOL()
            # A PID from the job list can exit and be reused before OpenProcess.
            if not self._in_job(handle, self.job.handle, ctypes.byref(owned)):
                self._errors["check_job_membership", ctypes.get_last_error()] += 1
                return
            if not owned.value:
                self._errors["process_no_longer_in_job", None] += 1
                return
            image = ctypes.create_unicode_buffer(32768)
            size = w.DWORD(len(image))
            if not api.process_image(handle, 0, image, ctypes.byref(size)):
                self._errors["query_process_image", ctypes.get_last_error()] += 1
                return
            name = ntpath.basename(image.value).lower()
            if name in _FIREFOX_IMAGES:
                self._tracked[pid] = (handle, {
                    "pid": pid,
                    "image": name,
                    "first_observed_seconds": elapsed,
                    "exit_code": None,
                    "exit_observed_seconds": None,
                    "exit_observed_during_close": None,
                })
                retained = True
        finally:
            if not retained:
                api.close(handle)

    def observe(self, *, during_close=False):
        """Poll current members and record exit codes where a handle is signaled."""
        elapsed = time.perf_counter() - self.job.started
        try:
            pids = self.job.pids()
        except (OSError, RuntimeError) as error:
            self._errors["list_job_processes", getattr(error, "winerror", None)] += 1
            pids = ()
        for pid in pids:
            if pid == self.job.process.pid or pid in self._tracked:
                continue
            if len(self._tracked) >= _MAX_TRACKED:
                self._limit_reached = True
                break
            self._capture(pid, elapsed)

        for handle, row in self._tracked.values():
            if row["exit_code"] is not None:
                continue
            wait = self.job.api.wait_handle(handle, 0)
            if wait == _WAIT_TIMEOUT:
                continue
            if wait != _WAIT_OBJECT_0:
                self._errors["wait_process", ctypes.get_last_error()] += 1
                continue
            code = w.DWORD()
            if not self._exit_code(handle, ctypes.byref(code)):
                self._errors["read_exit_code", ctypes.get_last_error()] += 1
                continue
            row.update(
                exit_code=code.value,
                exit_observed_seconds=time.perf_counter() - self.job.started,
                exit_observed_during_close=during_close,
            )

    def report(self):
        """Return bounded observations with fixed image labels and numeric statuses."""
        return {
            "method": "polled_job_members",
            "tracking_limit_reached": self._limit_reached,
            "processes": [dict(self._tracked[pid][1]) for pid in sorted(self._tracked)],
            "query_errors": [
                {"operation": operation, "winerror": winerror, "count": count}
                for (operation, winerror), count in self._errors.items()
            ],
        }
