"""Check the native interface meter and per-process TCP counts with a loopback fixture."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
from threading import Event, Lock, Thread

from isolated_checks import check_desktop
from lifecycle import require
from msaa_live import client_for
from quick_sleep import QuickSleep
from smoke import WM_CLOSE, WM_GETTEXT, bind
from tab_memory import cells
from tabs_live import WM_COMMAND, description
from wheel_live import IsolatedWheel
from wizard import disposable_workspace


CONNECTIONS = 3
PAGE = b"""<!doctype html><meta charset=utf-8><title>Network activity fixture</title>
<script>
const trigger = new EventSource('/trigger');
trigger.addEventListener('open-sockets', ({data}) => {
    for (let index = 0; index < Number(data); index++) {
        fetch('/held/' + index, {cache: 'no-store'}).then(response => response.arrayBuffer())
            .catch(() => {});
    }
});
</script>"""
PAYLOAD = b"0" * 1024
PROCESS_LIST = 107
INSPECT_PROCESS = 101
LVM_GETITEMCOUNT = 0x1004
INTERFACE_METER = "System network · Physical adapters · "
BYTE_RATE = r"\d+(?:\.\d+)? (?:B|KiB|MiB)/s"
INTERFACE_RATE = re.compile(rf"{BYTE_RATE} received · {BYTE_RATE} sent")


class Fixture(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def respond(self, kind, size=None):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        if size is not None:
            self.send_header("Content-Length", str(size))
        self.end_headers()

    def record(self, key):
        with self.server.lock:
            self.server.ready[key] += 1

    def do_GET(self):
        if self.path == "/":
            self.respond("text/html", len(PAGE))
            self.wfile.write(PAGE)
        elif self.path == "/trigger":
            self.respond("text/event-stream")
            self.wfile.write(b": ready\n\n")
            self.record("trigger")
            if self.server.start_holds.wait(25) and not self.server.stop.is_set():
                self.wfile.write(f"event: open-sockets\ndata: {CONNECTIONS}\n\n".encode())
                self.server.stop.wait(25)
        elif self.path in {f"/held/{index}" for index in range(CONNECTIONS)}:
            self.respond("application/octet-stream")
            self.record(self.path)
            try:
                for _ in range(125):
                    if self.server.release.wait(0.2):
                        break
                    self.wfile.write(PAYLOAD)
            except (ConnectionError, TimeoutError):
                self.record("interrupted")
            finally:
                self.record("finished")
        else:
            self.send_error(404)

    def setup(self):
        self.request.settimeout(2)
        super().setup()


@contextmanager
def serve_fixture():
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.ready, server.lock = Counter(), Lock()
        server.start_holds, server.release, server.stop = Event(), Event(), Event()
        worker = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.stop.set()
            server.start_holds.set()
            server.release.set()
            server.shutdown()
            worker.join()


class NetworkActivity(QuickSleep):
    def __init__(self, args, profile, server, isolated):
        super().__init__(args, profile, server)
        self.native = isolated.native()
        self.isolated = isolated
        self.get_item = bind(
            isolated.user, "GetDlgItem", wintypes.HWND, wintypes.HWND, ctypes.c_int
        )

    def network_row(self, listing):
        count = self.browser.send(listing, LVM_GETITEMCOUNT, 0, ctypes.c_int())
        if not 0 < count <= 256:
            return None
        with client_for(self, listing) as client:
            for child in range(1, count + 1):
                if client.name(child) == "Network service":
                    row = cells({"details": description(client, child)})
                    if row.get("PID", "").isdecimal() and row.get("TCP", "").isdecimal():
                        return child, int(row["PID"]), int(row["TCP"])
        return None

    def static_text(self, parent, prefix):
        control = None
        buffer = ctypes.create_unicode_buffer(4096)
        while control := self.native.find_child(parent, control, "Static", None):
            self.browser.send(control, WM_GETTEXT, len(buffer), buffer)
            if buffer.value.startswith(prefix):
                return buffer.value
        return ""

    def interface_meter(self, manager):
        text = self.static_text(manager, INTERFACE_METER)
        value = text.removeprefix(INTERFACE_METER)
        if value == "None active" or INTERFACE_RATE.fullmatch(value):
            return text
        return None

    def inspect(self, manager, listing, row):
        child, pid, total = row
        with client_for(self, listing) as client:
            client.select(child, 2)  # SELFLAG_TAKESELECTION
        self.browser.post(manager, WM_COMMAND, INSPECT_PROCESS)
        details = self.wait("the native Process details dialog", lambda: self.dialog("Process details"))
        self.isolated.window_thread(self.browser, details)
        try:
            control = self.native.find_child(details, None, "Edit", None)
            require(control, "The inspector did not expose its process report")
            buffer = ctypes.create_unicode_buffer(4096)
            self.browser.send(control, WM_GETTEXT, len(buffer), buffer)
            text = buffer.value
            require(text.splitlines()[:1] == [f"Network service · PID {pid}"],
                    f"The inspector did not open the selected Network service PID {pid}")
            families = re.search(r"TCP established · IPv4 (\d+), IPv6 (\d+)", text)
            require(families, f"Missing TCP connection counts by address family for PID {pid}")
            ipv4, ipv6 = map(int, families.groups())
            require(ipv4 + ipv6 == total and f"Established TCP connections: {total}\n"
                    in text.replace("\r\n", "\n"),
                    f"TCP list and inspected family counts disagree for PID {pid}")
            return {"pid": pid, "tcp": total, "ipv4": ipv4, "ipv6": ipv6,
                    "details": text.splitlines()}
        finally:
            self.browser.post(details, WM_CLOSE)
            self.wait("Process details to close", lambda: not self.browser.owns(details))

    def run(self, report):
        self.launch()
        self.isolated.window_thread(self.browser, self.frame)
        url = f"http://127.0.0.1:{self.server.server_port}/"
        self.browser.navigate(self.frame, url)
        self.wait("the fixture's control stream", lambda: self.signals().get("trigger") == 1)
        manager = self.open_manager()
        self.isolated.window_thread(self.browser, manager)
        try:
            listing = self.get_item(manager, PROCESS_LIST)
            require(listing, "Task Manager is missing the native process list")
            row = self.wait("a Network service row with TCP counts", lambda: self.network_row(listing))
            baseline = report["baseline"] = self.inspect(manager, listing, row)
            require(baseline["ipv4"] >= 1, "The open control stream was not counted")

            self.server.start_holds.set()
            self.wait("three distinct fixture requests", lambda: all(
                self.signals().get(f"/held/{index}") == 1 for index in range(CONNECTIONS)
            ))

            def changed(minimum=None, maximum=None):
                current = self.network_row(listing)
                if current is None or current[1] != baseline["pid"]:
                    return None
                total = current[2]
                if (minimum is None or total >= minimum) and (maximum is None or total <= maximum):
                    return current
                return None

            row = self.wait("the TCP column to count the new connections",
                            lambda: changed(minimum=baseline["tcp"] + CONNECTIONS))
            active = report["active"] = self.inspect(manager, listing, row)
            require(active["ipv4"] - baseline["ipv4"] >= CONNECTIONS,
                    "The new IPv4 sockets were missing from the inspected counts")
            require(not self.signals().get("finished"), "A fixture connection closed before inspection")

            self.server.release.set()
            self.wait("the three fixture responses to end", lambda: self.signals().get("finished") == CONNECTIONS)
            row = self.wait("the TCP column to remove the closed connections",
                            lambda: changed(maximum=active["tcp"] - CONNECTIONS))
            closed = report["closed"] = self.inspect(manager, listing, row)
            require(active["ipv4"] - closed["ipv4"] >= CONNECTIONS,
                    "The closed IPv4 sockets were still present in the inspected counts")
            require(self.signals().get("trigger") == 1 and not self.signals().get("interrupted"),
                    "The fixture unexpectedly reconnected or lost a connection")
            report["fixture_requests"] = self.signals()
            report["system_network"] = self.wait(
                "scoped interface rates or an explicit inactive-adapter state",
                lambda: self.interface_meter(manager),
            )
        finally:
            self.close_manager(manager)
            self.browser.stroke(self.frame, 0x10, False)  # Release the posted Shift key.


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.timeout = 6
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed"}
    try:
        with disposable_workspace() as temp, serve_fixture() as server:
            test = NetworkActivity(args, Path(temp) / "profile", server, isolated)
            try:
                test.run(report)
            finally:
                server.stop.set()
                server.release.set()
                if test.browser:
                    test.browser.cleanup()
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
