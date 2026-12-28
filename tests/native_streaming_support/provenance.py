"""Inspect the executable images and modules of sampled Windows job members."""

import ctypes
from ctypes import wintypes as w
import hashlib
import ntpath
import time


PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
TH32CS_SNAPMODULE = 0x00000008
TH32CS_SNAPMODULE32 = 0x00000010
ERROR_NO_MORE_FILES = 18
ERROR_BAD_LENGTH = 24
ERROR_PARTIAL_COPY = 299
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value

_BROWSER_IMAGES = {
    "brave.exe",
    "cefclient.exe",
    "cefsimple.exe",
    "chrome.exe",
    "chrome_proxy.exe",
    "chromium.exe",
    "electron.exe",
    "headless_shell.exe",
    "msedge.exe",
    "msedge_proxy.exe",
    "msedgewebview2.exe",
    "vivaldi.exe",
}
_BROWSER_MODULES = {
    "cef.dll",
    "chrome.dll",
    "chrome_child.dll",
    "chrome_elf.dll",
    "chromium.dll",
    "embeddedbrowserwebview.dll",
    "libcef.dll",
    "msedge.dll",
    "msedge_elf.dll",
    "qt5webenginecore.dll",
    "qt6webenginecore.dll",
    "webview2loader.dll",
}
_BROWSER_DIRECTORIES = (
    "\\google\\chrome\\application\\",
    "\\chromium\\application\\",
    "\\microsoft\\edge\\application\\",
    "\\microsoft\\edgewebview\\application\\",
)


class _ModuleEntry(ctypes.Structure):
    _fields_ = [
        ("dwSize", w.DWORD),
        ("th32ModuleID", w.DWORD),
        ("th32ProcessID", w.DWORD),
        ("GlblcntUsage", w.DWORD),
        ("ProccntUsage", w.DWORD),
        ("modBaseAddr", ctypes.POINTER(w.BYTE)),
        ("modBaseSize", w.DWORD),
        ("hModule", w.HMODULE),
        ("szModule", w.WCHAR * 256),
        ("szExePath", w.WCHAR * 260),
    ]


def _bind(dll, name, result, *args):
    procedure = getattr(dll, name)
    procedure.restype = result
    procedure.argtypes = args
    return procedure


def _browser_component(path, names):
    path = ntpath.normcase(path)
    name = ntpath.basename(path)
    if name in names or any(directory in path for directory in _BROWSER_DIRECTORIES):
        return name
    return None


class Provenance:
    """Accumulate known Chromium/WebView2 findings and inspection failures."""

    def __init__(self):
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self._open = _bind(kernel32, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        self._close = _bind(kernel32, "CloseHandle", w.BOOL, w.HANDLE)
        self._image = _bind(
            kernel32, "QueryFullProcessImageNameW", w.BOOL,
            w.HANDLE, w.DWORD, w.LPWSTR, ctypes.POINTER(w.DWORD),
        )
        self._times = _bind(
            kernel32, "GetProcessTimes", w.BOOL,
            w.HANDLE, *([ctypes.POINTER(w.FILETIME)] * 4),
        )
        self._snapshot = _bind(
            kernel32, "CreateToolhelp32Snapshot", w.HANDLE, w.DWORD, w.DWORD,
        )
        entry = ctypes.POINTER(_ModuleEntry)
        self._first_module = _bind(kernel32, "Module32FirstW", w.BOOL, w.HANDLE, entry)
        self._next_module = _bind(kernel32, "Module32NextW", w.BOOL, w.HANDLE, entry)
        self._processes = {}
        self._forbidden = set()
        self._unverified = set()

    def _failed(self, pid, reason, error=None):
        if error is None:
            error = ctypes.get_last_error()
        self._unverified.add((pid, reason, error))

    def _inspect_modules(self, pid):
        # Windows can return ERROR_BAD_LENGTH while the loader's list is changing.
        # A newly resumed child can have no loader list yet. Retry while
        # the caller still holds the same process handle and PID.
        for delay in (0, .01, .025, .05, .1):
            if delay:
                time.sleep(delay)
            snapshot = self._snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid)
            if snapshot != INVALID_HANDLE_VALUE:
                break
            error = ctypes.get_last_error()
            if error not in (ERROR_BAD_LENGTH, ERROR_PARTIAL_COPY):
                self._failed(pid, "create_module_snapshot", error)
                return False
        else:
            self._failed(pid, "create_module_snapshot", error)
            return False

        try:
            module = _ModuleEntry()
            module.dwSize = ctypes.sizeof(module)
            entry = ctypes.byref(module)
            if not self._first_module(snapshot, entry):
                self._failed(pid, "first_module")
                return False
            while True:
                # Also check the reported base name if the fixed path field
                # cannot represent the full module path.
                forbidden = _browser_component(module.szModule, _BROWSER_MODULES)
                forbidden = forbidden or _browser_component(module.szExePath, _BROWSER_MODULES)
                if forbidden:
                    self._forbidden.add((pid, "module", forbidden))
                if not self._next_module(snapshot, entry):
                    error = ctypes.get_last_error()
                    if error == ERROR_NO_MORE_FILES:
                        return True
                    self._failed(pid, "next_module", error)
                    return False
        finally:
            self._close(snapshot)

    def sample(self, pids: set[int]) -> None:
        """Inspect every PID passed by the caller and retain all findings."""
        for pid in sorted(pids):
            process = self._open(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
            if not process:
                self._failed(pid, "open_process")
                continue
            try:
                image = ctypes.create_unicode_buffer(32768)
                size = w.DWORD(len(image))
                path = None
                if self._image(process, 0, image, ctypes.byref(size)):
                    path = ntpath.normcase(image.value)
                    forbidden = _browser_component(path, _BROWSER_IMAGES)
                    if forbidden:
                        self._forbidden.add((pid, "image", forbidden))
                else:
                    self._failed(pid, "query_process_image")

                created, exited, kernel, user = (w.FILETIME() for _ in range(4))
                has_times = self._times(
                    process, ctypes.byref(created), ctypes.byref(exited),
                    ctypes.byref(kernel), ctypes.byref(user),
                )
                if not has_times:
                    self._failed(pid, "query_process_times")
                modules_complete = self._inspect_modules(pid)
                if path is None or not has_times:
                    continue

                # Track distinct processes when Windows reuses a PID between samples.
                identity = (pid, created.dwHighDateTime, created.dwLowDateTime)
                row = self._processes.get(identity)
                if row is None:
                    row = {
                        "pid": pid,
                        "image": ntpath.basename(path),
                        "image_path_sha256": hashlib.sha256(
                            path.encode("utf-8", errors="surrogatepass")
                        ).hexdigest(),
                        "observations": 0,
                        "module_snapshots": 0,
                    }
                    self._processes[identity] = row
                row["observations"] += 1
                row["module_snapshots"] += int(modules_complete)
            finally:
                self._close(process)

    def report(self) -> dict:
        """Return evidence without local paths, command lines, or profile data."""
        return {
            "processes": [dict(self._processes[key]) for key in sorted(self._processes)],
            "forbidden": [
                {"pid": pid, "kind": kind, "name": name}
                for pid, kind, name in sorted(self._forbidden)
            ],
            "unverified": [
                {"pid": pid, "reason": reason, "winerror": error}
                for pid, reason, error in sorted(self._unverified)
            ],
        }
