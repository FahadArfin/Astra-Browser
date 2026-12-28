"""Close a streaming probe from its isolated desktop before job cleanup."""

import ctypes
from ctypes import wintypes as w
import time


def close_job(job):
    """Request close on owned frames and report the host and job exit state."""
    deadline = time.monotonic() + 1.5
    remaining_pids = job.pids()
    if remaining_pids:
        for hwnd in job.api.windows(set(remaining_pids)):
            if time.monotonic() >= deadline:
                break
            job.post_owned(hwnd, 0x0010)  # WM_CLOSE

    while remaining_pids:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(0.05, remaining))
        remaining_pids = job.pids()

    exit_code = None
    process = job.process.process
    if job.api.wait_handle(process, 0) == 0:  # WAIT_OBJECT_0
        get_exit_code = ctypes.WinDLL("kernel32", use_last_error=True).GetExitCodeProcess
        get_exit_code.argtypes = [w.HANDLE, ctypes.POINTER(w.DWORD)]
        get_exit_code.restype = w.BOOL
        code = w.DWORD()
        if not get_exit_code(process, ctypes.byref(code)):
            raise ctypes.WinError(ctypes.get_last_error())
        exit_code = code.value

    return {
        "graceful_exit": exit_code == 0 and not remaining_pids,
        "exit_code": exit_code,
        "remaining_pids": remaining_pids,
    }
