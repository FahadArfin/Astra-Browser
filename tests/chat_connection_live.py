"""Exercise one WebView2 chat socket across reclaim and Streaming workspace changes.

python -B tests/chat_connection_live.py --exe target/release/astra.exe
"""

import argparse
import sys
from collections import Counter
from contextlib import contextmanager
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from secrets import token_hex
from threading import Lock, Thread
import time

from websockets.exceptions import ConnectionClosed
from websockets.sync.server import serve

from isolated_checks import check_desktop
from isolated_desktop import run_on_desktop
from multitask import split_bounds
from quick_sleep import TaskRows
from reclaim_guards import runner, task_rows
from session_layout import SessionWindow
from streaming_workspace import open_streaming
from tab_memory import cells


HOST = "127.0.0.1"
CHAT, QUIET, FRONT = "chat", "quiet", "front"
TITLES = {
    CHAT: "Fixture live chat",
    QUIET: "Quiet reclaim control",
    FRONT: "Foreground control",
}
CHAT_SCRIPT = """
<script>
const socket = new WebSocket(SOCKET_URL);
const shadow = document.querySelector('#chat').attachShadow({mode: 'open'});
const log = shadow.appendChild(document.createElement('ol'));
const visibility = () => ({visibility: document.visibilityState});
function reportVisibility() {
    if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(visibility()));
}
socket.addEventListener('open', reportVisibility);
document.addEventListener('visibilitychange', reportVisibility);
socket.addEventListener('message', event => {
    const {message, mount_log} = JSON.parse(event.data);
    if (mount_log) log.setAttribute('role', 'log');
    const entry = document.createElement('li');
    entry.textContent = message;
    log.append(entry);
    const transcript = Array.from(log.children, item => item.textContent);
    const live_log = log.getAttribute('role') === 'log';
    socket.send(JSON.stringify({...visibility(), message, transcript, live_log}));
});
</script>
"""


class Page(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_CONNECT(self):
        self.send_error(403)

    def do_GET(self):
        fixture = self.server
        page = self.path.removeprefix(fixture.prefix)
        if (
            self.headers.get("Host") != fixture.authority
            or self.path != fixture.prefix + page
            or page not in TITLES
        ):
            self.send_error(403)
            return

        with fixture.lock:
            fixture.visits[page] += 1
            visit = fixture.visits[page]
        title = f"{TITLES[page]} {visit}"
        body = f"<!doctype html><meta charset=utf-8><title>{title}</title><h1>{title}</h1>"
        if page == CHAT:
            body += '<div id="chat"></div>'
            body += CHAT_SCRIPT.replace("SOCKET_URL", json.dumps(fixture.socket_url))
        data = body.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Security-Policy", fixture.csp)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class Fixture(ThreadingHTTPServer):
    def __init__(self):
        super().__init__((HOST, 0), Page)
        self.authority = f"{HOST}:{self.server_port}"
        self.origin = f"http://{self.authority}"
        self.prefix = f"/{token_hex(16)}/"
        self.lock = Lock()
        self.visits = Counter()
        self.connections = 0
        self.connection = None
        self.visibility = None
        self.acks = []
        self.error = None

    def handle_error(self, request, client_address):
        # WebView2 can reset a pooled HTTP connection during profile shutdown.
        if not isinstance(sys.exc_info()[1], ConnectionResetError):
            super().handle_error(request, client_address)

    def url(self, page):
        return self.origin + self.prefix + page

    def accept(self, connection, request):
        if request.path != self.prefix + "socket":
            return connection.respond(HTTPStatus.FORBIDDEN, "Unexpected fixture path\n")

    def handle_chat(self, connection):
        with self.lock:
            self.connections += 1
            identity = self.connections
            self.connection = connection
        try:
            for raw in connection:
                data = json.loads(raw)
                with self.lock:
                    self.visibility = data["visibility"]
                    if "message" in data:
                        self.acks.append(
                            {
                                "connection": identity,
                                "message": data["message"],
                                "transcript": data["transcript"],
                                "live_log": data["live_log"],
                                "visibility": self.visibility,
                            }
                        )
        except ConnectionClosed:
            pass
        except (KeyError, TypeError, ValueError) as error:
            with self.lock:
                self.error = type(error).__name__
        finally:
            with self.lock:
                if self.connection is connection:
                    self.connection = None

    def snapshot(self):
        with self.lock:
            return {
                "visits": dict(self.visits),
                "connections": self.connections,
                "chat_open": self.connection is not None,
                "visibility": self.visibility,
                "acknowledgments": list(self.acks),
                "protocol_error": self.error,
            }


@contextmanager
def local_chat():
    # The fixture is also the process-local blocking proxy for non-loopback URLs.
    # It has no forwarding path. Both listening sockets bind to IPv4 loopback.
    with Fixture() as fixture:
        websocket_worker = None
        try:
            with serve(
                fixture.handle_chat,
                HOST,
                0,
                origins=[fixture.origin],
                process_request=fixture.accept,
                compression=None,
                ping_interval=None,
                open_timeout=2,
                close_timeout=1,
                max_size=256,
            ) as server:
                socket_origin = f"ws://{HOST}:{server.socket.getsockname()[1]}"
                fixture.socket_url = socket_origin + fixture.prefix + "socket"
                fixture.csp = (
                    "default-src 'none'; script-src 'unsafe-inline'; "
                    f"connect-src {socket_origin}"
                )
                websocket_worker = Thread(target=server.serve_forever, daemon=True)
                http_worker = Thread(target=fixture.serve_forever, args=(0.05,), daemon=True)
                websocket_worker.start()
                http_worker.start()
                try:
                    yield fixture
                finally:
                    fixture.shutdown()
                    http_worker.join()
        finally:
            if websocket_worker is not None and websocket_worker.ident is not None:
                websocket_worker.join()


def exercise(job, fixture, reader, report):
    deadline = job.started + 16
    window = SessionWindow(job, fixture, "streaming", report["streaming"])
    window.deadline = deadline
    frame = window.frame

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.05)
        if not result:
            raise RuntimeError(f"Expected {description}. Fixture: {fixture.snapshot()!r}")
        return result

    def at(page, visit):
        return job.owned_title(frame) == f"{TITLES[page]} {visit} — Astra"

    def select(page, visit=1):
        job.key(frame, ord("1") + tuple(TITLES).index(page), (0x11,))  # Ctrl+number
        expect(f"{page} visit {visit}", lambda: at(page, visit))

    def deliver(phase, visibility, *, mount_log=False):
        def ready():
            state = fixture.snapshot()
            return (
                state["connections"] == 1
                and state["chat_open"]
                and state["visibility"] == visibility
            )

        expect(f"the original socket while chat is {visibility}", ready)
        with fixture.lock:
            connection = fixture.connection
            sequence = len(fixture.acks) + 1
            live_log = mount_log or (
                bool(fixture.acks) and fixture.acks[-1]["live_log"]
            )
        message = str(sequence)
        if connection is None:
            raise RuntimeError("The original chat socket closed before message delivery")
        connection.send(json.dumps({"message": message, "mount_log": mount_log}))

        expected_ack = {
            "connection": 1,
            "message": message,
            "transcript": [str(index) for index in range(1, sequence + 1)],
            "live_log": live_log,
            "visibility": visibility,
        }

        def acknowledged():
            acks = fixture.snapshot()["acknowledgments"]
            if acks and acks[-1] == expected_ack:
                return acks[-1]

        report["delivery"][phase] = expect(f"message {message} acknowledged", acknowledged)

    def activity(phase):
        rows = task_rows(job, frame, reader, expect)
        names = {f"{title} 1": page for page, title in TITLES.items()}
        if len(rows) != len(names) or {row["name"] for row in rows} != names.keys():
            raise RuntimeError(f"Unexpected Task Manager rows: {rows!r}")
        result = {}
        for row in rows:
            page = names[row["name"]]
            details = cells(row)
            if details.get("Address") != fixture.url(page):
                raise RuntimeError(f"Unexpected Task Manager address for {page}")
            result[page] = details.get("Activity")
        report[phase] = result
        return result

    expect("the initial chat document", lambda: at(CHAT, 1))
    deliver("foreground", "visible")
    select(QUIET)
    select(FRONT)
    deliver("before_reclaim", "hidden")
    before = {CHAT: "Background", QUIET: "Background", FRONT: "Foreground"}
    expect("three loaded fixture tabs", lambda: activity("activity_before") == before)

    job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8
    # Low memory confirms this ordinary scripted page passed through the hint
    # path, while the static control proves the same cleanup could unload a tab.
    after = {CHAT: "Low memory", QUIET: "Unloaded", FRONT: "Foreground"}
    expect(
        "the quiet tab unloaded and the chat tab given a low memory target",
        lambda: activity("activity_after") == after,
    )
    if not at(FRONT, 1):
        raise RuntimeError("Foreground changed during reclaim")
    deliver("after_reclaim", "hidden")

    # Turn the same list into a live transcript while the original socket
    # and low-memory target are still active. A second sweep must revoke the
    # hint without a tab switch, which would also clear the hint.
    deliver("mounted_live_log", "hidden", mount_log=True)
    job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8
    expect(
        "the prior low-memory target cleared with the live transcript mounted",
        lambda: activity("activity_live_log")
        in ({**after, CHAT: "Background"}, {**after, CHAT: "Idle"}),
    )
    if not at(FRONT, 1):
        raise RuntimeError("Foreground changed during live chat reclaim")
    deliver("after_live_log_reclaim", "hidden")

    if fixture.snapshot()["visits"] != dict.fromkeys(TITLES, 1):
        raise RuntimeError("A fixture reloaded before tab reselection")
    select(QUIET, visit=2)
    select(CHAT)
    deliver("restored", "visible")

    open_streaming(window)
    window.choose(
        "Choose a stream for the left pane",
        f"Move here   ·   {TITLES[FRONT]} 1   ·   {fixture.origin}",
    )
    window.choose(
        "Choose a page for the right pane",
        f"Move here   ·   {TITLES[CHAT]} 1   ·   {fixture.origin}",
    )

    def streaming_panes():
        if at(FRONT, 1):
            return split_bounds(job, frame)

    paired = expect("the original pages in split view", streaming_panes)
    window.evidence["paired_bounds"] = paired
    deliver("paired", "visible")

    window.switch_workspace("Default")
    expect(
        "the Default workspace's quiet control without a split",
        lambda: at(QUIET, 2) and not split_bounds(job, frame),
    )
    deliver("outside_streaming", "hidden")

    open_streaming(window)
    window.choose("Streaming workspace", "Resume the streaming workspace")
    expect("the original split view resumed", lambda: streaming_panes() == paired)
    window.evidence["resumed_bounds"] = paired
    deliver("resumed_streaming", "visible")

    final = fixture.snapshot()
    if (
        final["visits"] != {CHAT: 1, QUIET: 2, FRONT: 1}
        or final["connections"] != 1
        or not final["chat_open"]
        or final["protocol_error"]
        or len(final["acknowledgments"]) != 9
    ):
        raise RuntimeError(f"Unexpected document or socket changes: {final!r}")


def run(exe, desktop, report):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with local_chat() as fixture:
            urls = [fixture.url(page) for page in TITLES]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server={fixture.origin} "
                f"--proxy-bypass-list={HOST}"
            )
            with (
                TaskRows() as reader,
                runner.Job(runner.Windows(), argv, env, desktop=desktop) as job,
            ):
                try:
                    exercise(job, fixture, reader, report)
                finally:
                    report["fixture"] = fixture.snapshot()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError("Could not remove the disposable profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/chat-connection-live"))
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    if os.name != "nt" or not exe.is_file() or exe.name.lower() != "astra.exe":
        parser.error("Use Windows and an Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    started = time.perf_counter()
    report = {
        "status": "failed",
        "action": "Ctrl+Shift+F8",
        "delivery": {},
        "streaming": {},
        "scope": (
            "An unmarked WebView2 loopback chat and the same semantic live log "
            "across manual reclaim and Streaming workspace changes."
        ),
    }
    try:
        if "ASTRA_DIAGNOSTIC_DESKTOP" in os.environ:
            check_desktop()
            run(exe, os.environ["ASTRA_DIAGNOSTIC_DESKTOP"], report)
        else:
            run_on_desktop(lambda desktop: run(exe, desktop, report))
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(
        "One chat socket survived both reclaim passes and workspace changes "
        f"in {report['seconds']:.2f}s"
    )


if __name__ == "__main__":
    main()
