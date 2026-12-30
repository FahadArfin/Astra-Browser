"""Verify a synthetic loopback sign-in survives a clean Astra restart."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
import hashlib
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from secrets import token_hex
import subprocess
import sys
import threading
from unittest.mock import patch

from features import FeatureRun
from isolated_checks import check_desktop
from msaa_live import require
from smoke import Browser, SmokeFailure, WM_CLOSE
from wizard import disposable_workspace


COOKIE = "astra_fixture_session"
SIGNED_IN = "Astra fixture signed in"
SIGNED_OUT = "Astra fixture signed out"


class SignInHandler(BaseHTTPRequestHandler):
    def respond(self, status, body=b"", **headers):
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.headers.get("Host") != self.server.authority:
            return self.send_error(400)
        if self.path == "/sign-in":
            return self.respond(200, b"""<!doctype html><link rel="icon" href="data:,">
                <title>Astra fixture sign-in</title>
                <form method="post" action="/sign-in"></form>
                <script>document.forms[0].requestSubmit();</script>""")
        if self.path not in ("/session?before", "/session?issued", "/session?restarted"):
            return self.send_error(404)
        cookie = SimpleCookie(self.headers.get("Cookie", "")).get(COOKIE)
        signed_in = cookie is not None and cookie.value == self.server.session_value
        title = SIGNED_IN if signed_in else SIGNED_OUT
        self.server.record((self.path, signed_in))
        self.respond(200, f'<!doctype html><link rel="icon" href="data:,"><title>{title}</title>'.encode())

    def do_POST(self):
        if (self.path != "/sign-in" or self.headers.get("Host") != self.server.authority
                or self.headers.get("Origin") != self.server.origin):
            return self.send_error(400)
        self.server.record("issued")
        self.respond(303, Location="/session?issued",
                     Set_Cookie=f"{COOKIE}={self.server.session_value}; Max-Age=3600; Path=/; HttpOnly; SameSite=Strict")

    def log_message(self, *_args):
        pass


class SignInServer(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), SignInHandler)
        self.authority = f"127.0.0.1:{self.server_port}"
        self.origin = f"http://{self.authority}"
        self.session_value = token_hex(16)
        self.events = Counter()
        self.lock = threading.Lock()

    def record(self, event):
        with self.lock:
            self.events[event] += 1

    def count(self, event):
        with self.lock:
            return self.events[event]


@contextmanager
def fixture():
    with SignInServer() as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class LoginPersistence(FeatureRun):
    @contextmanager
    def launch(self, label):
        output = self.args.out / label
        output.mkdir(exist_ok=True)
        self.browser = Browser(self.native, self.args.exe, self.profile, output, restore=False)
        try:
            self.frame = self.wait("the owned Astra window", self.first_frame)
            yield self.browser.process.pid
            self.browser.post(self.frame, WM_CLOSE)
            require(self.browser.process.wait(timeout=5) == 0, f"Astra did not exit normally after {label}")
        finally:
            self.browser.cleanup()

    def expect_session(self, path, *, signed_in, navigate=True):
        url = self.fixture.origin + path
        if navigate:
            self.browser.navigate(self.frame, url)
        title = SIGNED_IN if signed_in else SIGNED_OUT
        self.wait(title, lambda: self.fixture.count((path, signed_in))
                  and self.browser.state(self.frame) == (f"{title} — Astra", url))

    def run(self, checks):
        with self.launch("before-restart") as first_pid:
            self.expect_session("/session?before", signed_in=False)
            checks["initially_signed_out"] = True
            self.browser.navigate(self.frame, self.fixture.origin + "/sign-in")
            self.expect_session("/session?issued", signed_in=True, navigate=False)
            require(self.fixture.count("issued") == 1, "Expected the fixture to issue one session")
            checks["fixture_sign_in"] = True
        checks["normal_exit"] = True
        with self.launch("after-restart") as next_pid:
            require(first_pid != next_pid, "Expected a fresh Astra process")
            self.expect_session("/session?restarted", signed_in=True)
            require(self.fixture.count("issued") == 1, "Restart issued a new fixture session")
        checks["same_fixture_session_after_restart"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    check_desktop()
    args.timeout = 6
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {"ASTRA-0374": {}}}
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with disposable_workspace() as profile, fixture() as server:
            env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server={server.origin} --proxy-bypass-list=127.0.0.1"
            )
            with patch.dict(os.environ, env, clear=True):
                LoginPersistence(args, server, profile).run(report["checks"]["ASTRA-0374"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
