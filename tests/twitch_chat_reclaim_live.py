"""Check one public Twitch IRC WebSocket across native Astra tab reclaim."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
from secrets import token_hex
import socket
import sys
from threading import Thread
import time

from websockets.sync.client import connect


ROOT = next(parent for parent in Path(__file__).resolve().parents
            if (parent / "benchmarks" / "runner.py").is_file() and (parent / "tests" / "decoder.py").is_file())
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "benchmarks")]

import runner
from decoder import DiagnosticError, require_owned, target
from isolated_desktop import run_on_desktop


CONTROLS = {"start": "Chat continuity start", "quiet": "Chat continuity quiet control",
            "front": "Chat continuity foreground control"}
IRC_HOST = "irc-ws.chat.twitch.tv"

# Return the native socket unmodified. A weak reference and document-level
# lifecycle listeners avoid changing the socket's own garbage-collection rules.
# No event handler receives a socket frame or subscribes to send/receive events.
HOOK = """(() => {
    if (window !== window.top || location.origin !== 'https://www.twitch.tv' ||
        location.pathname !== CHAT_PATH) return;
    const documentToken = crypto.randomUUID();
    const NativeSocket = window.WebSocket;
    const readyState = Object.getOwnPropertyDescriptor(NativeSocket.prototype, 'readyState').get;
    const socketUrl = Object.getOwnPropertyDescriptor(NativeSocket.prototype, 'url').get;
    let first;
    let constructed = 0;
    let hidden = 0;
    let visible = 0;
    let nonOpenOnVisibilityChange = 0;
    let pageHide = 0;

    function originalState() {
        const socket = first?.deref();
        return socket ? readyState.call(socket) : -1;
    }

    window.WebSocket = new Proxy(NativeSocket, {
        construct(target, args, newTarget) {
            const socket = Reflect.construct(target, args, newTarget);
            const address = new URL(socketUrl.call(socket));
            if (address.protocol === 'wss:' && address.hostname === IRC_HOST && !address.port &&
                !address.username && !address.password) {
                constructed += 1;
                if (constructed === 1) first = new WeakRef(socket);
            }
            return socket;
        },
    });

    document.addEventListener('visibilitychange', event => {
        if (!event.isTrusted || !first) return;
        if (document.visibilityState === 'hidden') hidden += 1;
        if (document.visibilityState === 'visible') visible += 1;
        if (originalState() !== 1) nonOpenOnVisibilityChange += 1;
    }, {passive: true});
    window.addEventListener('pagehide', event => {
        if (event.isTrusted) pageHide += 1;
    }, {passive: true});

    Object.defineProperty(window, PROBE_KEY, {value: () => ({
        documentToken, constructed, hidden, visible, nonOpenOnVisibilityChange, pageHide,
        readyState: originalState(), active: document.visibilityState === 'visible',
        intendedRoute: location.origin === 'https://www.twitch.tv' && location.pathname === CHAT_PATH,
    })});
})();"""


@contextmanager
def loopback_controls():
    prefix = "/" + token_hex(16) + "/"

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            label = CONTROLS.get(self.path.removeprefix(prefix))
            if not self.path.startswith(prefix) or label is None:
                self.send_error(404)
                return
            body = f"<!doctype html><meta charset=utf-8><title>{label}</title>".encode("ascii")
            self.send_response(200)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield {label: origin + prefix + label for label in CONTROLS}
        finally:
            server.shutdown()
            thread.join()


def expect(label, poll, seconds=3):
    result = runner.wait_for(poll, seconds, 0.075)
    if not result:
        raise DiagnosticError(f"Timed out observing {label}")
    return result


class PageProbe:
    def __init__(self, wire, job, port):
        self.wire = wire
        self.job = job
        self.port = port
        self.key = "__astraChatStatus_" + token_hex(16)
        self.request = 0

    def rpc(self, method, params):
        require_owned(self.job, self.port)
        self.request += 1
        self.wire.send(json.dumps({"id": self.request, "method": method, "params": params}))
        deadline = time.monotonic() + 2
        while (remaining := deadline - time.monotonic()) > 0:
            data = json.loads(self.wire.recv(timeout=remaining))
            if data.get("id") != self.request:
                continue
            if "error" in data:
                raise DiagnosticError("The page rejected a diagnostic request")
            return data.get("result", {})
        raise DiagnosticError("The page diagnostic request timed out")

    def evaluate(self, expression):
        return self.rpc("Runtime.evaluate", {
            "expression": expression, "returnByValue": True, "silent": True,
        }).get("result", {}).get("value")

    def install(self, path):
        # Page.enable and an immediate smoke marker establish the attached main
        # world before installing the public-page startup script for one nav.
        self.rpc("Page.enable", {})
        marker = json.dumps(self.key + "_test")
        handle = self.rpc("Page.addScriptToEvaluateOnNewDocument", {
            "source": f"window[{marker}] = true;", "runImmediately": True,
        }).get("identifier")
        if not handle or self.evaluate(f"window[{marker}] === true") is not True:
            raise DiagnosticError("The job-owned control could not initialize its main world")
        self.rpc("Page.removeScriptToEvaluateOnNewDocument", {"identifier": handle})
        source = HOOK.replace("CHAT_PATH", json.dumps(path))
        source = source.replace("IRC_HOST", json.dumps(IRC_HOST))
        source = source.replace("PROBE_KEY", json.dumps(self.key))
        if not self.rpc("Page.addScriptToEvaluateOnNewDocument", {"source": source}).get("identifier"):
            raise DiagnosticError("The Twitch startup hook could not be registered")

    def snapshot(self):
        value = self.evaluate(f"window[{json.dumps(self.key)}]?.() ?? null")
        return value if valid_snapshot(value) else None


def valid_snapshot(value):
    if not isinstance(value, dict):
        return False
    token = value.get("documentToken")
    counters = ("constructed", "hidden", "visible", "nonOpenOnVisibilityChange", "pageHide")
    return (
        isinstance(token, str) and re.fullmatch(r"[a-f0-9-]{36}", token) is not None
        and all(type(value.get(field)) is int and value[field] >= 0 for field in counters)
        and type(value.get("readyState")) is int and value["readyState"] in (-1, 0, 1, 2, 3)
        and type(value.get("active")) is bool and type(value.get("intendedRoute")) is bool
    )


def continuity(initial, final):
    return {
        "same_document": initial["documentToken"] == final["documentToken"],
        "public_chat_active_again": final["active"] and final["intendedRoute"],
        "sole_irc_socket_created": initial["constructed"] == final["constructed"] == 1,
        "original_irc_socket_still_open": initial["readyState"] == final["readyState"] == 1,
        "document_hidden_and_shown": final["hidden"] > initial["hidden"] and final["visible"] > initial["visible"],
        "socket_open_at_visibility_changes": final["nonOpenOnVisibilityChange"] == initial["nonOpenOnVisibilityChange"],
        "no_pagehide_event": final["pageHide"] == initial["pageHide"],
    }


@contextmanager
def owned_page(job, port, url):
    expect("job-owned loopback debugger", lambda: job.api.loopback_listener_owned(port, job.pids()), 5)
    address = expect("the private starting page", lambda: target(job, port, url), 5)
    with socket.create_connection(("127.0.0.1", port), timeout=2) as sock:
        require_owned(job, port)
        sock.settimeout(None)
        with connect(address, sock=sock, proxy=None, open_timeout=2, close_timeout=1) as wire:
            yield PageProbe(wire, job, port)


def exercise(job, frame, controls, port, channel, report):
    evidence = report["checks"]

    def select(index, label=None):
        job.key(frame, ord(str(index)), (0x11,))  # Ctrl+number
        if label:
            expect(label + " control selection", lambda: job.owned_title(frame) == f"{CONTROLS[label]} \u2014 Astra")

    select(2, "quiet")
    quiet_target = expect("the original quiet control WebView", lambda: target(job, port, controls["quiet"]))
    select(3, "front")
    select(1, "start")
    path = f"/popout/{channel}/chat"
    with owned_page(job, port, controls["start"]) as probe:
        probe.install(path)
        report["public_navigation_attempted"] = True
        job.astra_navigate(frame, f"https://www.twitch.tv{path}?popout=")

        def first_open():
            current = probe.snapshot()
            if (current and current["active"] and current["intendedRoute"]
                    and current["constructed"] == 1 and current["readyState"] == 1):
                return current

        initial = expect("one active Twitch IRC socket", first_open, 10)
        evidence["initial_active_irc_socket_open"] = True
        chat_title = job.owned_title(frame)
        control_titles = {f"{heading} \u2014 Astra" for heading in CONTROLS.values()}
        if not chat_title or chat_title in control_titles:
            raise DiagnosticError("The native window did not identify the active Twitch tab")
        select(3, "front")
        evidence["foreground_control_selected"] = True
        if target(job, port, controls["quiet"]) != quiet_target:
            raise DiagnosticError("The quiet control had already lost its original WebView before reclaim")

        # Query only the local control's target directory while chat is hidden.
        job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8
        expect("the quiet control unloaded", lambda: target(job, port, controls["quiet"]) is None)
        evidence["quiet_control_webview_removed"] = True
        select(2, "quiet")
        restored = expect("a new quiet control WebView", lambda: target(job, port, controls["quiet"]))
        if restored == quiet_target:
            raise DiagnosticError("The quiet control did not acquire a new WebView")
        evidence["quiet_control_webview_recreated"] = True

        select(1)
        expect("native Twitch tab selection", lambda: job.owned_title(frame) == chat_title)

        def active_chat():
            current = probe.snapshot()
            if current and current["active"] and current["intendedRoute"]:
                return current

        final = expect("the reselected active Twitch tab", active_chat)
        assertions = continuity(initial, final)
        evidence.update(assertions)
        if not all(assertions.values()):
            raise DiagnosticError("The Twitch chat continuity checks did not all pass")


def run(exe, desktop, channel, report):
    with exe.open("rb") as stream:
        report["exe_sha256"] = runner.hashlib_file(stream)
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with loopback_controls() as urls:
            port = runner.debug_port()
            args, env = runner.browser_command(browser, profile, list(urls.values()), "fresh", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            with runner.Job(runner.Windows(), args, env, desktop=desktop) as job:
                try:
                    frame = expect("the job-owned Astra window", lambda: job.main_window("Astra"), 8)
                    exercise(job, frame, urls, port, channel, report)
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra", seconds=4)
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=20)
        if not report["profile_removed"]:
            raise DiagnosticError("Could not remove the disposable profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--channel", required=True, help="A public Twitch channel for this one signed-out visit")
    parser.add_argument("--report", type=Path, help="Optional output file for the sanitized JSON result")
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    if sys.platform != "win32" or not exe.is_file() or exe.name.lower() != "astra.exe":
        parser.error("Use Windows and an Astra executable")
    if not re.fullmatch(r"[A-Za-z0-9_]{1,25}", args.channel):
        parser.error("Supply a Twitch channel name, without a URL or query")
    report = {"status": "inconclusive", "checks": {}, "public_navigation_attempted": False}
    started = time.monotonic()
    try:
        run_on_desktop(lambda desktop: run(exe, desktop, args.channel.lower(), report))
        report["status"] = "passed"
    except DiagnosticError as error:
        report["error"] = str(error)
    except Exception as error:
        report["error_type"] = type(error).__name__
    report["seconds"] = round(time.monotonic() - started, 3)
    record = json.dumps(report, indent=2)
    if args.report:
        args.report.write_text(record + "\n", encoding="utf-8")
    print(record)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
