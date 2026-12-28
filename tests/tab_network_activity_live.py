"""Check selected-tab response activity and outcomes in the isolated Windows Task Manager."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
from queue import Empty, Queue
import re
from threading import Lock, Thread

from features import powershell
from isolated_checks import check_desktop
from lifecycle import require
from msaa_live import client_for
from network_activity_live import Fixture, NetworkActivity
from smoke import VK_CONTROL, VK_SHIFT, WM_CLOSE, WM_GETTEXT, bind
from tabs_live import WM_COMMAND
from wheel_live import IsolatedWheel
from wizard import disposable_workspace


TABS = {"a": "Network fixture A", "b": "Network fixture B"}
TAB_LIST = 108
TAB_NETWORK = 116
TITLE = "Tab network activity"
TOTAL = re.compile(r"^Responses since opening: ([0-9]+)$", re.MULTILINE)
RATE = re.compile(r"^Latest sample: ([0-9]+(?:\.[0-9]+)?) responses/s$", re.MULTILINE)
WAITING = "Latest sample: Waiting for the first sample…"
STATUS_CLASSES = ("2xx", "3xx", "4xx", "5xx", "other_or_unavailable")
STATUSES = re.compile(
    r"^2xx: ([0-9]+) · 3xx: ([0-9]+) · 4xx: ([0-9]+) · 5xx: ([0-9]+)$\n"
    r"^Other or unavailable: ([0-9]+)$",
    re.MULTILINE,
)
PAGE = """<!doctype html><meta charset=utf-8><title>__TITLE__</title>
<link rel=icon href=data:,>
<script>
const tab = '__TAB__';
const control = new EventSource(`/${tab}/control`);
control.addEventListener('burst', ({data}) => {
    const {batch, statuses} = JSON.parse(data);
    statuses.forEach((status, index) => {
        fetch(`/${tab}/response/${batch}/${index}/${status}`, {cache: 'no-store'})
            .then(response => response.arrayBuffer());
    });
});
</script>"""


class TabFixture(Fixture):
    def do_GET(self):
        tab, _, route = self.path.lstrip("/").partition("/")
        if tab not in TABS:
            self.send_error(404)
        elif not route:
            page = PAGE.replace("__TITLE__", TABS[tab]).replace("__TAB__", tab).encode()
            self.respond("text/html", len(page))
            self.wfile.write(page)
        elif route == "control":
            self.run_control_stream(tab)
        elif outcome := re.fullmatch(r"response/[0-9]+/[0-9]+/(200|300|404|500)", route):
            self.send_response(int(outcome[1]))
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.send_header("Content-Length", "1")
            self.end_headers()
            self.wfile.write(b"x")
            self.record(self.path)
        else:
            self.send_error(404)

    def run_control_stream(self, tab):
        self.respond("text/event-stream")
        try:
            self.wfile.write(b": ready\n\n")
            self.record(self.path)
            while True:
                request = self.server.commands[tab].get(timeout=30)
                if request is None:
                    return
                payload = json.dumps(request)
                self.wfile.write(f"event: burst\ndata: {payload}\n\n".encode())
        except (ConnectionError, TimeoutError, Empty):
            self.record(f"/{tab}/interrupted")


@contextmanager
def serve_tab_fixture():
    with ThreadingHTTPServer(("127.0.0.1", 0), TabFixture) as server:
        server.ready, server.lock = Counter(), Lock()
        server.commands = {tab: Queue() for tab in TABS}
        worker = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            for commands in server.commands.values():
                commands.put(None)
            server.shutdown()
            worker.join()


def read_sample(text):
    text = text.replace("\r\n", "\n")
    total = TOTAL.search(text)
    rate = RATE.search(text)
    statuses = STATUSES.search(text)
    if total is None or statuses is None or (rate is None and WAITING not in text.splitlines()):
        return None
    return {
        "responses": int(total[1]),
        "responses_per_second": float(rate[1]) if rate else None,
        "http_status": dict(zip(STATUS_CLASSES, map(int, statuses.groups()), strict=True)),
    }


class TabNetworkActivity(NetworkActivity):
    def open_tabs(self):
        for index, (tab, title) in enumerate(TABS.items()):
            if index:
                self.browser.key(self.frame, ord("T"), VK_CONTROL)
                self.blank_tab(self.frame)
            url = f"http://127.0.0.1:{self.server.server_port}/{tab}"
            self.browser.navigate(self.frame, url)
            self.wait(
                f"fixture {tab} and its control stream",
                lambda: self.browser.state(self.frame) == (f"{title} — Astra", url)
                and self.signals().get(f"/{tab}/control") == 1,
            )

    def burst(self, tab, batch, statuses):
        self.server.commands[tab].put({"batch": batch, "statuses": statuses})
        paths = tuple(
            f"/{tab}/response/{batch}/{index}/{status}" for index, status in enumerate(statuses)
        )

        def completed():
            signals = self.signals()
            return all(signals.get(path) == 1 for path in paths)

        self.wait(f"all {len(statuses)} responses served for {tab} burst {batch}", completed)

    def network_button(self, manager):
        command = self.get_item(manager, TAB_NETWORK)
        require(command and self.native.visible(command), "Missing the native Tab network button")
        label = ctypes.create_unicode_buffer(128)
        self.browser.send(command, WM_GETTEXT, len(label), label)
        require(label.value.replace("&", "") == "Tab network", "Wrong Tab network button")
        enabled = bind(self.isolated.user, "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)
        return command, bool(enabled(command))

    @contextmanager
    def inspect_tab(self, manager, tab):
        listing = self.get_item(manager, TAB_LIST)
        require(listing, "Missing the native tab list")
        with client_for(self, listing) as reader:
            titles = {reader.name(index): index for index in range(1, len(TABS) + 1)}
            require(titles.keys() == set(TABS.values()), f"Unexpected fixture tabs: {titles}")
            reader.select(titles[TABS[tab]], 2)  # SELFLAG_TAKESELECTION
        command, enabled = self.network_button(manager)
        require(enabled, f"Tab network unavailable for {tab}")
        self.browser.post(manager, WM_COMMAND, TAB_NETWORK, command)
        dialog = self.wait(TITLE, lambda: self.dialog(TITLE))
        try:
            self.isolated.window_thread(self.browser, dialog)
            get_window = bind(self.isolated.user, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)
            require(get_window(dialog, 4) == manager, "Tab activity dialog did not belong to Task Manager")
            yield dialog
        finally:
            self.browser.post(dialog, WM_CLOSE)
            self.wait("Tab network activity to close", lambda: not self.browser.owns(dialog))

    def dialog_content(self, dialog):
        text = self.static_text(dialog, "Responses since opening: ")
        if read_sample(text) is not None:
            return text
        # The themed native TaskDialog may expose its content through DirectUI.
        self.browser.require_owned(dialog)
        pid = self.browser.process.pid
        labels = json.loads(powershell(rf"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]{dialog})
if ($root.Current.ProcessId -ne {pid} -or $root.Current.Name -cne '{TITLE}') {{
    throw 'The tab network dialog changed owner or title.'
}}
$scope = [Windows.Automation.TreeScope]::Descendants
$nodes = $root.FindAll($scope, [Windows.Automation.Condition]::TrueCondition)
$lines = @(foreach ($node in $nodes) {{
    $info = $node.Current
    if ($info.ProcessId -eq {pid} -and $info.Name) {{ $info.Name }}
}})
ConvertTo-Json -Compress -InputObject $lines
"""))
        return "\n".join(labels)

    def expect_sample(self, dialog, statuses=(), rate=None):
        expected_counts = dict.fromkeys(STATUS_CLASSES, 0)
        for status in statuses:
            expected_counts[f"{status // 100}xx"] += 1
        total = len(statuses)

        def expected():
            sample = read_sample(self.dialog_content(dialog))
            if sample is None:
                return None
            observed_total = sample["responses"]
            observed_rate = sample["responses_per_second"]
            observed_counts = sample["http_status"]
            require(sum(observed_counts.values()) == observed_total,
                    f"HTTP status totals do not match overall responses: {sample}")
            require(observed_total <= total, f"Expected {total} responses, saw {sample}")
            if observed_total != total:
                return None
            require(observed_counts == expected_counts,
                    f"Expected HTTP status totals {expected_counts}, saw {observed_counts}")
            if rate == "positive" and not (observed_rate and observed_rate > 0):
                return None
            if rate == "zero" and observed_rate != 0:
                return None
            return sample

        return self.wait(f"{total} responses and {rate or 'any'} response rate", expected)

    def run(self, report):
        self.launch()
        self.isolated.window_thread(self.browser, self.frame)
        blank_manager = self.open_manager()
        try:
            self.isolated.window_thread(self.browser, blank_manager)
            _, enabled = self.network_button(blank_manager)
            require(not enabled, "Tab network was enabled on the native blank tab")
            report["blank_tab_disabled"] = True
        finally:
            self.close_manager(blank_manager)
            self.browser.stroke(self.frame, VK_SHIFT, False)

        self.open_tabs()
        manager = self.open_manager()
        self.isolated.window_thread(self.browser, manager)
        a_responses = (404, 404)
        b_responses = (200, 300, 404, 500)
        try:
            with self.inspect_tab(manager, "b") as dialog:
                report["b_initial"] = self.expect_sample(dialog)
                self.burst("a", batch=1, statuses=a_responses)
                self.burst("b", batch=2, statuses=b_responses)
                report["b_active"] = self.expect_sample(dialog, b_responses, "positive")
                report["b_quiet"] = self.expect_sample(dialog, b_responses, "zero")
            self.burst("b", batch=4, statuses=(500,))
            with self.inspect_tab(manager, "a") as dialog:
                report["background_a_initial"] = self.expect_sample(dialog)
                self.burst("a", batch=3, statuses=a_responses)
                report["background_a_active"] = self.expect_sample(dialog, a_responses, "positive")
            with self.inspect_tab(manager, "b") as dialog:
                report["b_reopened"] = self.expect_sample(dialog, rate="zero")
            report["fixture"] = self.signals()
            for tab in TABS:
                require(report["fixture"].get(f"/{tab}/control") == 1, "Control stream reconnected")
                require(not report["fixture"].get(f"/{tab}/interrupted"), "Control stream interrupted")
        finally:
            self.close_manager(manager)
            self.browser.stroke(self.frame, VK_SHIFT, False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.timeout = 6
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"status": "failed", "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    try:
        with disposable_workspace() as temporary, serve_tab_fixture() as server:
            test = TabNetworkActivity(args, Path(temporary) / "profile", server, isolated)
            try:
                test.run(report)
            finally:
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
