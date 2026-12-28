"""Check Astra's certificate rejection and HTTPS-only mode on an isolated desktop."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
from unittest.mock import patch

from features import FeatureRun, GW_OWNER
from isolated_checks import check_desktop
from msaa_live import ROLE_PUSH_BUTTON, client_for, require
from performance_settings import SETTINGS_TITLE, TAB_CONTROL, TCM_GETCURSEL
from smoke import Browser, SmokeFailure, VK_CONTROL, WM_GETTEXT, bind
from wizard import BM_CLICK, BM_GETCHECK, IDOK, WM_CHAR, WM_CONTEXTMENU


HOST = "secure-navigation.test"
PAGE_TITLE = "Astra secure navigation control"
CERTIFICATE_TITLE = "Most recent blocked certificate request"
FAILED_CUE = "Page failed to load. Connection details may be unavailable."
UPGRADE_REQUEST = "/upgrade?marker=local"
UPGRADE_ADDRESS = UPGRADE_REQUEST + "#retained"
HTTPS_ONLY_CONTROL = 607
TCM_SETCURFOCUS = 0x1330
STARTUP_PANE = 1


def server_context(directory):
    openssl = shutil.which("openssl")
    if not openssl and (git := shutil.which("git")):
        bundled = Path(git).parent.parent / "usr" / "bin" / "openssl.exe"
        if bundled.is_file():
            openssl = str(bundled)
    require(openssl, "OpenSSL is required on PATH or in the Git for Windows installation")
    key, cert = directory / "fixture.key", directory / "fixture.pem"
    subprocess.run(
        [openssl, "req", "-newkey", "rsa:2048", "-nodes", "-x509", "-sha256", "-days", "1",
         "-subj", f"/CN={HOST}", "-addext", f"subjectAltName=DNS:{HOST}",
         "-addext", "basicConstraints=critical,CA:FALSE", "-keyout", str(key), "-out", str(cert)],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        timeout=4, check=True,
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    return context


class PageHandler(BaseHTTPRequestHandler):
    def page(self):
        body = f'<!doctype html><link rel="icon" href="data:,"><title>{PAGE_TITLE}</title>'.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


class TlsHandler(PageHandler):
    def do_GET(self):
        self.server.record("tls_get")
        self.page()


class ProxyHandler(PageHandler):
    def do_CONNECT(self):
        server = self.server
        if self.path != server.authority:
            return self.send_error(403)
        server.record("connect")
        # The proxy terminates this fixture's connection itself. It never
        # resolves or dials the requested authority or any upstream address.
        self.send_response_only(200, "Connection established")
        self.end_headers()
        self.wfile.flush()
        self.connection.settimeout(2)
        try:
            with server.tls.wrap_socket(self.connection, server_side=True) as sock:
                TlsHandler(sock, self.client_address, server)
        except (ssl.SSLError, ConnectionError, TimeoutError):
            # The client can abort as soon as it sees the untrusted leaf.
            pass

    def do_GET(self):
        server = self.server
        host = self.headers.get("Host")
        if host == server.loopback and self.path == "/redirect":
            server.record("redirect")
            self.send_response(302)
            self.send_header("Location", f"{server.http}/landing")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if host == server.loopback and self.path == "/recovery":
            server.record("loopback_get")
        elif host == server.authority and self.path == f"{server.http}/landing":
            server.record("landing_get")
        elif host == server.authority and self.path == server.http + UPGRADE_REQUEST:
            server.record("upgrade_plaintext_get")
        else:
            return self.send_error(403)
        self.page()


class FixtureServer(ThreadingHTTPServer):
    def __init__(self, tls):
        super().__init__(("127.0.0.1", 0), ProxyHandler)
        self.tls = tls
        self.tls.set_servername_callback(self.client_hello)
        self.loopback = f"127.0.0.1:{self.server_port}"
        self.authority = f"{HOST}:{self.server_port}"
        self.http = f"http://{self.authority}"
        self.https = f"https://{self.authority}"
        self.hits = Counter()
        self.lock = threading.Lock()

    def client_hello(self, _sock, server_name, _context):
        if server_name != HOST:
            return ssl.ALERT_DESCRIPTION_UNRECOGNIZED_NAME
        self.record("client_hello")
        return None

    def count(self, name):
        with self.lock:
            return self.hits[name]

    def record(self, name):
        with self.lock:
            self.hits[name] += 1


@contextmanager
def fixture(tls):
    with FixtureServer(tls) as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class SecureNavigation(FeatureRun):
    def dialog(self, title):
        dialog = super().dialog(title)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                f"{title!r} is not a native modal owned by the fixture frame")
        return dialog

    def enable_https_only(self):
        self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, -1)
        menu = self.wait("Astra's browser menu", lambda: next(
            (hwnd for hwnd in self.windows() if self.class_name(hwnd) == "#32768"), None))
        self.browser.post(menu, WM_CHAR, ord("s"), 1)
        dialog = self.dialog(SETTINGS_TITLE)
        get_item = bind(ctypes.WinDLL("user32", use_last_error=True), "GetDlgItem",
                        wintypes.HWND, wintypes.HWND, ctypes.c_int)
        tabs = get_item(dialog, TAB_CONTROL)
        self.scalar(tabs, TCM_SETCURFOCUS, STARTUP_PANE)
        require(self.scalar(tabs, TCM_GETCURSEL) == STARTUP_PANE, "Startup settings did not open")
        checkbox = get_item(dialog, HTTPS_ONLY_CONTROL)
        self.browser.require_owned(checkbox)
        require(self.native.visible(checkbox) and self.scalar(checkbox, BM_GETCHECK) == 0,
                "Expected to find the unchecked native HTTPS-only control")
        self.browser.post(checkbox, BM_CLICK)
        self.wait("the native HTTPS-only checkbox to be checked", lambda: self.scalar(checkbox, BM_GETCHECK) == 1)
        self.browser.post(get_item(dialog, IDOK), BM_CLICK)
        self.wait("native settings to save", lambda: dialog not in self.windows())

    def blank_tab(self):
        self.press(ord("T"), VK_CONTROL)
        self.wait("a blank native tab", lambda: self.browser.state(self.frame) == ("New tab — Astra", ""))

    def certificate_report(self, origin):
        expected_cue = [FAILED_CUE, origin]

        def open_diagnostic():
            with client_for(self, self.frame) as client:
                for child in client.children():
                    if (client.integer(13, "accRole", child) == ROLE_PUSH_BUTTON
                            and client.name(child) == "Site information"
                            and client.string(12, "accDescription", child).splitlines() == expected_cue):
                        client.invoke(child)
                        return True
            return False

        self.wait("the native failed connection cue", open_diagnostic)
        title = self.wait("site information or the certificate report", lambda: next(
            (title for hwnd in self.windows()
             if (title := self.title(hwnd)) in ("Site information", CERTIFICATE_TITLE)), None))
        if title == "Site information":
            self.select_row(self.dialog(title), CERTIFICATE_TITLE)
        dialog = self.dialog(CERTIFICATE_TITLE)
        edit = self.wait("native certificate report text", lambda: self.child(dialog, "Edit"))
        detail = ctypes.create_unicode_buffer(2048)
        self.browser.send(edit, WM_GETTEXT, len(detail), detail)
        lines = detail.value.splitlines()
        require(lines[:2] == [f"{CERTIFICATE_TITLE} in this tab", origin]
                and "WebView2 could not validate the certificate." in detail.value,
                "The native report did not identify the expected untrusted certificate origin")
        require("/upgrade" not in detail.value and "marker=" not in detail.value and "#retained" not in detail.value,
                "The native report exposed more than the fixture origin")
        self.close_dialog(dialog)
        return detail.value

    def check_certificate_rejection(self, address, expected_address):
        server = self.fixture
        client_hellos = server.count("client_hello")
        self.browser.navigate(self.frame, address)
        self.wait("a new matching TLS ClientHello and the expected HTTPS address", lambda:
                  server.count("client_hello") > client_hellos
                  and (self.browser.state(self.frame) or (None, None))[1] == expected_address)
        diagnostic = self.certificate_report(server.https)
        tls_gets = server.count("tls_get")
        require(tls_gets == 0, "The document with an untrusted certificate received a request")
        return {
            "native_report": diagnostic,
            "tls_gets": tls_gets,
            "matching_name_client_hellos": server.count("client_hello") - client_hellos,
        }

    def run(self, checks):
        server = self.fixture
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server=http://{server.loopback}"
        )
        with patch.dict(os.environ, env, clear=True):
            self.browser = Browser(self.native, self.args.exe, self.profile, self.args.out, restore=False)
        try:
            self.frame = self.wait("Astra main frame", self.first_frame)
            redirect = f"http://{server.loopback}/redirect"
            self.browser.navigate(self.frame, redirect)
            self.wait("the default HTTP redirect to display its target", lambda:
                      server.count("landing_get") == 1 and self.browser.state(self.frame) ==
                      (f"{PAGE_TITLE} — Astra", f"{server.http}/landing"))
            require(server.count("redirect") == 1 and server.count("connect") == 0,
                    "The control did not use one plaintext redirect and landing request")

            checks["control_requests"] = dict(server.hits)
            self.blank_tab()
            secure_address = server.https + UPGRADE_ADDRESS
            checks["ASTRA-0629"] = {
                "direct_https_with_default_settings": self.check_certificate_rejection(secure_address, secure_address),
            }

            self.enable_https_only()
            self.blank_tab()
            connects = server.count("connect")
            checks["after_enable"] = dict(server.hits)
            self.browser.navigate(self.frame, redirect)
            self.wait("the native HTTPS-only redirect rejection", lambda:
                      server.count("redirect") == 2 and self.title(self.frame) ==
                      "HTTPS-only mode blocked this navigation — Astra")
            checks["after_redirect"] = dict(server.hits)
            require(server.count("landing_get") == 1 and server.count("connect") == connects,
                    "The blocked redirect reached its target or was replayed as HTTPS")

            self.blank_tab()
            checks["ASTRA-0606"] = self.check_certificate_rejection(server.http + UPGRADE_ADDRESS, secure_address)

            recovery = f"http://{server.loopback}/recovery"
            self.browser.navigate(self.frame, recovery)
            self.wait("the loopback HTTP recovery page", lambda:
                      server.count("loopback_get") == 1 and self.browser.state(self.frame) ==
                      (f"{PAGE_TITLE} — Astra", recovery))
            require(server.count("landing_get") == 1 and server.count("upgrade_plaintext_get") == 0
                    and server.count("tls_get") == 0,
                    "An insecure target or rejected TLS document received a request")
            checks["ASTRA-0607"] = {
                "upgraded_address": server.https + UPGRADE_ADDRESS,
                "plaintext_fallbacks": server.count("upgrade_plaintext_get"),
                "redirect_target_gets_before_and_after": [1, server.count("landing_get")],
                "loopback_http_recovered": True,
            }
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    check_desktop()
    args.timeout = 4
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {}}
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with tempfile.TemporaryDirectory(prefix="astra-secure-live-", ignore_cleanup_errors=True) as root:
            root = Path(root)
            with fixture(server_context(root)) as server:
                SecureNavigation(args, server, root / "profile").run(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
