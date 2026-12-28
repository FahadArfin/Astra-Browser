"""Opt-in guest Bluesky feed check in a disposable Astra process and desktop."""

import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
from statistics import median
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = next(parent for parent in HERE.parents if (parent / "benchmarks/runner.py").is_file())
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "benchmarks")]

from feed_control import loopback_control
from feed_render import OwnedCapture
from isolated_checks import check_desktop
from isolated_desktop import run_on_desktop
from ram_delta import WindowsMetrics, runner
from site_diagnostics import Aggregates, DiagnosticProtocol, Unsupported as DiagnosticUnsupported
from smoke import SmokeFailure
from wheel_live import IsolatedWheel, WEBVIEW_RENDER_CLASS, WM_MOUSEWHEEL


URL = "https://bsky.app/profile/bsky.app"
API_ORIGINS = ["https://public.api.bsky.app", "https://api.bsky.app", "https://bsky.app",
               "https://bsky.social", "https://api.bsky.social"]
API_PATH = "/xrpc/app.bsky.feed.getAuthorFeed"
SAMPLE_MS = 10_000
WHEEL_INTERVAL = 0.09
WHEEL_SECONDS = 9.6
WHEEL_DELTA = -360
MAX_FRAME_GAP = 500
MAX_P95_GAP = 80
MAX_MOTION_GAP = 1600
MEMORY_KEYS = ("private_ws_bytes", "private_commit_bytes", "process_count")


def observe(protocol, session, context, expression):
    reply = protocol.rpc("Runtime.evaluate", {
        "expression": expression, "contextId": context, "returnByValue": True,
    }, session, timeout=1.5)
    value = reply.get("result", {}).get("value")
    if reply.get("exceptionDetails") or not isinstance(value, dict):
        raise SmokeFailure("The page observer did not return aggregate telemetry")
    return value


def arm(protocol, url, origins):
    def find_target():
        targets = protocol.tabs()
        matching = [tab for tab, target_url in targets.items() if target_url == url]
        return matching[0] if len(matching) == 1 else None

    tab = runner.wait_for(find_target, 8, 0.25)
    if not tab:
        raise SmokeFailure("The expected public feed did not open as an owned WebView2 target")
    session = protocol.rpc("Target.attachToTarget", {"targetId": tab, "flatten": True})["sessionId"]
    def matching_frame():
        frame = protocol.rpc("Page.getFrameTree", session=session)["frameTree"]["frame"]
        return frame if frame["url"] == url and "parentId" not in frame else None

    frame = runner.wait_for(matching_frame, 8, 0.2)
    if not frame:
        raise SmokeFailure("The selected target did not commit the expected main document")
    context = protocol.rpc("Page.createIsolatedWorld", {
        "frameId": frame["id"], "worldName": "AstraFeedObserver",
    }, session)["executionContextId"]
    source = (HERE / "feed_telemetry.js").read_text(encoding="utf-8-sig")
    # Keep the page observer installation separate from feed readiness polling.
    readiness = """
    ({
      expected_page: location.href === %s && window === window.top,
      visible: document.visibilityState === 'visible',
      y: scrollY,
      height: document.scrollingElement.scrollHeight,
      viewport: innerHeight,
      mounted_cards: document.querySelectorAll(
        '[data-testid="postsFeed"] [data-testid^="feedItem-by-"]').length
    })
    """ % json.dumps(url)

    def ready():
        initial = observe(protocol, session, context, readiness)
        if (initial["expected_page"] and initial["visible"] and initial["y"] <= 1
                and initial["viewport"] > 0 and initial["height"] >= 2 * initial["viewport"]
                and initial["mounted_cards"] >= 3):
            return initial
        return None

    if not runner.wait_for(ready, 12, 0.25):
        raise SmokeFailure("The guest profile did not render an initially scrollable feed")
    time.sleep(0.55)
    config = json.dumps({"url": url, "apiOrigins": origins, "apiPath": API_PATH, "sampleMs": SAMPLE_MS})
    initial = observe(protocol, session, context, source.rstrip() + "(" + config + ")")
    return initial, lambda: observe(protocol, session, context, "globalThis.astraFeedSnapshot()")


def memory_sample(job, metrics, started):
    for _ in range(2):
        pids = job.pids()
        names = job.api.image_names(pids)
        reading = metrics.sample(pids)
        if (job.process.pid in pids and names.get("msedgewebview2.exe", 0)
                and sum(names.values()) == len(pids) and job.pids() == pids
                and all(reading[key] is not None for key in MEMORY_KEYS)):
            return {"at_seconds": round(time.perf_counter() - started, 3),
                    **{key: reading[key] for key in MEMORY_KEYS}}
    raise SmokeFailure("The owned Astra and WebView2 process memory sample was incomplete")


def verify(initial, sample, posts):
    if not sample["expected_page"] or not sample["visible"] or sample["hidden"] or sample["changed_page"]:
        raise SmokeFailure("The original feed did not remain visible")
    if (not sample["done"] or sample["trusted_wheels"] < posts * 0.8
            or sample["input_span_ms"] < 8500 or sample["motion_span_ms"] < 7000
            or sample["max_motion_gap_ms"] > MAX_MOTION_GAP
            or sample["y"] < initial["viewport"] * 6):
        raise SmokeFailure("Trusted native wheel motion stalled or failed to sustain the sample")
    if (sample["cursor_http_failures"] or sample["cursor_completions"] < 2
            or len(sample["pages"]) < 2 or sample["height"] <= initial["height"]):
        raise SmokeFailure("Two cursor responses did not extend the feed into newly visible cards")
    if sample["first_frame_delay_ms"] is None or sample["first_frame_delay_ms"] > MAX_FRAME_GAP:
        raise SmokeFailure("The first scrolling frame callback exceeded the stall limit")
    for scope in ("all_frames", "moving_frames"):
        timing = sample[scope]
        if (timing["count"] < 25 or timing["p95_ms"] is None or timing["p95_ms"] > MAX_P95_GAP
                or timing["max_ms"] > MAX_FRAME_GAP):
            raise SmokeFailure(f"{scope} failed the frame callback pacing limits")


def exercise(job, protocol, wheel, report, url, origins, frame, browser):
    report["stage"] = "feed_ready"
    report["initial"], snapshot = arm(protocol, url, origins)
    report["stage"] = "native_wheel_and_measure"
    found = runner.wait_for(lambda: wheel.target(browser, frame), 2)
    if not found:
        raise SmokeFailure("An owned render widget did not cover the visible pane center")
    target, point = found
    target_pid = job.api.pid(target)
    if not all(-32768 <= v <= 32767 for v in (point.x, point.y)):
        raise SmokeFailure("The test point exceeds Win32 wheel coordinates")
    coordinates = ctypes.c_int32(((point.y & 0xFFFF) << 16) | (point.x & 0xFFFF)).value
    delta = (WHEEL_DELTA & 0xFFFF) << 16

    report.update(wheel_posts=0, wheel_target_class=WEBVIEW_RENDER_CLASS, memory_samples=[])
    with WindowsMetrics() as metrics:
        started = time.perf_counter()
        report["memory_samples"].append(memory_sample(job, metrics, started))
        started = next_post = time.perf_counter()
        next_memory = started + 2
        while next_post < started + WHEEL_SECONDS:
            time.sleep(max(0, next_post - time.perf_counter()))
            if job.api.pid(target) != target_pid or not browser.native.visible(target):
                raise SmokeFailure("The owned WebView2 render widget changed during scrolling")
            if not job.post_owned(target, WM_MOUSEWHEEL, delta, coordinates):
                raise SmokeFailure("The owned WebView2 render widget rejected WM_MOUSEWHEEL")
            report["wheel_posts"] += 1
            now = time.perf_counter()
            if now >= next_memory:
                state = report["sample"] = snapshot()
                if not state["expected_page"] or not state["visible"] or state["hidden"]:
                    raise SmokeFailure("The expected feed changed or stopped being visible")
                report["memory_samples"].append(memory_sample(job, metrics, started))
                next_memory += 2
            next_post = now + WHEEL_INTERVAL

        def finished():
            state = report["sample"] = snapshot()
            return state if state["done"] else None

        result = runner.wait_for(finished, 2, 0.15)
        if not result:
            raise SmokeFailure("The frame observer did not finish after native wheel input")
        report["memory_samples"].append(memory_sample(job, metrics, started))
    if len(report["memory_samples"]) < 6:
        raise SmokeFailure("There were insufficient in-scroll process memory measurements")
    for key in MEMORY_KEYS[:2]:
        samples = [row[key] for row in report["memory_samples"]]
        report[key] = {"before_wheel": samples[0], "end": samples[-1], "peak_sample": max(samples),
                       "active_median": median(samples[1:-1])}
    verify(report["initial"], result, report["wheel_posts"])


def owned_window_state(job, wheel):
    pids = job.pids()
    native = wheel.native()
    windows = []

    @native.enumerator
    def visit(hwnd, _):
        if native.pid(hwnd) in pids:
            name = job.api.class_name(hwnd)
            windows.append({"class": name if name == "AstraBrowserFrame" else "other",
                            "visible": bool(native.visible(hwnd)), "bounds": job.api.bounds(hwnd)})
        return True

    native.enum_windows(visit, 0)
    return {"owned_processes": len(pids), "app_process_alive": job.process.pid in pids,
            "windows": windows}


def run(desktop, exe, report, url, origins):
    wheel = IsolatedWheel()
    with exe.open("rb") as binary:
        report["sha256"] = runner.hashlib_file(binary)
    browser = runner.Browser("Astra", exe, report["sha256"])
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        port = runner.debug_port()
        argv, env = runner.browser_command(browser, profile, [url], "fresh", port)
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
        with runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
            protocol = None
            try:
                report["stage"] = "owned_frame"
                frame = runner.wait_for(lambda: job.main_window("Astra"), 8)
                if not frame:
                    report["startup_window_state"] = owned_window_state(job, wheel)
                    raise SmokeFailure("The isolated Astra frame did not appear")
                browser = OwnedCapture(job)
                report["stage"] = "verify_frame_desktop"
                wheel.window_thread(browser, frame)
                report["stage"] = "owned_loopback_debugger"
                protocol = DiagnosticProtocol(job, "Astra", port, 8, Aggregates())
                report["webview2_version"] = protocol.profile_product
                exercise(job, protocol, wheel, report, url, origins, frame, browser)
            finally:
                try:
                    if protocol:
                        protocol.close()
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra", seconds=3)
        if not report["graceful_exit"]:
            raise SmokeFailure("The disposable Astra job did not close gracefully")
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=8)
    if not report["profile_removed"]:
        raise SmokeFailure("The disposable Astra profile could not be removed")


def launch_worker(desktop, args):
    mode = "--public-bluesky" if args.public_bluesky else "--loopback-control"
    command = [sys.executable, "-B", str(Path(__file__).resolve()), "--worker", mode,
               "--exe", str(args.exe), "--out", str(args.out)]
    env = {**os.environ, "ASTRA_DIAGNOSTIC_DESKTOP": desktop, "PYTHONUTF8": "1"}
    with runner.Job(runner.Windows(), command, env, desktop=desktop) as job:
        result = job.api.wait_handle(job.process.process, 50_000)
        if result == 258:
            raise SmokeFailure("The isolated feed worker did not finish")
        if result != 0:
            raise ctypes.WinError(ctypes.get_last_error())
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        get_exit_code = kernel.GetExitCodeProcess
        get_exit_code.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
        get_exit_code.restype = wintypes.BOOL
        code = wintypes.DWORD()
        if not get_exit_code(job.process.process, ctypes.byref(code)):
            raise ctypes.WinError(ctypes.get_last_error())
        return code.value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--public-bluesky", action="store_true",
                        help="open the fixed public Bluesky profile without signing in")
    mode.add_argument("--loopback-control", action="store_true",
                      help="verify the instrumentation against a loopback fixture")
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True, help="new report directory")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or not exe.is_file() or exe.name.lower() != "astra.exe":
        parser.error("Use Windows and an existing Astra executable named astra.exe")
    args.exe, args.out = exe, args.out.resolve()
    if args.out.exists():
        parser.error("Use a new report directory")
    if not args.worker:
        try:
            result = run_on_desktop(lambda desktop: launch_worker(desktop, args))
        except (OSError, SmokeFailure) as error:
            print(f"FAILED isolated worker: {type(error).__name__}", file=sys.stderr)
            return 1
        report_path = args.out / "results.json"
        if not report_path.is_file():
            print("FAILED isolated worker did not produce a report", file=sys.stderr)
            return 1
        print(report_path)
        return result
    check_desktop()
    desktop = os.environ["ASTRA_DIAGNOSTIC_DESKTOP"]
    os.chdir(ROOT)
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "target": URL if args.public_bluesky else "loopback control",
        "exe": str(exe), "requested_sample_ms": SAMPLE_MS,
        "wheel_delta": WHEEL_DELTA, "wheel_interval_seconds": WHEEL_INTERVAL,
        "limits": {"all_and_moving_rAF_p95_ms": MAX_P95_GAP, "max_rAF_gap_ms": MAX_FRAME_GAP,
                   "max_forward_motion_gap_ms": MAX_MOTION_GAP},
        "status": "failed",
    }
    started = time.perf_counter()
    try:
        if args.public_bluesky:
            run(desktop, exe, report, URL, API_ORIGINS)
        else:
            with loopback_control() as origin:
                run(desktop, exe, report, origin + "/control", [origin])
        report["status"] = "passed"
        report["stage"] = "complete"
    except (SmokeFailure, runner.Unsupported, DiagnosticUnsupported) as error:
        report["reason"] = str(error)
    except Exception as error:
        # Transport and runtime errors may contain raw endpoints. Record their class only.
        report["reason"] = type(error).__name__
        if isinstance(error, OSError) and getattr(error, "winerror", None) is not None:
            report["winerror"] = error.winerror
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(report["status"].upper(), report.get("reason", "Two live pages extended under native wheel input"))
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
