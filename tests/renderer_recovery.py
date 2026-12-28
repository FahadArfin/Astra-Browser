"""Verify repeated renderer recovery and session restore in isolated Astra jobs.

    python -B tests/renderer_recovery.py --exe target/release/astra.exe

An ambiguous or unverifiable renderer is unsupported (exit 2). Only handles
in the newly created Job are inspected. No system-wide process queries.
"""

import argparse
from contextlib import ExitStack
import ctypes
from ctypes import wintypes as w
import json
from pathlib import Path
import sys

from features import ChildProcess, WAIT_TIMEOUT, windows_arguments
from isolated_desktop import run_on_desktop
from smoke import loopback_fixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
from runner import (  # noqa: E402
    Browser,
    Job,
    Unsupported,
    Windows,
    astra_session,
    browser_command,
    define,
    disposable_profile,
    hashlib_file,
    positive_seconds,
    remove_profile,
    verify_profile_policy,
    wait_for,
)


FAILED = "This tab stopped responding. Press F5 to restore. — Astra"


class UnicodeString(ctypes.Structure):
    _fields_ = [("size", w.USHORT), ("capacity", w.USHORT), ("data", w.LPVOID)]


def command_args(handle):
    # ProcessCommandLineInformation returns a UNICODE_STRING in our local buffer.
    query = define(
        ctypes.WinDLL("ntdll"),
        "NtQueryInformationProcess",
        [w.HANDLE, w.ULONG, w.LPVOID, w.ULONG, ctypes.POINTER(w.ULONG)],
        w.LONG,
    )
    raw = ctypes.create_string_buffer(65536 + ctypes.sizeof(UnicodeString))
    used = w.ULONG()
    if query(handle, 60, raw, len(raw), ctypes.byref(used)) != 0:
        raise Unsupported("Could not identify an owned WebView2 process")
    text = UnicodeString.from_buffer(raw)
    base = ctypes.addressof(raw)
    if not (
        text.data
        and text.size
        and text.size % 2 == 0
        and base + ctypes.sizeof(text) <= text.data
        and text.data + text.size <= base + used.value <= base + len(raw)
    ):
        raise Unsupported("Invalid owned WebView2 command line")
    return windows_arguments(ctypes.wstring_at(text.data, text.size // 2))


def renderer(job, child, profile):
    kernel = ctypes.WinDLL("kernel32")
    in_job = define(
        kernel, "IsProcessInJob", [w.HANDLE, w.HANDLE, ctypes.POINTER(w.BOOL)]
    )
    pid = define(kernel, "GetProcessId", [w.HANDLE], w.DWORD)
    member = w.BOOL()
    if (
        not in_job(child.handle, job.handle, ctypes.byref(member))
        or not member.value
        or pid(child.handle) != child.pid
        or child.poll() is not None
    ):
        raise Unsupported("Child identity or Job membership changed")
    path = ctypes.create_unicode_buffer(32768)
    size = w.DWORD(len(path))
    if not job.api.process_image(child.handle, 0, path, ctypes.byref(size)):
        raise Unsupported("Could not verify child executable")
    if Path(path.value).name.casefold() != "msedgewebview2.exe":
        return False
    argv = command_args(child.handle)
    if [arg for arg in argv if arg.startswith("--type=")] != ["--type=renderer"]:
        return False
    dirs = [Path(x.split("=", 1)[1]) for x in argv if x.startswith("--user-data-dir=")]
    expected = profile / "profiles" / "Default" / "WebView2"
    if (
        len(dirs) != 1
        or not dirs[0].is_absolute()
        or dirs[0].resolve(strict=True) not in (expected, expected / "EBWebView")
    ):
        raise Unsupported(
            "Renderer data directory did not match our disposable profile"
        )
    return True


def stop_renderer(job, profile):
    # Hold the discovery handles through the final check to prevent PID reuse.
    with ExitStack() as handles:
        candidates = []
        try:
            for pid in job.pids():
                if pid == job.process.pid:
                    continue
                child = ChildProcess(pid)
                handles.callback(child.close, child.handle)
                if renderer(job, child, profile):
                    candidates.append(child)
            if len(candidates) != 1:
                raise Unsupported(
                    f"Expected exactly one renderer, found {len(candidates)}"
                )
            target = ChildProcess(candidates[0].pid, allow_termination=True)
            handles.callback(target.close, target.handle)
            if (
                job.api.wait_handle(job.process.process, 0) != WAIT_TIMEOUT
                or candidates[0].poll() is not None
                or target.pid not in job.pids()
                or not renderer(job, target, profile)
            ):
                raise Unsupported("Astra or renderer identity changed")
        except OSError as error:
            raise Unsupported("Could not open and verify owned processes") from error
        target.kill()
        if job.api.wait_handle(target.handle, 5000) != 0:
            raise RuntimeError("Renderer did not exit")
        return target.pid


def main_frame(job, timeout):
    frame = wait_for(lambda: job.main_window("Astra"), timeout)
    if not frame:
        raise RuntimeError("Astra frame did not appear")
    return frame


def expect(job, frame, server, timeout, report, title, beacon=None):
    def matches():
        if (
            job.api.wait_handle(job.process.process, 0) != WAIT_TIMEOUT
            or job.api.pid(frame) != job.process.pid
        ):
            raise RuntimeError("Expected Astra process or frame disappeared")
        return job.owned_title(frame) == title and (
            beacon is None or server.beacons(beacon) > 0
        )

    if not wait_for(matches, timeout):
        raise RuntimeError(f"Did not observe {title!r} and its expected fixture state")
    report["titles"].append(title)


def next_document(server, title, beacon):
    # Each phase serves a distinct document at the original saved URL. A
    # cached title or beacon from the previous renderer cannot satisfy it.
    server.html = f"""<!doctype html><title>{title}</title><h1>{title}</h1>
    <script>
    const frames = new Promise(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const background = new Promise(resolve => setTimeout(resolve, 500));
    Promise.race([frames, background]).then(() => fetch('/smoke/ready/{beacon}', {{cache:'no-store'}}));
    </script>""".encode("utf-8")


def check(browser, server, profile, timeout, report, desktop):
    url = server.url("one")
    argv, env = browser_command(browser, profile, [url], "fresh")
    with Job(Windows(), argv, env, desktop=desktop) as job:
        frame = main_frame(job, timeout)
        report["astra_pid"] = job.process.pid
        expect(job, frame, server, timeout, report, "Astra Fixture One — Astra", "one")
        initial = astra_session(profile, timeout)
        if not initial.dirty or initial.urls != (url,):
            raise RuntimeError("Initial fixture tab and running marker were not saved")

        for title, beacon in (
            ("Reloaded fixture", "two"),
            ("Reloaded fixture again", "three"),
        ):
            pid = stop_renderer(job, profile)
            report["renderer_pids"].append(pid)
            expect(job, frame, server, timeout, report, FAILED)
            next_document(server, title, beacon)
            job.key(frame, 0x74)  # F5
            expect(job, frame, server, timeout, report, f"{title} — Astra", beacon)
            report["reload_beacons"][beacon] = server.beacons(beacon)

        # Close with the renderer still down, then restore without adding a URL.
        report["renderer_pids"].append(stop_renderer(job, profile))
        expect(job, frame, server, timeout, report, FAILED)
        if not job.graceful_exit("Astra"):
            raise RuntimeError("Astra did not close while the renderer was down")

    def verify_saved_layout(dirty):
        try:
            current = astra_session(profile, timeout)
        except Unsupported as error:
            raise RuntimeError("Previously saved fixture session became unreadable") from error
        if current.dirty != dirty or current.layout != initial.layout:
            raise RuntimeError("The run marker or saved tab identity changed unexpectedly")

    verify_saved_layout(dirty=False)
    report["closed_session_preserved"] = True
    next_document(server, "Restored fixture after restart", "four")
    argv, env = browser_command(browser, profile, [], "restore")
    with Job(Windows(), argv, env, desktop=desktop) as job:
        report["restored_astra_pid"] = job.process.pid
        frame = main_frame(job, timeout)
        expect(
            job, frame, server, timeout, report, "Restored fixture after restart — Astra", "four"
        )
        verify_saved_layout(dirty=True)
        report["restored_session"] = {
            "window_id": initial.window_id,
            "tab_id": initial.active_id,
            "beacons": server.beacons("four"),
        }
        if not job.graceful_exit("Astra"):
            raise RuntimeError("Restored Astra session did not close cleanly")
    verify_saved_layout(dirty=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/renderer-recovery"))
    parser.add_argument("--timeout", type=positive_seconds, default=30)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or not exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as stream:
        report = {
            "executable": str(exe),
            "sha256": hashlib_file(stream),
            "titles": [],
            "renderer_pids": [],
            "reload_beacons": {},
        }
    browser = Browser("Astra", exe, "")
    profile = disposable_profile()
    try:
        verify_profile_policy(browser)
        with loopback_fixture() as server:
            run_on_desktop(
                lambda desktop: check(browser, server, profile, args.timeout, report, desktop)
            )
        report["status"] = "passed"
    except Unsupported as error:
        report.update(status="unsupported", reason=str(error))
    except (OSError, RuntimeError) as error:
        report.update(status="failed", reason=str(error))
    finally:
        report["profile_removed"] = remove_profile(profile)
    result = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return {"passed": 0, "failed": 1, "unsupported": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
