"""Verify Astra's native address indicators and certificate reports on an isolated desktop."""

import argparse
import base64
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import tempfile
from unittest.mock import patch

from isolated_checks import check_desktop
from msaa_live import ROLE_PUSH_BUTTON, client_for, require
from origin_live import OriginRun
from secure_navigation_live import (
    CERTIFICATE_TITLE, FAILED_CUE, PAGE_TITLE, UPGRADE_ADDRESS, ProxyHandler,
    fixture, server_context,
)
from site_information import (
    COOKIES_AND_SITE_DATA, MORE_SITE_INFORMATION, SITE_INFORMATION, click_site_action,
    named_controls, open_blocked_certificate_action, open_site_subpanel, site_buttons, site_panel,
)
from smoke import Browser, SmokeFailure, VK_CONTROL
from tabs_live import bounds


CONNECTION = "Connection information"
VIEW_CERTIFICATE = "View server certificate"
HTTP_CUE = "HTTP is unencrypted. Avoid entering passwords or payment details."
HTTP_STATUS = "Unencrypted HTTP. Avoid entering sensitive information."
HTTP_SUMMARY = "HTTP · Connection is unencrypted"
ENCODED_CUE = "Check the spelling of this encoded domain before sharing information."
ENCODED_HOST = "xn--caf-dma.test"
ENCODED_REQUEST = "/encoded?marker=local"
EMBED_PARENT = "/origin-with-frame"
EMBED_CHILD = "/origin-frame"
EMBED_READY_TITLE = "Astra embedded origin loaded"
HTTPS_CUE = "HTTPS address. Open site information to check the connection."
HTTPS_STATUS = (
    "WebView2 reports an encrypted connection. Check the address before sharing sensitive information."
)
PUBLIC_HOST = "example.com"
PUBLIC_ORIGIN = f"https://{PUBLIC_HOST}"
PUBLIC_TITLE = "Example Domain — Astra"
VK_TAB = 0x09


# Validate the exact upstream peer independently using Windows' TLS and chain
# engine. Schannel can build public chains that OpenSSL's local bundle lacks.
REFERENCE_TLS = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$address = [Net.IPAddress]::Parse($env:ASTRA_REFERENCE_ADDRESS)
$client = [Net.Sockets.TcpClient]::new($address.AddressFamily)
try {
    $client.Connect($address, 443)
    $tls = [Net.Security.SslStream]::new($client.GetStream())
    try {
        $tls.AuthenticateAsClient($env:ASTRA_REFERENCE_HOST, $null,
            [Security.Authentication.SslProtocols]::None, $true)
        $leaf = [Security.Cryptography.X509Certificates.X509Certificate2]::new($tls.RemoteCertificate)
        try {
            $nameType = [Security.Cryptography.X509Certificates.X509NameType]::SimpleName
            $utcFormat = "yyyy-MM-dd HH:mm:ss 'UTC'"
            $culture = [Globalization.CultureInfo]::InvariantCulture
            $sha256 = [Security.Cryptography.SHA256]::Create()
            try { $fingerprint = [BitConverter]::ToString($sha256.ComputeHash($leaf.RawData)).Replace('-', '') }
            finally { $sha256.Dispose() }
            @{
                'Subject' = $leaf.GetNameInfo($nameType, $false)
                'Issuer' = $leaf.GetNameInfo($nameType, $true)
                'Valid from' = $leaf.NotBefore.ToUniversalTime().ToString($utcFormat, $culture)
                'Valid until' = $leaf.NotAfter.ToUniversalTime().ToString($utcFormat, $culture)
                'SHA-256 fingerprint' = $fingerprint
            } | ConvertTo-Json -Compress
        } finally { $leaf.Dispose() }
    } finally { $tls.Dispose() }
} finally { $client.Dispose() }
"""


class SecurityProxy(ProxyHandler):
    def do_GET(self):
        authority = f"{ENCODED_HOST}:{self.server.server_port}"
        host = self.headers.get("Host")
        if host == authority:
            if self.path == f"http://{authority}{ENCODED_REQUEST}":
                self.server.record("encoded_get")
                return self.page()
            if self.path == f"http://{authority}{EMBED_CHILD}":
                self.server.record("embedded_get")
                return self.page()
        if host == self.server.authority and self.path == self.server.http + EMBED_PARENT:
            body = (
                '<!doctype html><link rel="icon" href="data:,">'
                f'<title>{PAGE_TITLE}</title><iframe title="Local embedded page" '
                f'src="http://{authority}{EMBED_CHILD}" '
                f'onload="document.title=\'{EMBED_READY_TITLE}\'"></iframe>'
            ).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            return self.wfile.write(body)
        return super().do_GET()

    def do_CONNECT(self):
        if not self.server.public_https or self.path != f"{PUBLIC_HOST}:443":
            return super().do_CONNECT()

        # In the opt-in case, forward bytes for one fixed public authority.
        # WebView2 negotiates and validates TLS itself through the tunnel.
        try:
            upstream = socket.create_connection((PUBLIC_HOST, 443), timeout=5)
        except OSError:
            return self.send_error(502)
        with upstream:
            with self.server.lock:
                self.server.public_peers.add((upstream.family, upstream.getpeername()))
            self.server.record("public_tunnel")
            self.send_response_only(200, "Connection established")
            self.end_headers()
            self.wfile.flush()
            self.connection.settimeout(5)
            peers = {upstream: self.connection, self.connection: upstream}
            try:
                while readable := select.select(list(peers), [], [], 8)[0]:
                    for sender in readable:
                        data = sender.recv(65536)
                        if not data:
                            return
                        peers[sender].sendall(data)
            except OSError:
                pass


def read_reference_leaf(address):
    env = {**os.environ, "ASTRA_REFERENCE_ADDRESS": address, "ASTRA_REFERENCE_HOST": PUBLIC_HOST}
    script = base64.b64encode(REFERENCE_TLS.encode("utf-16-le")).decode("ascii")
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    response = subprocess.run(
        [str(powershell), "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", script],
        env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, encoding="utf-8",
        timeout=6, creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if response.returncode:
        raise SmokeFailure(f"Windows TLS validation failed for {address} (exit {response.returncode})")
    return json.loads(response.stdout)


class OriginSecurity(OriginRun):
    def indicator(self, *expected_lines, invoke=False):
        def read():
            with client_for(self, self.frame) as client:
                matches = []
                for child in client.children():
                    if client.integer(13, "accRole", child) != ROLE_PUSH_BUTTON:
                        continue
                    if (client.name(child) == SITE_INFORMATION
                            and client.string(12, "accDescription", child).splitlines() == list(expected_lines)):
                        matches.append(child)
                if not matches:
                    return None
                require(len(matches) == 1, "Expected one native origin indicator")
                child = matches[0]
                left, top, width, height = bounds(client, child)
                require(width > 0 and height > 0, "Native origin indicator has no visible bounds")
                if invoke:
                    client.invoke(child)
                return {"label": list(expected_lines), "bounds_size": [width, height],
                        "bounds": [left, top, width, height]}

        return self.wait(f"the native indicator for {expected_lines[-1]}", read)

    def connection_dialog(self, site):
        click_site_action(self, site, "Connection details")
        dialog = self.dialog(CONNECTION)
        lines = self.detail(dialog).splitlines()
        self.close_dialog(dialog)
        return lines

    def site_actions(self, site):
        main_actions = site_buttons(self, site)
        more = open_site_subpanel(self, site, "More", MORE_SITE_INFORMATION)
        more_actions = site_buttons(self, more)
        site = open_site_subpanel(self, more, "Back", SITE_INFORMATION)
        require(site_buttons(self, site) == main_actions,
                "Back did not restore the original Site information actions")
        return site, main_actions, more_actions

    def http(self, request, address, origin, event, *additional_cues):
        server = self.fixture
        before = server.count(event)
        self.browser.navigate(self.frame, request)
        self.wait("the plain HTTP fixture to render", lambda:
                  server.count(event) > before and
                  self.browser.state(self.frame) == (f"{PAGE_TITLE} — Astra", address))
        indicator = self.indicator(HTTP_CUE, *additional_cues, origin, invoke=True)
        site = site_panel(self)
        rect = wintypes.RECT()
        left, top, width, height = indicator["bounds"]

        def anchored():
            require(self.native.window_rect(site, ctypes.byref(rect)), "The Site information flyout has no bounds")
            gap = max(rect.top - (top + height), top - rect.bottom)
            return rect.left < left + width and left < rect.right and 0 < gap <= height

        self.wait("the Site information flyout to clear its toolbar button", anchored)
        summary = [name for _, name in named_controls(self, site, "Static")]
        require(origin in summary and HTTP_SUMMARY in summary,
                "The Site information flyout did not show the exact HTTP origin and warning")
        site, main_actions, more_actions = self.site_actions(site)
        expected_actions = ["Close", "Connection details", "Site permissions", COOKIES_AND_SITE_DATA, "More"]
        require(sorted(main_actions) == sorted(expected_actions),
                f"Unexpected HTTP Site information actions: {main_actions!r}")
        require(VIEW_CERTIFICATE not in more_actions and CERTIFICATE_TITLE not in more_actions,
                "The plain HTTP site listed a certificate or a stale blocked request")
        details = self.connection_dialog(site)
        require(details == [origin, "", HTTP_STATUS],
                f"Unexpected native HTTP connection details: {details!r}")
        return {"indicator": indicator, "connection_information": details,
                "flyout_bounds": [rect.left, rect.top, rect.right, rect.bottom],
                "flyout_actions": main_actions, "more_actions": more_actions,
                "http_requests": server.count(event) - before}

    def embedded_origin(self):
        server = self.fixture
        address = f"{server.http}{EMBED_PARENT}#top-level"
        title = f"{EMBED_READY_TITLE} — Astra"
        before = server.count("embedded_get")
        self.browser.navigate(self.frame, address)
        self.wait("the cross-origin frame to finish loading", lambda:
                  server.count("embedded_get") > before and
                  (self.browser.state(self.frame) or (None, None))[0] == title)
        state = self.browser.state(self.frame)
        require(state == (title, address), "The native address did not retain the top-level page")
        indicator = self.indicator(HTTP_CUE, server.http, invoke=True)
        details = self.connection_dialog(site_panel(self))
        require(details == [server.http, "", HTTP_STATUS],
                "The native connection details did not identify the top-level origin")
        return {"native_state": state, "indicator": indicator, "connection_information": details,
                "embedded_requests": server.count("embedded_get") - before}

    def blocked_certificate(self, evidence):
        server = self.fixture
        address = server.https + UPGRADE_ADDRESS
        self.press(ord("T"), VK_CONTROL)
        self.wait("a fresh tab for the TLS fixture", lambda:
                  self.browser.state(self.frame) == ("New tab — Astra", ""))
        before_hello = server.count("client_hello")
        before_connect = server.count("connect")
        self.browser.navigate(self.frame, address)
        try:
            self.wait("a new matching TLS ClientHello for the attempted address", lambda:
                      server.count("client_hello") > before_hello)
            self.wait("the failed HTTPS address in the native address edit", lambda:
                      (self.browser.state(self.frame) or (None, None))[1] == address)
        finally:
            evidence.update(matching_name_client_hellos=server.count("client_hello") - before_hello,
                            proxy_connects=server.count("connect") - before_connect,
                            native_state=self.browser.state(self.frame))
        indicator = self.indicator(FAILED_CUE, server.https, invoke=True)
        site = site_panel(self)
        evidence["flyout_actions"] = site_buttons(self, site)
        evidence["flyout_labels"] = [name for _, name in named_controls(self, site, "Static")]
        if self.child(site, "Edit"):
            evidence["flyout_detail"] = self.detail(site)
        open_blocked_certificate_action(self, CERTIFICATE_TITLE)
        dialog = self.dialog(CERTIFICATE_TITLE)
        lines = self.detail(dialog).splitlines()
        self.close_dialog(dialog)
        require(lines == [
            f"{CERTIFICATE_TITLE} in this tab", server.https, "",
            "WebView2 could not validate the certificate. Check the address and contact the site owner "
            "or your network administrator.", "",
            "The request may have been for an embedded resource or a page that never opened.",
        ], f"Unexpected native blocked certificate details: {lines!r}")
        return indicator, lines

    def public_certificate(self, evidence):
        evidence["status"] = "incomplete"
        address = PUBLIC_ORIGIN + "/"
        self.browser.navigate(self.frame, address)
        self.wait("the public HTTPS page to render through the allowlisted tunnel", lambda:
                  self.fixture.count("public_tunnel") > 0 and
                  self.browser.state(self.frame) == (PUBLIC_TITLE, address))
        indicator = self.indicator(HTTPS_CUE, PUBLIC_ORIGIN, invoke=True)
        site, main_actions, more_actions = self.site_actions(site_panel(self))
        require(CERTIFICATE_TITLE not in main_actions + more_actions,
                "A stale blocked request appeared on the public site")
        click_site_action(self, site, VIEW_CERTIFICATE)
        dialog = self.dialog("Server certificate")
        lines = self.detail(dialog).splitlines()
        self.close_dialog(dialog)
        evidence.update(indicator=indicator, server_certificate=lines,
                        proxy_tunnels=self.fixture.count("public_tunnel"))

        expected = [PUBLIC_ORIGIN, "", HTTPS_STATUS]
        require(lines[:3] == expected, "The public certificate dialog lacked a positive TLS assessment")
        fields = dict(line.split(": ", 1) for line in lines[3:] if ": " in line)
        require(all(fields.get(field) for field in (
            "Subject", "Issuer", "Protocol", "Cipher", "Valid from", "Valid until",
        )), "The public certificate dialog lacked complete leaf or transport metadata")
        require(fields["Protocol"].startswith("TLS") and "Certificate error" not in fields,
                "The public certificate dialog did not report error-free TLS")
        require(re.fullmatch(r"[0-9A-F]{64}", fields.get("SHA-256 fingerprint", "")) is not None,
                "The public certificate dialog lacked a complete SHA-256 fingerprint")
        dates = [datetime.strptime(fields[field], "%Y-%m-%d %H:%M:%S UTC").replace(tzinfo=timezone.utc)
                 for field in ("Valid from", "Valid until")]
        require(dates[0] < datetime.now(timezone.utc) < dates[1],
                "The reported public certificate is outside its validity period")

        # The independent handshake can negotiate a different cipher, but the
        # certificate for the observed peer must match exactly.
        with self.fixture.lock:
            peers = sorted(self.fixture.public_peers)
        references = evidence["independent_tls_leaves"] = []
        errors = evidence["independent_tls_errors"] = []
        evidence["independent_tls_verifier"] = "Windows Schannel and certificate chain policy"
        for _, address in peers:
            try:
                reference = read_reference_leaf(address[0])
            except (OSError, SmokeFailure, subprocess.SubprocessError, ValueError) as error:
                errors.append(str(error))
                continue
            references.append(reference)
            if reference["SHA-256 fingerprint"] == fields["SHA-256 fingerprint"]:
                require(all(fields[name] == value for name, value in reference.items()),
                        "The public certificate dialog disagreed with the independently parsed leaf")
                break
        else:
            raise SmokeFailure("No independently validated leaf matched the native SHA-256 fingerprint")

        self.indicator(HTTPS_CUE, PUBLIC_ORIGIN, invoke=True)
        details = self.connection_dialog(site_panel(self))
        require(details == expected, "Connection information disagreed with the server certificate")
        evidence["connection_information"] = details
        evidence["status"] = "verified"

    def run(self, checks):
        server = self.fixture
        env = {name: value for name, value in os.environ.items() if not name.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server=http://{server.loopback}"
        )
        with patch.dict(os.environ, env, clear=True):
            self.browser = Browser(self.native, self.args.exe, self.profile, self.args.out, restore=False)
        try:
            self.frame = self.wait("the owned Astra frame", self.first_frame)
            indicators = checks["L221"]
            certificates = checks["L220"]
            indicators["new_tab"] = self.indicator("New tab · No site connection")

            # Redirect from loopback to the reserved fixture hostname using the local proxy.
            redirect = f"http://{server.loopback}/redirect"
            indicators["http"] = self.http(redirect, f"{server.http}/landing", server.http, "landing_get")
            require(server.count("redirect") == 1 and server.count("landing_get") == 1
                    and server.count("connect") == 0,
                    "The HTTP control unexpectedly attempted TLS")
            checks["L638"]["cross_origin_frame"] = self.embedded_origin()

            # The reserved IDN is served by the local proxy without resolving its name.
            encoded_origin = f"http://{ENCODED_HOST}:{server.server_port}"
            unicode_origin = f"http://café.test:{server.server_port}"
            suffix = ENCODED_REQUEST + "#retained"
            encoded_address = encoded_origin + suffix
            indicators["encoded_http"] = self.http(
                unicode_origin + suffix, encoded_address, encoded_origin,
                "encoded_get", ENCODED_CUE,
            )

            blocked_request = certificates["blocked_request"] = {}
            failed, blocked = self.blocked_certificate(blocked_request)
            indicators["failed_https"] = failed
            blocked_request["native_report"] = blocked

            # The failed tab must not affect the other tab's indicator or site dialog.
            switch = indicators["tab_switch"] = {}
            self.press(VK_TAB, VK_CONTROL)
            self.wait("the encoded HTTP tab to become active again", lambda:
                      self.browser.state(self.frame) == (f"{PAGE_TITLE} — Astra", encoded_address))
            switch["encoded_http"] = self.indicator(HTTP_CUE, ENCODED_CUE, encoded_origin, invoke=True)
            site, main_actions, more_actions = self.site_actions(site_panel(self))
            self.close_dialog(site)
            require(not {CERTIFICATE_TITLE, VIEW_CERTIFICATE}.intersection(main_actions + more_actions),
                    "The encoded HTTP tab inherited certificate actions from the failed tab")
            switch["encoded_http_certificate_actions"] = 0

            self.press(VK_TAB, VK_CONTROL)
            self.wait("the failed HTTPS tab to become active again", lambda:
                      (self.browser.state(self.frame) or (None, None))[1] == server.https + UPGRADE_ADDRESS)
            switch["failed_https"] = self.indicator(FAILED_CUE, server.https)

            recovery_origin = f"http://{server.loopback}"
            recovery = f"{recovery_origin}/recovery"
            indicators["recovery_http"] = self.http(recovery, recovery, recovery_origin, "loopback_get")
            require(server.count("tls_get") == 0 and server.count("upgrade_plaintext_get") == 0,
                    "The rejected HTTPS document was requested or fell back to plaintext")
            blocked_request.update(tls_document_gets=0, plaintext_fallbacks=0)
            if self.args.public_https:
                self.public_certificate(certificates["public_certificate"])
                indicators["public_https"] = certificates["public_certificate"]["indicator"]
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--public-https", action="store_true", help=f"Opt in to a TLS connection to {PUBLIC_HOST}")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if (sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file()
            or args.exe.name.lower() != "astra.exe"):
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    check_desktop()
    args.timeout = 10 if args.public_https else 4
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "checks": {
            "L220": {"public_certificate": {"status": "not_run" if args.public_https else "not_requested"}},
            "L221": {},
            "L638": {},
        }}
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with tempfile.TemporaryDirectory(prefix="astra-origin-security-", ignore_cleanup_errors=True) as root:
            root = Path(root)
            with fixture(server_context(root)) as server:
                server.public_https = args.public_https
                server.public_peers = set()
                server.RequestHandlerClass = SecurityProxy
                OriginSecurity(args, server, root / "profile").run(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported, ValueError) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
