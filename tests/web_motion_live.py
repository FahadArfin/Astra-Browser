"""Compare WebView2 page motion preference with Windows Animation effects."""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from unittest.mock import patch

from smoke import FixtureHandler, Smoke, SmokeFailure, WM_CLOSE, bind, loopback_fixture


TITLE = "Astra Web Motion Fixture"
PAGE_PATH = "/smoke/web-motion"
OBSERVATION_PATH = "/smoke/web-motion/observed"
HOSTED_INPUT_DESKTOP = "hosted-input-desktop"
ISOLATED_DESKTOP = "isolated-non-input-desktop"
PAGE = b"""<!doctype html><meta charset="utf-8"><title>Astra Web Motion Fixture</title>
<link rel="icon" href="data:,">
<style>
  @keyframes fixture-motion { from { opacity: 0.7 } to { opacity: 1 } }
  #control { animation: fixture-motion 1s infinite alternate }
  @media (prefers-reduced-motion: no-preference) {
    #adaptive { --branch: normal; animation: fixture-motion 1s infinite alternate }
  }
  @media (prefers-reduced-motion: reduce) {
    #adaptive { --branch: reduced; animation: none }
  }
</style>
<div id="control">Unconditional animation</div>
<div id="adaptive">Animation responds to the system preference</div>
<script>
addEventListener('load', () => {
  const adaptive = document.getElementById('adaptive');
  const computed = getComputedStyle(adaptive);
  const observation = {
    reduce: matchMedia('(prefers-reduced-motion: reduce)').matches,
    no_preference: matchMedia('(prefers-reduced-motion: no-preference)').matches,
    css_branch: computed.getPropertyValue('--branch').trim(),
    adaptive_animation: computed.animationName,
    adaptive_animation_count: adaptive.getAnimations().length,
    control_animation_count: document.getElementById('control').getAnimations().length,
  };
  fetch('/smoke/web-motion/observed', {
    method: 'POST', headers: {'Content-Type': 'application/json'},
    body: JSON.stringify(observation),
  });
}, {once: true});
</script>"""


class MotionHandler(FixtureHandler):
    def do_GET(self):
        if self.path != PAGE_PATH:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.documents[PAGE_PATH] += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(PAGE)))
        self.end_headers()
        self.wfile.write(PAGE)

    def do_POST(self):
        if self.path != OBSERVATION_PATH:
            self.send_error(404)
            return
        try:
            size = int(self.headers.get("Content-Length", 0))
            if not 0 < size <= 1024:
                raise ValueError("Invalid observation length")
            observation = json.loads(self.rfile.read(size))
            if not isinstance(observation, dict):
                raise ValueError("Expected a motion observation object")
        except ValueError:
            self.send_error(400)
            return
        with self.server.lock:
            self.server.observations.append(observation)
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        self.send_error(403)


def verify_observation(observation, *, reduced):
    expected = {
        "reduce": reduced,
        "no_preference": not reduced,
        "css_branch": "reduced" if reduced else "normal",
        "adaptive_animation": "none" if reduced else "fixture-motion",
        "adaptive_animation_count": 0 if reduced else 1,
        "control_animation_count": 1,
    }
    for name, value in expected.items():
        actual = observation.get(name)
        if type(actual) is not type(value) or actual != value:
            raise SmokeFailure(f"Web motion {name} was {actual!r}, expected {value!r}")


def require_input_desktop():
    from wheel_live import UOI_IO

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    user = ctypes.WinDLL("user32", use_last_error=True)
    current_thread = bind(kernel, "GetCurrentThreadId", w.DWORD)
    thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
    object_info = bind(user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
                       w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD))
    desktop = thread_desktop(current_thread())
    receiving_input = w.BOOL()
    if not desktop or not object_info(
        desktop, UOI_IO, ctypes.byref(receiving_input), ctypes.sizeof(receiving_input), None,
    ) or not receiving_input.value:
        raise SmokeFailure("The hosted motion probe requires the disposable VM's input desktop")


def require_no_startup_error(browser):
    from wizard import DETAIL_TEXT

    # CoreWebView2 controller failures are reported in this native Astra dialog.
    # The title alone is also used by the browser, so require dialog and edit classes.
    for hwnd in browser.owned_windows():
        if browser.class_of(hwnd) != "#32770" or browser.caption(hwnd) != "Astra":
            continue
        for child in browser.owned_windows(hwnd):
            if browser.control_id(child) == DETAIL_TEXT and browser.class_of(child) == "Edit":
                detail = browser.edit_text(child).strip()
                if detail:
                    raise SmokeFailure(f"Astra reported a native startup error: {detail}")


def exercise(smoke, desktop, report):
    from performance_settings import START_FRESH
    from reduced_motion_live import preference
    from wheel_live import WEBVIEW_RENDER_CLASS
    from wizard import assert_equal

    browser = smoke.browser
    report["stage"] = "setup"
    setup = browser.dialog("Astra setup")
    desktop.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame", lambda: smoke.window_count(1))
    desktop.window_thread(browser, frame)
    smoke.blank_tab(frame)

    report["stage"] = "navigation"
    expected = report["preference_before"]
    report["preference_before_navigation"] = preference(desktop.user)
    assert_equal(report["preference_before_navigation"], expected, "Windows preference before navigation")
    url = f"http://127.0.0.1:{smoke.server.server_port}{PAGE_PATH}"
    browser.navigate(frame, url)

    def page_selected():
        require_no_startup_error(browser)
        return browser.state(frame) == (f"{TITLE} — Astra", url)

    smoke.wait("the loopback motion page selected", page_selected)
    report["stage"] = "renderer"
    smoke.wait("a WebView2 render widget in the owned pane", lambda: desktop.target(browser, frame))
    report["renderer_window_class"] = WEBVIEW_RENDER_CLASS

    def observations():
        with smoke.server.lock:
            return list(smoke.server.observations)

    report["stage"] = "observation"
    rows = report["page_observations"] = smoke.wait("a page motion observation", observations)
    assert_equal(len(rows), 1, "Motion observation count")
    report["preference_after_observation"] = preference(desktop.user)
    assert_equal(report["preference_after_observation"], expected, "Windows preference after page observation")
    verify_observation(rows[0], reduced=not expected["animation_effects"])

    report["stage"] = "exit"
    browser.post(frame, WM_CLOSE)
    report["astra_exit"] = browser.process.wait(timeout=smoke.args.timeout)
    assert_equal(report["astra_exit"], 0, "Astra clean exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--require-reduced", action="store_true")
    parser.add_argument("--hosted-display", action="store_true",
                        help="Use the input desktop of the disposable GitHub-hosted display job")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.timeout = 10 if args.hosted_display else 6
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Use the isolated Windows desktop runner with an Astra executable")

    from isolated_checks import check_desktop
    from hosted_display import hosted
    from permissions_live import HostedPermissionInput
    from reduced_motion_live import preference
    from wheel_live import IsolatedWheel
    from wizard import WizardBrowser, assert_equal, disposable_workspace

    with args.exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    if args.hosted_display:
        root = Path(__file__).resolve().parents[1]
        version = sys.getwindowsversion()
        if (not args.require_reduced or not hosted(os.environ) or version.platform_version[2] != 20348
                or version.product_type != 3 or root != Path(os.environ["GITHUB_WORKSPACE"]).resolve()
                or args.exe != root / "candidate/astra.exe" or digest != os.environ["ASTRA_BUILD_SHA256"]):
            parser.error("Hosted motion requires the exact candidate on the disposable Windows display job")
    else:
        check_desktop()
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "status": "failed",
        "sha256": digest,
        "scope": "Loopback WebView2 prefers-reduced-motion and authored CSS animation",
        "require_reduced": args.require_reduced,
        "desktop": HOSTED_INPUT_DESKTOP if args.hosted_display else ISOLATED_DESKTOP,
        "stage": "desktop",
    }
    try:
        if args.hosted_display:
            require_input_desktop()
            desktop = HostedPermissionInput()
            report["stage"] = "webview-policy"
            sys.path.insert(0, str(root / "benchmarks"))
            from runner import Browser, Unsupported, verify_profile_policy

            try:
                verify_profile_policy(Browser("Astra", args.exe, ""))
            except Unsupported as error:
                raise SmokeFailure(str(error)) from error
            report["webview_profile_policy_checked"] = True
        else:
            desktop = IsolatedWheel()
        report["stage"] = "preference"
        report["preference_before"] = before = preference(desktop.user)
        if before["high_contrast"] or (args.require_reduced and before["animation_effects"]):
            report.update(status="unverified", reason="This probe requires high contrast off and, "
                          "with --require-reduced, Windows Animation effects already off")
            return 2
        report["mode"] = "normal" if before["animation_effects"] else "reduced"
        with disposable_workspace() as workspace, loopback_fixture() as server:
            server.observations = []
            server.RequestHandlerClass = MotionHandler
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            report["stage"] = "launch"
            clean_env = {name: value for name, value in os.environ.items()
                         if not name.upper().startswith("WEBVIEW2_")}
            with patch.dict(os.environ, clean_env, clear=True):
                browser = WizardBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                if not args.hosted_display:
                    smoke.native = browser.native = desktop.native()
                exercise(smoke, desktop, report)
            finally:
                with server.lock:
                    report["document_requests"] = server.documents[PAGE_PATH]
                    report["observation_posts"] = len(server.observations)
                browser.cleanup()
        if args.hosted_display:
            require_input_desktop()
        if report["document_requests"] < 1:
            raise SmokeFailure("The server did not receive a request for the motion fixture")
        assert_equal(report["observation_posts"], 1, "Final motion observation count")
        report["preference_after_exit"] = preference(desktop.user)
        assert_equal(report["preference_after_exit"], before, "Windows preference after exit")
        report.update(stage="complete", status="passed")
        return 0
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        return 1
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Web motion {report['status']}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
