"""Run an owned window test on a new Win32 desktop, without switching input."""
from concurrent.futures import ThreadPoolExecutor
import ctypes
from ctypes import wintypes as w
import secrets


def run_on_desktop(test):
    # SetThreadDesktop requires a thread without windows, hooks or a GUI loop.
    # A dedicated thread also keeps GUI libraries off the caller's input desktop.
    with ThreadPoolExecutor(max_workers=1) as executor:
        return executor.submit(_worker, test).result()


def _worker(test):
    user = ctypes.WinDLL("user32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    user.CreateDesktopW.argtypes = [w.LPCWSTR, w.LPCWSTR, w.LPVOID, w.DWORD, w.DWORD, w.LPVOID]
    user.CreateDesktopW.restype = w.HANDLE
    user.GetThreadDesktop.argtypes = [w.DWORD]
    user.GetThreadDesktop.restype = w.HANDLE
    user.SetThreadDesktop.argtypes = [w.HANDLE]
    user.CloseDesktop.argtypes = [w.HANDLE]
    kernel.GetCurrentThreadId.restype = w.DWORD
    previous = user.GetThreadDesktop(kernel.GetCurrentThreadId())
    if not previous:
        raise ctypes.WinError(ctypes.get_last_error())
    name = "AstraTest" + secrets.token_hex(16)
    # Read/write objects, enumerate, create window/menu. No SwitchDesktop.
    handle = user.CreateDesktopW(name, None, None, 0, 0xC7, None)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        if not user.SetThreadDesktop(handle):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            return test(name)
        finally:
            if not user.SetThreadDesktop(previous):
                raise ctypes.WinError(ctypes.get_last_error())
    finally:
        if not user.CloseDesktop(handle):
            raise ctypes.WinError(ctypes.get_last_error())
