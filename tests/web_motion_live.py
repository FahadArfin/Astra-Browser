"""Compare WebView2 page motion preference with Windows Animation effects."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

from smoke import FixtureHandler, Smoke, SmokeFailure, WM_CLOSE, loopback_fixture


TITLE = "Astra Web Motion Fixture"
PAGE_PATH = "/smoke/web-motion"
OBSERVATION_PATH = "/smoke/web-motion/observed"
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


def exercise(smoke, isolated, report):
    from performance_settings import START_FRESH
    from reduced_motion_live import preference
    from wheel_live import WEBVIEW_RENDER_CLASS
    from wizard import assert_equal

    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    smoke.blank_tab(frame)

    expected = report["preference_before"]
    report["preference_before_navigation"] = preference(isolated.user)
    assert_equal(report["preference_before_navigation"], expected, "Windows preference before navigation")
    url = f"http://127.0.0.1:{smoke.server.server_port}{PAGE_PATH}"
    browser.navigate(frame, url)
    smoke.wait("the loopback motion page selected", lambda: browser.state(frame) == (f"{TITLE} — Astra", url))
    smoke.wait("a WebView2 render widget in the owned pane", lambda: isolated.target(browser, frame))
    report["renderer_window_class"] = WEBVIEW_RENDER_CLASS

    def observations():
        with smoke.server.lock:
            return list(smoke.server.observations)

    rows = report["page_observations"] = smoke.wait("a page motion observation", observations)
    assert_equal(len(rows), 1, "Motion observation count")
    report["preference_after_observation"] = preference(isolated.user)
    assert_equal(report["preference_after_observation"], expected, "Windows preference after page observation")
    verify_observation(rows[0], reduced=not expected["animation_effects"])

    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--require-reduced", action="store_true")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.timeout = 6
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Use the isolated Windows desktop runner with an Astra executable")

    from isolated_checks import check_desktop
    from performance_settings import SettingsBrowser
    from reduced_motion_live import preference
    from wheel_live import IsolatedWheel
    from wizard import assert_equal, disposable_workspace

    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=False)
    with args.exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {
        "status": "failed",
        "sha256": digest,
        "scope": "Loopback WebView2 prefers-reduced-motion and authored CSS animation",
        "require_reduced": args.require_reduced,
    }
    try:
        report["preference_before"] = before = preference(isolated.user)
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
            browser = SettingsBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, report)
            finally:
                browser.cleanup()
        report["preference_after_exit"] = preference(isolated.user)
        assert_equal(report["preference_after_exit"], before, "Windows preference after exit")
        report["status"] = "passed"
        return 0
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        return 1
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Web motion {report['status']}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
