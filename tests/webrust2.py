"""Measure Astra's dedicated Servo launch on an isolated Windows desktop.

    python -B tests/webrust2.py --exe target/release/astra.exe ^
        --url https://www.youtube.com/watch?v=8aGhZQkoFbQ --out out/servo-youtube

The output contains job counters and a best-effort window capture for visual
review. The benchmark sends no input and leaves playback unverified.
"""

import argparse
import ctypes
from ctypes import wintypes as w
import json
import os
from pathlib import Path
from statistics import median
import sys
import time
from urllib.parse import urlsplit

from isolated_desktop import run_on_desktop
import smoke
import playback
from site_efficiency import METRICS, WindowsMetrics, public_url, runner


STARTUP_TIMEOUT = 20
SETTLE_SECONDS = 5
SAMPLE_SECONDS = 3
CONTROL_PAGE = b"""<!doctype html><meta charset=utf-8>
<title>WebRust2 local playback test</title>
<style>body {margin:0;background:#152033;color:white;font:24px sans-serif}
video {width:100%;height:70vh}p {margin:24px}</style>
<video id="v" src="clip.mp4" autoplay muted playsinline></video>
<p id="s">Measuring video support</p>
<script>
const video = document.querySelector("video");
video.muted = true;
function report() {
    const data = {
        mediaSource: typeof MediaSource !== "undefined",
        eme: typeof navigator.requestMediaKeySystemAccess === "function",
        h264: video.canPlayType('video/mp4; codecs="avc1.42E01E"'),
        av1: video.canPlayType('video/mp4; codecs="av01.0.08M.08"'),
        layout: video.getBoundingClientRect().width,
        time: video.currentTime,
        width: video.videoWidth,
        height: video.videoHeight,
        paused: video.paused,
        error: video.error ? video.error.code : null
    };
    document.querySelector("#s").textContent =
        "Media Source Extensions " + (data.mediaSource ? "available" : "unavailable") +
        " / playback " + data.time.toFixed(2) + " s";
    fetch("report", {method:"POST",body:JSON.stringify(data)});
}
report();
[1000,2500,4000,5500].forEach(ms => setTimeout(report, ms));
</script>"""
ASTRA, HELPER, SERVO = "astra.exe", "webrust2.exe", "servoshell.exe"


def target_url(value):
    if not value.isascii() or any(ord(c) <= 32 or ord(c) == 127 for c in value) or "\\" in value:
        raise argparse.ArgumentTypeError("use an ASCII URL without whitespace or backslashes")
    try:
        parts = urlsplit(value)
        if (
            parts.scheme in ("http", "https")
            and parts.hostname in ("127.0.0.1", "::1")
            and parts.username is None
            and parts.password is None
            and not parts.fragment
            and (parts.port is None or parts.port > 0)
        ):
            return value
    except ValueError as error:
        raise argparse.ArgumentTypeError("invalid loopback URL") from error
    return public_url(value)


class ProcessBasicInformation(ctypes.Structure):
    _fields_ = [
        ("exit_status", w.LONG),
        ("peb", w.LPVOID),
        ("affinity", ctypes.c_size_t),
        ("priority", w.LONG),
        ("pid", ctypes.c_size_t),
        ("parent_pid", ctypes.c_size_t),
    ]


class ServoJob:
    def __init__(self, job, exe, report):
        self.job, self.exe, self.report = job, exe, report
        self.api = job.api
        self.query = runner.define(
            ctypes.WinDLL("ntdll"), "NtQueryInformationProcess",
            [w.HANDLE, w.ULONG, w.LPVOID, w.ULONG, ctypes.POINTER(w.ULONG)], w.LONG,
        )
        self.in_job = runner.define(
            ctypes.WinDLL("kernel32"), "IsProcessInJob",
            [w.HANDLE, w.HANDLE, ctypes.POINTER(w.BOOL)],
        )

    def identify(self, pid):
        process = self.api.open_process(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not process:
            return None
        try:
            member = w.BOOL()
            basic = ProcessBasicInformation()
            path = ctypes.create_unicode_buffer(32768)
            length = w.DWORD(len(path))
            if not self.in_job(process, self.job.handle, ctypes.byref(member)) or not member.value:
                return None
            if self.query(process, 0, ctypes.byref(basic), ctypes.sizeof(basic), None) or basic.pid != pid:
                return None
            if not self.api.process_image(process, 0, path, ctypes.byref(length)):
                return None
            return {"pid": pid, "parent_pid": basic.parent_pid, "path": path.value}
        finally:
            self.api.close(process)

    def tree(self):
        pids = self.job.pids()
        if self.job.process.pid not in pids:
            raise RuntimeError("Astra exited before the dedicated Servo session completed")
        accounting = runner.JobAccounting()
        if not self.api.query_job(
            self.job.handle, 1, ctypes.byref(accounting), ctypes.sizeof(accounting), None
        ):
            raise ctypes.WinError(ctypes.get_last_error())
        processes = [self.identify(pid) for pid in pids]
        if any(item is None for item in processes) or pids != self.job.pids():
            return None
        self.report["last_observed_processes"] = processes
        self.report["job_processes_started"] = accounting.total
        system_console = Path(os.environ["SystemRoot"]) / "System32/conhost.exe"
        # Windows can allocate an invisible console for a console subsystem
        # binary even with CREATE_NO_WINDOW. Count its private RAM too.
        engines = [item for item in processes if Path(item["path"]) != system_console]
        names = [Path(item["path"]).name.lower() for item in engines]
        expected = (ASTRA, HELPER, SERVO)
        if len(names) != len(set(names)) or any(name not in expected for name in names):
            raise RuntimeError(f"Unexpected job process inventory: {', '.join(names)}")
        if len(names) != len(expected):
            return None
        members = dict(zip(names, engines))
        for item in processes:
            if Path(item["path"]) == system_console:
                if item["parent_pid"] not in (members[HELPER]["pid"], members[SERVO]["pid"]):
                    raise RuntimeError("Unexpected console owner")
                members[f"console-{item['pid']}"] = item
        if accounting.total != len(members):
            raise RuntimeError("Unaccounted process churn during the Servo launch")
        astra, helper, servo = (members[name] for name in expected)
        if (
            astra["pid"] != self.job.process.pid
            or Path(astra["path"]) != self.exe
            or helper["parent_pid"] != astra["pid"]
            or servo["parent_pid"] != helper["pid"]
        ):
            raise RuntimeError("Expected process chain Astra → WebRust2 → servoshell")
        return members

    def ready(self):
        members = self.tree()
        if not members:
            return None
        servo = members[SERVO]["pid"]
        for hwnd in self.api.windows({servo}):
            result = ctypes.c_size_t()
            if (
                self.api.pid(hwnd) == servo
                and self.api.send(hwnd, 0, 0, 0, 0x23, 250, ctypes.byref(result))
                and self.api.pid(hwnd) == servo
                and servo in self.job.pids()
            ):
                return members, hwnd
        return None

    def verify(self, members, hwnd):
        servo = members[SERVO]["pid"]
        if self.tree() != members or hwnd not in self.api.windows({servo}):
            raise RuntimeError("The verified Servo window or process tree changed")


class OwnedCapture(smoke.Browser):
    """Keep the existing timeout while pinning its capture worker to our desktop."""

    def __init__(self, job, servo):
        self.native = smoke.Native()
        self.job, self.servo = job, servo
        user = ctypes.WinDLL("user32", use_last_error=True)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        thread_id = runner.define(kernel, "GetCurrentThreadId", [], w.DWORD)
        get_desktop = runner.define(user, "GetThreadDesktop", [w.DWORD], w.HANDLE)
        self.desktop = get_desktop(thread_id())
        self.set_desktop = runner.define(user, "SetThreadDesktop", [w.HANDLE])
        if not self.desktop:
            raise ctypes.WinError(ctypes.get_last_error())

    def owns(self, hwnd):
        return self.native.pid(hwnd) == self.servo and self.servo in self.job.pids()

    def capture_owned(self, frame, flags, top_height=None):
        if not self.set_desktop(self.desktop):
            raise ctypes.WinError(ctypes.get_last_error())
        image = super().capture_owned(frame, flags, top_height)
        self.require_owned(frame)
        return image


def capture_window(job, hwnd, servo, out):
    errors = []
    image = None
    try:
        capture = OwnedCapture(job, servo)
        for flags in (smoke.PW_RENDERFULLCONTENT, 0):
            try:
                candidate = capture.capture(hwnd, flags)
            except (OSError, smoke.SmokeFailure) as error:
                errors.append(str(error))
                if "timed out" in str(error):
                    break
                continue
            image = candidate
            if len(set(image.samples())) >= 4:
                image.save(out / "servo-window.png")
                return {"status": "visual_review_required", "file": "servo-window.png"}
        if image:
            image.save(out / "servo-window.png")
            return {"status": "uniform_or_low_detail", "file": "servo-window.png", "errors": errors}
    except (OSError, smoke.SmokeFailure) as error:
        errors.append(str(error))
    return {"status": "unavailable", "errors": errors}


def measure(session, members, hwnd, result):
    job = session.job
    pids = sorted(item["pid"] for item in members.values())
    cpus = os.cpu_count() or 1
    rows = result["samples"] = []
    with WindowsMetrics() as counters:
        counters.sample(pids)  # Prime the rate counters.
        session.verify(members, hwnd)
        initial = previous_cpu = job.cpu_seconds()
        start = previous = time.perf_counter()
        for second in range(1, SAMPLE_SECONDS + 1):
            time.sleep(max(0, start + second - time.perf_counter()))
            session.verify(members, hwnd)
            cpu = job.cpu_seconds()
            now = time.perf_counter()
            values = counters.sample(pids)
            session.verify(members, hwnd)
            rows.append({
                "elapsed_seconds": round(now - start, 4),
                "cpu_percent": 100 * (cpu - previous_cpu) / (now - previous) / cpus,
                **values,
            })
            previous, previous_cpu = now, cpu
    readings = {key: [row[key] for row in rows if row[key] is not None] for key in METRICS}
    result.update(
        elapsed_seconds=round(now - start, 4),
        cpu_time_seconds=cpu - initial,
        mean_cpu_percent=100 * (cpu - initial) / (now - start) / cpus,
        valid_samples={key: len(values) for key, values in readings.items()},
        median={key: median(values) if values else None for key, values in readings.items()},
        sampled_peak={key: max(values) if values else None for key, values in readings.items()},
    )


def run(args, report, desktop):
    profile = runner.disposable_profile()
    try:
        system_root = Path(os.environ["SystemRoot"])
        env = {
            "SystemRoot": str(system_root),
            "SystemDrive": system_root.drive,
            "WINDIR": str(system_root),
            "PATH": os.pathsep.join(str(path) for path in (system_root / "System32", system_root)),
        }
        for key in ("APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME", "TEMP", "TMP"):
            directory = profile / key.lower()
            directory.mkdir()
            env[key] = str(directory)
        env["HOMEDRIVE"] = profile.drive
        env["HOMEPATH"] = str(Path(env["USERPROFILE"])).removeprefix(profile.drive)
        with runner.Job(runner.Windows(), [str(args.exe), "--webrust2", args.url], env, desktop=desktop) as job:
            session = ServoJob(job, args.exe, report)
            opened = runner.wait_for(session.ready, STARTUP_TIMEOUT)
            if not opened:
                raise RuntimeError("Timed out waiting for the owned servoshell window")
            members, hwnd = opened
            report["process_tree"] = members
            report["window"] = {
                "opened_after_seconds": round(time.perf_counter() - job.started, 4),
                "class": job.api.class_name(hwnd),
                "bounds": job.api.bounds(hwnd),
            }
            settle_until = time.perf_counter() + SETTLE_SECONDS
            while (remaining := settle_until - time.perf_counter()) > 0:
                session.verify(members, hwnd)
                time.sleep(min(remaining, 0.25))
            report["measurement"] = {}
            measure(session, members, hwnd, report["measurement"])
            report["window"]["title"] = job.owned_title(hwnd)
            report["capture"] = capture_window(job, hwnd, members[SERVO]["pid"], args.out)
            session.verify(members, hwnd)
            report["graceful_exit"] = bool(
                job.post_owned(hwnd, 0x10) and runner.wait_for(lambda: not job.pids(), 4)
            )
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True, help="built astra.exe")
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--url", type=target_url, help="public YouTube/Twitch HTTPS or numeric loopback URL")
    source.add_argument("--clip", type=Path, help="generated silent MP4 or WebM for the loopback probe")
    parser.add_argument("--out", type=Path, required=True, help="new local evidence directory")
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or args.exe.name.lower() != ASTRA or not args.exe.is_file():
        parser.error("use a built astra.exe on Windows")
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "started_utc": runner.timestamp(),
        "executable": str(args.exe),
        "url": args.url,
        "status": "incomplete",
        "desktop": "isolated",
        "settle_seconds": SETTLE_SECONDS,
        "sample_seconds": SAMPLE_SECONDS,
        "logical_cpus": os.cpu_count() or 1,
        "scope": "Entire verified Astra, WebRust2 and servoshell job",
        "playback": "unverified",
        "page_content": "requires visual review",
    }
    try:
        with args.exe.open("rb") as executable:
            report["sha256"] = runner.hashlib_file(executable)
        if args.clip:
            clip = args.clip.resolve(strict=True)
            if not clip.is_file() or clip.suffix not in (".mp4", ".webm"):
                parser.error("expected an MP4 or WebM test clip")
            with playback.fixture(clip, "autoplay", document=CONTROL_PAGE) as (url, events):
                args.url = url
                run_on_desktop(lambda desktop: run(args, report, desktop))
                records = []
                while not events.empty():
                    records.append(events.get_nowait())
                report["fixture"] = records
                if not records or not records[-1]["layout"]:
                    raise RuntimeError("No confirmed JavaScript layout on the loopback fixture")
                last = records[-1]
                advanced = (
                    last["width"] and last["height"] and not last["error"]
                    and any(last["time"] - r["time"] > 0.5 for r in records[:-1])
                )
                report["page_content"] = "loopback layout confirmed"
                report["playback"] = "media clock advanced" if advanced else "no confirmed progress"
        else:
            run_on_desktop(lambda desktop: run(args, report, desktop))
        if report["profile_removed"]:
            report["status"] = "collected"
        else:
            report["error"] = "The disposable profile could not be removed"
    except Exception as error:
        report["error"] = str(error)[:500]
    path = args.out / "report.json"
    path.write_text(json.dumps(report, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
    print(path, report["status"])
    return int(report["status"] != "collected")


if __name__ == "__main__":
    sys.exit(main())
