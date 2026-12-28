"""Compare aggregate Twitch directory load diagnostics in fresh Windows profiles.

Uses your exact Astra executable and, optionally, an installed Microsoft Edge.
Requires the same Python websockets dependency as the benchmark runner.
"""

from __future__ import annotations

import argparse
from collections import Counter
from datetime import datetime, timezone
from http.client import HTTPConnection, HTTPException
import json
import logging
from pathlib import Path
import re
import sys
import time
from urllib.parse import urlsplit
from uuid import uuid4


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from benchmarks.runner import (  # noqa: E402
    Fixtures, Job, Protocol, Unsupported, Windows, available_browsers, browser_command,
    debug_port, disposable_profile, hashlib_file, positive_seconds, remove_profile,
    verify_profile_policy, wait_for,
)

TWITCH_DIRECTORY = "https://www.twitch.tv/directory/category/just-chatting"
RESOURCE_TYPES = frozenset((
    "Document", "Stylesheet", "Image", "Media", "Font", "Script", "TextTrack", "XHR", "Fetch",
    "Prefetch", "EventSource", "WebSocket", "Manifest", "SignedExchange", "Ping", "CSPViolationReport",
    "Preflight", "Other",
))
LOG_SOURCES = frozenset((
    "xml", "javascript", "network", "storage", "appcache", "rendering", "security", "deprecation",
    "worker", "violation", "intervention", "recommendation", "other",
))
ERROR_CLASSES = frozenset((
    "Error", "AggregateError", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError",
    "URIError", "DOMException", "AbortError", "NetworkError", "SecurityError", "QuotaExceededError",
    "NotSupportedError", "InvalidStateError", "NotAllowedError",
))
BLOCKED_REASONS = frozenset((
    "other", "csp", "mixed-content", "origin", "inspector", "integrity", "subresource-filter", "content-type",
    "coep-frame-resource-needs-coep-header", "coop-sandboxed-iframe-cannot-navigate-to-coop-page",
    "corp-not-same-origin", "corp-not-same-site", "corp-not-same-origin-after-defaulted-to-same-origin-by-coep",
    "corp-not-same-origin-after-defaulted-to-same-origin-by-dip",
    "corp-not-same-origin-after-defaulted-to-same-origin-by-coep-and-dip", "sri-message-signature-mismatch",
))
PAGE_MILESTONES = {
    "Page.domContentEventFired": "dom_content_loaded",
    "Page.loadEventFired": "load_event",
}


def service_group(url: str) -> str:
    """Derive a fixed label and immediately discard URLs from event data."""
    try:
        host = urlsplit(url).hostname or ""
    except ValueError:
        return "other"
    if host in {"127.0.0.1", "localhost", "::1"}:
        return "loopback"
    if host == "www.twitch.tv" or host == "twitch.tv":
        return "twitch_web"
    if host == "gql.twitch.tv":
        return "twitch_graphql"
    if host == "id.twitch.tv":
        return "twitch_identity"
    if any(host == domain or host.endswith("." + domain)
           for domain in ("ttvnw.net", "jtvnw.net", "twitchcdn.net")):
        return "twitch_cdn"
    if host.endswith(".twitch.tv"):
        return "twitch_other"
    return "other"


def network_error(value: str) -> str:
    if re.fullmatch(r"net::ERR_[A-Z0-9_]{1,64}", value):
        return value
    return "other"


def rows(counts: Counter, fields: tuple[str, ...]) -> list[dict]:
    return [dict(zip(fields, key), count=count) for key, count in sorted(counts.items())]


class Aggregates:
    def __init__(self):
        self.active = False
        self.requests = {}
        self.responses = Counter()
        self.redirects = Counter()
        self.failures = Counter()
        self.console = Counter()
        self.milestones = Counter()

    def handle(self, method: str, event: dict):
        if not self.active:
            return
        request_id = event.get("requestId")
        resource = event.get("type")
        resource = resource if resource in RESOURCE_TYPES else "Other"

        if method == "Network.requestWillBeSent":
            group = service_group(event["request"]["url"])
            redirect = event.get("redirectResponse")
            if redirect:
                self.status(self.redirects, redirect, resource)
            self.requests[request_id] = (group, resource)
        elif method == "Network.responseReceived":
            self.status(self.responses, event["response"], resource)
        elif method == "Network.loadingFailed":
            group, requested_type = self.requests.pop(request_id, ("unknown", resource))
            blocked = event.get("blockedReason", "")
            blocked = blocked if blocked in BLOCKED_REASONS else ("other" if blocked else "none")
            if group != "loopback":
                key = (group, requested_type, network_error(event.get("errorText", "")), blocked,
                       "cors" if event.get("corsErrorStatus") else "none", bool(event.get("canceled")))
                self.failures[key] += 1
        elif method == "Network.loadingFinished":
            self.requests.pop(request_id, None)
        elif method == "Runtime.exceptionThrown":
            error = event["exceptionDetails"].get("exception", {}).get("className")
            self.console[("exception", error if error in ERROR_CLASSES else "other")] += 1
        elif method == "Runtime.consoleAPICalled" and event.get("type") in {"error", "assert"}:
            self.console[("console", event["type"])] += 1
        elif method == "Log.entryAdded" and event["entry"].get("level") == "error":
            source = event["entry"].get("source")
            self.console[("log", source if source in LOG_SOURCES else "other")] += 1
        elif method in PAGE_MILESTONES:
            self.milestones[PAGE_MILESTONES[method]] += 1

    @staticmethod
    def status(counter: Counter, response: dict, resource: str):
        group = service_group(response["url"])
        status = response.get("status")
        if group != "loopback" and isinstance(status, int) and 100 <= status <= 599:
            counter[(group, resource, status)] += 1

    def report(self) -> dict:
        status_fields = ("service", "resource_type", "status")
        return {
            "responses": rows(self.responses, status_fields),
            "redirects": rows(self.redirects, status_fields),
            "loading_failures": rows(self.failures, ("service", "resource_type", "error_code",
                                                     "blocked_reason", "cors", "canceled")),
            "console_errors": rows(self.console, ("kind", "type")),
            "page_milestones": dict(sorted(self.milestones.items())),
        }


class DiagnosticProtocol(Protocol):
    """Receive only the selected target's aggregates while awaiting CDP responses."""

    def __init__(self, job: Job, browser: str, port: int, timeout: float, events: Aggregates):
        self.events = events
        self.target_session = None
        self.profile_product = None
        super().__init__(job, browser, port, timeout)

    def json(self, route: str) -> dict:
        if not self.is_owned() or route != "/json/version":
            raise Unsupported("No owned loopback debugging discovery endpoint")
        # HTTPConnection goes directly to the literal address and never follows redirects.
        connection = HTTPConnection("127.0.0.1", self.port, timeout=2)
        try:
            connection.request("GET", route)
            response = connection.getresponse()
            if response.status != 200 or not self.is_owned():
                raise Unsupported("Loopback debugging discovery failed")
            data = json.loads(response.read(65536))
            product = re.fullmatch(r"(?:Edg|Chrome|WebView2)/([0-9.]{1,30})", data.get("Browser", ""))
            if product:
                self.profile_product = product.group(1)
            return data
        finally:
            connection.close()

    def connect_owned(self, endpoint, connect):
        parsed = urlsplit(endpoint)
        expected = f"127.0.0.1:{self.port}"
        if (parsed.scheme != "ws" or parsed.netloc != expected or parsed.query or parsed.fragment
                or not re.fullmatch(r"/devtools/browser/[a-fA-F0-9-]{1,80}", parsed.path)
                or not self.is_owned()):
            raise Unsupported("Refused to connect outside the owned loopback browser target")
        wire_log = logging.getLogger("astra.site_diagnostics.wire")
        wire_log.disabled = True
        wire = connect(endpoint, proxy=None, open_timeout=3, close_timeout=1, logger=wire_log)
        if not self.is_owned():
            wire.close()
            raise Unsupported("Debugging listener ownership changed during connection")
        return wire

    def receive(self, timeout: float) -> dict:
        response = json.loads(self.wire.recv(timeout=timeout))
        if self.target_session and response.get("sessionId") == self.target_session:
            if method := response.get("method"):
                self.events.handle(method, response.get("params", {}))
        return response

    def rpc(self, method: str, params=None, session=None, timeout=4) -> dict:
        if not self.is_owned():
            raise Unsupported("Debugging listener ownership changed")
        self.request += 1
        message = {"id": self.request, "method": method, "params": params or {}}
        if session:
            message["sessionId"] = session
        self.wire.send(json.dumps(message))
        deadline = time.perf_counter() + timeout
        while time.perf_counter() < deadline:
            response = self.receive(max(0, deadline - time.perf_counter()))
            if response.get("id") == self.request:
                if "error" in response:
                    raise Unsupported(f"{method} was rejected by the runtime")
                return response.get("result", {})
        raise TimeoutError(f"{method} timed out")

    def instrument(self, fixture_url: str, timeout: float):
        def matching_tab():
            return next((tab for tab, url in self.tabs().items() if url == fixture_url), None)

        target = wait_for(matching_tab, timeout, 0.25)
        if not target:
            raise Unsupported("The owned loopback bootstrap tab did not appear")
        self.target_session = self.rpc("Target.attachToTarget", {"targetId": target, "flatten": True})["sessionId"]
        self.rpc("Network.enable", {"maxPostDataSize": 0}, self.target_session)
        self.rpc("Page.enable", session=self.target_session)
        self.rpc("Log.enable", session=self.target_session)
        self.rpc("Runtime.enable", session=self.target_session)

    def observe(self, seconds: float) -> str | None:
        deadline = time.perf_counter() + seconds
        self.events.active = True
        try:
            navigation = self.rpc("Page.navigate", {"url": TWITCH_DIRECTORY}, self.target_session,
                                  timeout=min(seconds, 12))
            error = navigation.get("errorText")
            navigation_error = network_error(error) if error else None
        except TimeoutError:
            navigation_error = "command_timeout"
        next_ownership_check = time.perf_counter()
        while (remaining := deadline - time.perf_counter()) > 0:
            now = time.perf_counter()
            if now >= next_ownership_check:
                if not self.is_owned():
                    raise Unsupported("Debugging listener ownership changed during observation")
                next_ownership_check = now + 1
            try:
                self.receive(min(1, remaining))
            except TimeoutError:
                pass
        return navigation_error


def run_trial(api: Windows, browser, fixture_url: str, seconds: float, timeout: float) -> dict:
    from websockets.exceptions import WebSocketException

    with browser.path.open("rb") as executable:
        digest = hashlib_file(executable)
    outcome = {"browser": browser.name, "version": browser.version, "sha256": digest,
               "status": "startup_failed"}
    events = Aggregates()
    profile = None
    phase = "profile_policy"
    try:
        verify_profile_policy(browser)
        profile = disposable_profile()
        port = debug_port()
        argv, environment = browser_command(browser, profile, [fixture_url], "fresh", port)
        phase = "process_launch"
        with Job(api, argv, environment) as job:
            protocol = None
            try:
                phase = "connect_owned_debug_target"
                protocol = DiagnosticProtocol(job, browser.name, port, timeout, events)
                outcome["engine_version"] = protocol.profile_product
                phase = "instrument_target"
                protocol.instrument(fixture_url, timeout)
                phase = "observe_target"
                started = time.perf_counter()
                outcome["navigation_error"] = protocol.observe(seconds)
                outcome["observation_seconds"] = round(time.perf_counter() - started, 2)
                outcome["status"] = "collected"
            finally:
                try:
                    if protocol:
                        protocol.close()
                finally:
                    outcome["graceful_shutdown"] = job.graceful_exit(browser.name, 5)
    except (OSError, RuntimeError, HTTPException, ValueError, KeyError, WebSocketException) as error:
        outcome.update(status="incomplete" if events.active else "startup_failed", phase=phase,
                       error_type=type(error).__name__)
    finally:
        if profile is not None:
            try:
                outcome["profile_removed"] = remove_profile(profile)
            except (OSError, RuntimeError):
                outcome["profile_removed"] = False
    outcome.update(events.report())
    return outcome


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--astra", type=Path, help="exact Astra executable, defaults to target/release/astra.exe")
    parser.add_argument("--compare-edge", action="store_true", help="also test installed Microsoft Edge")
    parser.add_argument("--edge", type=Path, help="explicit Edge executable, implies --compare-edge")
    parser.add_argument("--seconds", type=positive_seconds, default=45, help="observation seconds per browser")
    parser.add_argument("--timeout", type=positive_seconds, default=20, help="timeout for each setup stage")
    parser.add_argument("--out", type=Path, help="new report directory, defaults to out/site-diagnostics/<UTC>")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("Windows desktop session required")
    try:
        from websockets.sync.client import connect  # noqa: F401
    except ImportError:
        parser.error("Install the benchmark dependency websockets 15 or 16 before running diagnostics")

    args.browsers = ["Astra", "Edge"] if args.compare_edge or args.edge else ["Astra"]
    args.chrome = args.firefox = args.brave = None
    browsers = available_browsers(args)
    for name, browser in browsers.items():
        if not browser or browser.path.suffix.casefold() != ".exe":
            parser.error(f"Specify a valid {name} executable with --{name.lower()}")

    started = datetime.now(timezone.utc)
    output = (args.out or ROOT / "out/site-diagnostics" / started.strftime("%Y%m%dT%H%M%S.%fZ")).resolve()
    output.mkdir(parents=True)
    report_path = output / "report.json"
    report = {"started_utc": started.isoformat(), "public_target": TWITCH_DIRECTORY,
              "seconds_per_trial": args.seconds, "results": []}
    api = Windows()
    with Fixtures() as fixtures:
        for browser in browsers.values():
            fixture_url = fixtures.add(uuid4().hex, 0, "blank")
            result = run_trial(api, browser, fixture_url, args.seconds, args.timeout)
            report["results"].append(result)
            report_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            print(f"{browser.name}: {result['status']}", flush=True)
    print(report_path)
    return int(any(r["status"] != "collected" or not r.get("profile_removed") for r in report["results"]))


if __name__ == "__main__":
    sys.exit(main())
