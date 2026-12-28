"""Exercise automatic sleep, protected tabs and wake in an isolated Astra instance."""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
import ctypes
import hashlib
import http.server
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlsplit

import smoke


STATIC_ARTICLE = "<body style='background:#0c6255'><h1>Static article</h1>"
FRONT_COLOR = (182, 126, 55)
PAGES = {
    "idle": STATIC_ARTICLE,
    "kept": STATIC_ARTICLE,
    "draft": """<textarea id="editor"></textarea>
        <script>
        const editor = document.querySelector("textarea");
        editor.value = "Edited local draft";
        setInterval(() => {
          if (editor.value === "Edited local draft") fetch("/draft-" + document.visibilityState);
        }, 1000);
        </script>""",
    "media": """<video muted playsinline autoplay></video>
        <script>
        const v = document.querySelector("video");
        const canvas = document.createElement("canvas");
        const ctx = canvas.getContext("2d");
        let frame = 0;
        function draw() {
          ctx.fillStyle = frame++ % 2 ? "#4060bf" : "#5070bf";
          ctx.fillRect(0,0,300,150);
        }
        draw();
        v.srcObject = canvas.captureStream(5);
        v.muted = true;
        v.play();
        setInterval(draw, 200);
        let last = 0;
        setInterval(() => {
          if (v.muted && !v.paused && v.currentTime > last)
            fetch("/media-" + document.visibilityState);
          last = v.currentTime;
        }, 1000);
        </script>""",
    "front": f"<body style='background:rgb{FRONT_COLOR}'><h1>Foreground control</h1>",
}


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        name = urlsplit(self.path).path[1:]
        if name in PAGES:
            page = f"<!doctype html><title>Lifecycle {name}</title>{PAGES[name]}"
            data = page.encode()
        elif name in {"draft-hidden", "draft-visible", "media-hidden", "media-visible"}:
            data = b""
        else:
            return self.send_error(404)
        with self.server.lock:
            self.server.ready[name] += 1
        self.send_response(200 if data else 204)
        self.send_header("Content-Type", "text/html")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


@contextmanager
def fixtures():
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.lock = threading.Lock()
        server.ready = Counter()
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


# Windows' built-in accessibility proxy exposes report-view cells in the
# description of each item. Read only the lists owned by this test process.
ACCESS = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName Accessibility
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Acc {
    [DllImport("oleacc.dll")] public static extern int AccessibleObjectFromWindow(
        IntPtr hwnd, uint id, ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out object result);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
}
"@
function Read-AstraRows([int] $id, [string] $selectName = "") {
    $iid = [Accessibility.IAccessible].GUID
    $list = [Acc]::GetDlgItem([IntPtr]DIALOG_HANDLE, $id)
    [uint32]$owner = 0
    [void][Acc]::GetWindowThreadProcessId($list, [ref]$owner)
    if ($owner -ne ASTRA_PID) { throw "Wrong process" }
    $o = $null
    $hr = [Acc]::AccessibleObjectFromWindow($list,4294967292,[ref]$iid,[ref]$o)
    if ($hr -ne 0) { throw "Cannot read Astra list" }
    $count = [Acc]::SendMessageW($list, 0x1004, [IntPtr]::Zero, [IntPtr]::Zero).ToInt32()
    for ($index=1; $index -le $count; $index++) {
        $name = $o.accName($index)
        if ($selectName -and $name -eq $selectName) { [void]$o.accSelect(2, $index) }
        @{name=$name; details=$o.accDescription($index)}
    }
}
@{tabs=@(Read-AstraRows 108 TAB_SELECTION); processes=@(Read-AstraRows 107)} | ConvertTo-Json -Depth 4 -Compress
"""


def require(value, reason):
    if not value:
        raise smoke.SmokeFailure(reason)


def memory(rows):
    totals = {}
    for column in ["Private WS", "Private commit"]:
        values = [re.search(rf"{column}: ([0-9.]+)", row["details"]) for row in rows]
        totals[column] = (
            round(sum(float(v[1]) for v in values), 1) if all(values) else None
        )
    return totals


class Lifecycle(smoke.Smoke):
    def dialog(self, caption):
        found = []

        @self.native.enumerator
        def visit(hwnd, unused):
            if self.browser.owns(hwnd) and self.native.visible(hwnd):
                title = ctypes.create_unicode_buffer(128)
                self.native.window_title(hwnd, title, len(title))
                if title.value == caption:
                    found.append(hwnd)
            return True

        self.native.enum_windows(visit, 0)
        return found[0] if found else None

    def manager(self):
        return self.dialog("Browser Task Manager")

    def close_fixtures(self):
        """Respond only to this temporary profile's unsaved draft warning."""
        self.browser.post(self.frame, smoke.WM_CLOSE)
        deadline = time.monotonic() + 10
        accepted = False
        while self.browser.process.poll() is None and time.monotonic() < deadline:
            if not accepted and (hwnd := self.dialog("Close pages?")):
                edit = self.browser.address(hwnd)
                require(edit, "Missing close confirmation text")
                body = ctypes.create_unicode_buffer(4096)
                self.browser.send(edit, smoke.WM_GETTEXT, len(body), body)
                require(
                    body.value.strip()
                    == "A page may have unsaved changes or could not be checked. Close anyway?",
                    "Unexpected close warning",
                )
                yes = self.native.find_child(hwnd, None, "Button", "Yes")
                require(yes, "Missing close confirmation button")
                self.browser.post(yes, 0x00F5)  # BM_CLICK
                accepted = True
            time.sleep(0.05)
        self.report["accepted_draft_warning"] = accepted
        require(self.browser.process.poll() == 0, "Astra failed to close cleanly")

    def inspect(self, phase, *, enable_keep_awake=False):
        self.browser.key(self.frame, 27, smoke.VK_SHIFT)
        hwnd = self.wait("Astra task manager", self.manager)
        try:
            script = (
                ACCESS.replace("DIALOG_HANDLE", str(hwnd))
                .replace("ASTRA_PID", str(self.browser.process.pid))
                .replace("TAB_SELECTION", "'Lifecycle kept'" if enable_keep_awake else "''")
            )
            output = subprocess.run(
                ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                stdout=subprocess.PIPE,
                timeout=12,
                check=True,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            sample = json.loads(output.stdout.decode("utf-8-sig"))
            self.browser.capture(hwnd, smoke.PW_RENDERFULLCONTENT).save(
                self.args.out / f"{phase}.png"
            )
            self.report[phase] = sample
            sample["total_mib"] = memory(sample["processes"])
            sample["signals"] = self.signals()
            sample["keep_awake_tabs"] = [
                row["name"].removeprefix("Lifecycle ")
                for row in sample["tabs"]
                if "Sleeping: Keep awake" in row["details"].split(", ")
            ]
            states = {
                row["name"].removeprefix("Lifecycle "): row["details"]
                .split(",")[0]
                .removeprefix("Activity: ")
                for row in sample["tabs"]
            }
            print(phase, states, sample["total_mib"], flush=True)
            require(set(states) == set(PAGES), "Task Manager omitted a fixture")
            require(len(sample["processes"]) > 1, "Missing WebView2 process rows")
            if enable_keep_awake:
                button = self.native.find_child(hwnd, None, "Button", "&Keep awake")
                require(button, "Missing Keep awake button")
                self.browser.post(button, 0x00F5)  # BM_CLICK
                self.wait("Keep awake to close Task Manager", lambda: not self.manager())
            return states
        finally:
            if self.browser.owns(hwnd):
                self.browser.post(hwnd, smoke.WM_CLOSE)
                self.wait("Task Manager to close", lambda: not self.manager())
            # The modal dialog can consume our posted Shift keyup. Release
            # the synthetic modifier explicitly in the frame's own loop.
            self.browser.stroke(self.frame, smoke.VK_SHIFT, False)

    def signals(self):
        with self.server.lock:
            return dict(self.server.ready)

    def at(self, name):
        url = f"http://127.0.0.1:{self.server.server_port}/{name}"
        return self.browser.state(self.frame) == (f"Lifecycle {name} \u2014 Astra", url)

    def restore_sleeping_tab(self):
        idle_color = smoke.PAGES["one"]

        def control_capture_mode():
            if not self.at("front"):
                return None
            for flags in (smoke.PW_RENDERFULLCONTENT, 0):
                try:
                    capture = self.browser.capture(self.frame, flags)
                except OSError:
                    continue
                if capture.contains(FRONT_COLOR) and not capture.contains(idle_color):
                    return (flags,)
            return None

        (flags,) = self.wait("the foreground control's pixels before wake", control_capture_mode)
        started = time.perf_counter()
        self.browser.key(self.frame, ord("1"), smoke.VK_CONTROL)
        selected_at = None

        def restored_frame():
            nonlocal selected_at
            if not self.at("idle"):
                return None
            if selected_at is None:
                selected_at = time.perf_counter()
            capture = self.browser.capture(self.frame, flags)
            captured_at = time.perf_counter()
            if capture.contains(idle_color) and not capture.contains(FRONT_COLOR):
                return capture, captured_at
            return None

        capture, captured_at = self.wait("the restored idle article's pixels", restored_frame)
        capture.save(self.args.out / "awake.png")
        return {
            "sleeping_tab_restore_ms": (captured_at - started) * 1000,
            "native_selection_ms": (selected_at - started) * 1000,
            "print_window_flags": flags,
        }

    def launch(self):
        self.start(restore=False)
        (self.frame,) = self.wait("Astra frame", lambda: self.window_count(1))
        self.blank_tab(self.frame)

    def run(self, report):
        self.report = report
        self.launch()
        self.browser.post(self.frame, smoke.WM_CLOSE)
        require(
            self.browser.process.wait(timeout=10) == 0, "Profile initialization failed"
        )
        (database,) = self.profile.rglob("session.sqlite3")
        with closing(sqlite3.connect(database)) as db, db:
            where = " WHERE kind=0 AND owner=0 AND position=0"
            settings = json.loads(
                db.execute("SELECT payload FROM session_rows" + where).fetchone()[0]
            )
            settings.update(sleep_minutes=1, memory_mb=0, mode="Balanced")
            db.execute(
                "UPDATE session_rows SET payload=?" + where, (json.dumps(settings),)
            )

        self.launch()
        for i, name in enumerate(PAGES):
            if i:
                self.browser.key(self.frame, ord("T"), smoke.VK_CONTROL)
                self.blank_tab(self.frame)
            self.browser.navigate(
                self.frame, f"http://127.0.0.1:{self.server.server_port}/{name}"
            )
            self.wait(name, lambda: self.at(name))
            if name in ("media", "draft"):
                self.wait(
                    name + " ready", lambda: self.signals().get(name + "-visible")
                )
        self.wait(
            "hidden protected pages",
            lambda: all(self.signals().get(n + "-hidden") for n in ("draft", "media")),
        )
        self.inspect("mark_keep_awake", enable_keep_awake=True)
        before = self.inspect("before")
        require(
            before["idle"] in {"Background", "Idle", "Low memory"},
            "Automatic control was not initially awake in the background",
        )
        require(
            before["kept"] == "Active background"
            and report["before"]["keep_awake_tabs"] == ["kept"]
            and report["before"]["signals"].get("kept") == 1,
            "Keep awake was not enabled on the original hidden article",
        )
        self.passed(
            "All five pages loaded and the draft and muted video reported hidden activity"
        )
        start = time.monotonic()
        time.sleep(80)
        report["quiet_seconds"] = round(time.monotonic() - start, 2)
        after = self.inspect("after")
        require(after["idle"].startswith("Suspended"), "Automatic suspension missing")
        require(after["front"].startswith("Foreground"), "Control lost foreground")
        require(
            after["kept"] == "Active background"
            and report["after"]["keep_awake_tabs"] == ["kept"]
            and report["after"]["signals"].get("kept") == 1,
            "Automatic suspension interrupted or reloaded the Keep awake article",
        )
        for name in ("media", "draft"):
            require(
                after[name].startswith(("Background", "Active background")),
                f"{name} interrupted",
            )
            require(
                report["after"]["signals"][name + "-hidden"]
                > report["before"]["signals"][name + "-hidden"],
                f"{name} did not progress while hidden",
            )
        self.wait(
            "continued hidden playback after the suspension deadline",
            lambda: self.signals()["media-hidden"]
            > report["after"]["signals"]["media-hidden"],
        )
        self.passed("Idle page suspended while Keep awake, draft and muted media stayed active")
        restore_timing = self.restore_sleeping_tab()
        time.sleep(0.5)
        self.screenshot(self.frame, "settled.png", "one")
        woke = self.inspect("wake")
        require(
            woke["idle"].startswith("Foreground") and self.signals()["idle"] == 1,
            "Wake reloaded the page or failed to return to foreground",
        )
        report["sleeping_tab_restore"] = restore_timing
        self.passed(
            "The original idle page returned to the foreground without another request"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/lifecycle"))
    args = parser.parse_args()
    args.timeout = 20
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "exe": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed",
    }
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-lifecycle-", ignore_cleanup_errors=True
            ) as root,
            fixtures() as server,
        ):
            test = Lifecycle(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(report)
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
                    if hwnd := test.manager():
                        test.browser.post(hwnd, smoke.WM_CLOSE)
                    test.browser.cleanup()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2), encoding="utf-8"
        )


if __name__ == "__main__":
    main()
