"""Observe GPU composition in the real Astra WebView2 with a local CSS fixture."""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import re
import socket
import sys
import time

from decoder import DiagnosticError, require_owned, target
from isolated_desktop import run_on_desktop
from ram_delta import runner
from smoke import loopback_fixture
from websockets.sync.client import connect


PAGE = b"""<!doctype html><title>Astra CSS composition fixture</title>
<link rel="icon" href="data:,">
<style>
body { background:repeating-linear-gradient(#243245 0 70px,#306050 70px 140px); min-height:6000px }
#panel { width:50vw; height:45vh; will-change:transform;
  background:repeating-linear-gradient(23deg,#176e80 0 15px,#ddc493 15px 30px) }
#panel.motion { animation:slide 900ms linear infinite alternate }
@keyframes slide { from { transform:translateX(0) } to { transform:translateX(32vw) } }
</style>
<div id="panel"></div>
<script>
let trustedWheels = 0;
addEventListener('wheel', e => { if (e.isTrusted && e.deltaY > 0) ++trustedWheels }, {passive:true});
</script>"""

PRESENT_EVENTS = {
    "DCompPresenter::Present", "DirectCompositionSurfaceWin::SwapBuffers",
    "DirectCompositionSurfaceWin::PostSubBuffer", "DCLayerTree::CommitAndClearPendingOverlays",
    "Display::DrawAndSwap", "SkiaOutputSurfaceImplOnGpu::SwapBuffers",
}
GPU_FEATURES = ("enabled", "enabled_on", "enabled_force", "disabled_software",
                "unavailable_software", "disabled_off", "unavailable_off")
DCOMP_PRESENT = {"DCompPresenter::Present", "DirectCompositionSurfaceWin::SwapBuffers",
                 "DirectCompositionSurfaceWin::PostSubBuffer"}
SCROLL_EVENTS = {"Handle On Impl", "InputHandlerProxy::HandleGestureScrollUpdate_Result",
                 "InputHandlerProxy::HandleGestureScrollUpdate", "InputHandler::ScrollUpdate"}


def browser_endpoint(job, port):
    require_owned(job, port)
    with closing(HTTPConnection("127.0.0.1", port, timeout=2)) as http:
        http.connect()
        require_owned(job, port)
        http.request("GET", "/json/version")
        response = http.getresponse()
        info = json.loads(response.read(16 * 1024)) if response.status == 200 else {}
    endpoint = info.get("webSocketDebuggerUrl", "")
    if not re.fullmatch(rf"ws://127\.0\.0\.1:{port}/devtools/browser/[A-Za-z0-9-]{{1,128}}", endpoint):
        raise DiagnosticError("The runtime did not advertise an IPv4 loopback browser endpoint")
    return endpoint


@contextmanager
def session(job, port, endpoint):
    require_owned(job, port)
    with socket.create_connection(("127.0.0.1", port), timeout=2) as sock:
        require_owned(job, port)
        sock.settimeout(None)
        with connect(endpoint, sock=sock, proxy=None, open_timeout=2, close_timeout=1) as wire:
            require_owned(job, port)
            yield CDP(wire)


class CDP:
    def __init__(self, wire):
        self.wire = wire
        self.sequence = 0

    def receive(self, deadline):
        return json.loads(self.wire.recv(timeout=max(0, deadline - time.monotonic())))

    def call(self, method, params=None, observe=None):
        self.sequence += 1
        self.wire.send(json.dumps({"id": self.sequence, "method": method, "params": params or {}}))
        deadline = time.monotonic() + 5
        while True:
            message = self.receive(deadline)
            if message.get("id") == self.sequence:
                if "error" in message:
                    raise DiagnosticError(f"WebView2 rejected {method}")
                return message["result"]
            if observe is not None:
                observe(message)

    def evaluate(self, expression):
        result = self.call("Runtime.evaluate", {"expression": expression, "returnByValue": True})
        if "exceptionDetails" in result:
            raise DiagnosticError("The composition fixture evaluation failed")
        return result["result"].get("value")


def gpu_info(browser):
    gpu = browser.call("SystemInfo.getInfo")["gpu"]
    device = gpu["devices"][0]
    features = gpu.get("featureStatus", {})
    aux = gpu.get("auxAttributes", {})
    return {
        "vendor_id": device.get("vendorId"), "device_id": device.get("deviceId"),
        "gpu_compositing": features.get("gpu_compositing") if features.get("gpu_compositing") in GPU_FEATURES else None,
        "direct_composition": aux.get("directComposition") if type(aux.get("directComposition")) is bool else None,
    }


def owned_gpu_and_renderers(browser, job):
    processes = browser.call("SystemInfo.getProcessInfo")["processInfo"]
    owned = job.pids()
    gpu, renderers = [], set()
    for process in processes:
        pid = process["id"]
        kind = process["type"].casefold()
        if kind not in ("gpu", "renderer") or pid not in owned:
            continue
        if job.api.image_names([pid]) != {"msedgewebview2.exe": 1}:
            continue
        if kind == "gpu":
            gpu.append(pid)
        else:
            renderers.add(pid)
    if len(gpu) != 1:
        raise DiagnosticError("No unique WebView2 GPU process was identified in the disposable job")
    return gpu[0], renderers


def trace(browser, page, pid, renderers, mode):
    counts = Counter()
    scroll = Counter()
    completed = None

    def observe(message):
        nonlocal completed
        if message.get("method") == "Tracing.dataCollected":
            for event in message["params"]["value"]:
                if event.get("ph") not in ("X", "B", "I", "i"):
                    continue
                name = event.get("name")
                if name in PRESENT_EVENTS and event.get("pid") == pid:
                    counts[name] += 1
                if name in SCROLL_EVENTS and event.get("pid") in renderers:
                    scroll[name] += 1
        elif message.get("method") == "Tracing.tracingComplete":
            completed = message.get("params", {}).get("dataLossOccurred", True)

    browser.call("Tracing.start", {"categories": "gpu,viz,input", "transferMode": "ReportEvents"})
    before = page.evaluate("[document.visibilityState,scrollY,trustedWheels]")
    if mode == "animated":
        page.evaluate("document.getElementById('panel').classList.add('motion')")
    time.sleep(0.3)
    first = page.evaluate("getComputedStyle(document.getElementById('panel')).transform")
    if mode == "scrolling":
        for _ in range(15):
            page.call("Input.dispatchMouseEvent", {
                "type": "mouseWheel", "x": 150, "y": 140, "deltaX": 0, "deltaY": 48,
            })
            time.sleep(0.070)
        time.sleep(0.35)
    else:
        time.sleep(1.4)
    last = page.evaluate("getComputedStyle(document.getElementById('panel')).transform")
    after = page.evaluate("[document.visibilityState,scrollY,trustedWheels]")
    browser.call("Tracing.end", observe=observe)
    deadline = time.monotonic() + 7
    while completed is None:
        observe(browser.receive(deadline))
    return {"visible_before_and_after": before[0] == after[0] == "visible", "css_transform_changed": first != last,
            "trace_data_loss": completed, "gpu_process_events": dict(sorted(counts.items())),
            "renderer_scroll_events": dict(sorted(scroll.items())), "scroll_delta_px": after[1] - before[1],
            "trusted_wheel_events": after[2] - before[2]}


def exercise(job, port, url, report):
    if not runner.wait_for(lambda: job.api.loopback_listener_owned(port, job.pids()), 6):
        raise DiagnosticError("No job-owned IPv4 loopback debugging listener appeared")
    endpoint = runner.wait_for(lambda: target(job, port, url), 5)
    if not endpoint:
        raise DiagnosticError("The loopback fixture was not the selected WebView2 page")
    with session(job, port, browser_endpoint(job, port)) as browser, session(job, port, endpoint) as page:
        version = browser.call("Browser.getVersion").get("product", "")
        report["browser_product"] = version if re.fullmatch(r"[a-zA-Z0-9 /._-]{1,80}", version) else None
        report["runtime_gpu"] = gpu_info(browser)
        pid, renderers = owned_gpu_and_renderers(browser, job)
        if not runner.wait_for(lambda: page.evaluate("document.readyState === 'complete'"), 3):
            raise DiagnosticError("The loopback CSS fixture did not finish loading")
        time.sleep(0.5)
        report["static"] = trace(browser, page, pid, renderers, "static")
        report["animated"] = trace(browser, page, pid, renderers, "animated")
        page.evaluate("document.getElementById('panel').classList.remove('motion')")
        time.sleep(0.3)
        report["scrolling"] = trace(browser, page, pid, renderers, "scrolling")
        if owned_gpu_and_renderers(browser, job)[0] != pid:
            raise DiagnosticError("The WebView2 GPU process changed during the trace")


def run(exe, desktop, report):
    browser = runner.Browser("Astra", exe, report["exe_sha256"])
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with loopback_fixture() as fixture:
            fixture.html = PAGE
            url = fixture.url("one")
            port = runner.debug_port()
            command, env = runner.browser_command(browser, profile, [url], "fresh", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            with runner.Job(runner.Windows(), command, env, desktop=desktop) as job:
                try:
                    exercise(job, port, url, report)
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra")
                    if not report["graceful_exit"]:
                        report["processes_remaining_before_job_close"] = len(job.pids())
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=3)


def assess(report):
    info = report["runtime_gpu"]
    static, animated, scrolling = (report[key] for key in ("static", "animated", "scrolling"))
    phases = (static, animated, scrolling)
    stable = all(phase["visible_before_and_after"] and not phase["trace_data_loss"] for phase in phases)
    idle_swaps = static["gpu_process_events"].get("Display::DrawAndSwap", 0)
    report["gpu_compositing_observed"] = (
        stable and animated["css_transform_changed"] and not static["css_transform_changed"]
        and info["gpu_compositing"] in GPU_FEATURES[:3]
        and animated["gpu_process_events"].get("Display::DrawAndSwap", 0) > idle_swaps
    )
    report["direct_composition_present_path_observed"] = (
        report["gpu_compositing_observed"] and info["direct_composition"] is True
        and sum(animated["gpu_process_events"].get(event, 0) for event in DCOMP_PRESENT)
            > sum(static["gpu_process_events"].get(event, 0) for event in DCOMP_PRESENT)
    )
    report["compositor_scroll_observed"] = (
        report["gpu_compositing_observed"] and scrolling["scroll_delta_px"] > 0
        and scrolling["trusted_wheel_events"] > 0 and not scrolling["css_transform_changed"]
        and scrolling["renderer_scroll_events"].get("Handle On Impl", 0) > 0
        and scrolling["renderer_scroll_events"].get("InputHandlerProxy::HandleGestureScrollUpdate_Result", 0) > 0
        and scrolling["gpu_process_events"].get("Display::DrawAndSwap", 0) > idle_swaps
    )
    if all(report[key] for key in ("gpu_compositing_observed", "direct_composition_present_path_observed",
                                   "compositor_scroll_observed", "profile_removed", "graceful_exit")):
        report["status"] = "passed"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    if sys.platform != "win32" or exe.name.casefold() != "astra.exe" or not exe.is_file():
        parser.error("Use an existing Windows Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as stream:
        report = {"status": "incomplete", "exe_sha256": runner.hashlib_file(stream)}
    try:
        run_on_desktop(lambda desktop: run(exe, desktop, report))
        assess(report)
    except DiagnosticError as error:
        report["error"] = str(error)
    except Exception as error:
        # Transport/protocol exceptions may include endpoint URLs.
        report["error"] = type(error).__name__
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
