"""Check WebView2 renderer placement for one loopback frame pair in Astra."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile

import lifecycle
import quick_sleep
import smoke
import tab_memory


INSPECT_PROCESS = 101
TITLE = "Loopback frames ready"
SELECT_PROCESS = lifecycle.ACCESS.split("function Read-AstraRows", 1)[0] + r"""
$list = [Acc]::GetDlgItem([IntPtr]DIALOG_HANDLE, 107)
[uint32]$owner = 0
[void][Acc]::GetWindowThreadProcessId($list, [ref]$owner)
if ($owner -ne ASTRA_PID) { throw "Unexpected list owner" }
$iid = [Accessibility.IAccessible].GUID
$o = $null
if ([Acc]::AccessibleObjectFromWindow($list,4294967292,[ref]$iid,[ref]$o) -ne 0) {
    throw "Cannot read process table"
}
$count = [Acc]::SendMessageW($list, 0x1004, [IntPtr]::Zero, [IntPtr]::Zero).ToInt32()
for ($index=1; $index -le $count; $index++) {
    if ($o.accName($index) -eq "Renderer" -and
        $o.accDescription($index) -match '(?:^|, )PID: RENDERER_PID(?:,|$)') {
        [void]$o.accSelect(2, [int]$index)
        exit 0
    }
}
throw "Mapped renderer missing from the process table"
"""


class SiteIsolation(quick_sleep.QuickSleep):
    def inspect_renderer(self, manager, pid):
        script = (
            SELECT_PROCESS.replace("DIALOG_HANDLE", str(manager))
            .replace("ASTRA_PID", str(self.browser.process.pid))
            .replace("RENDERER_PID", str(pid))
        )
        subprocess.run(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
            timeout=15,
            check=True,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.browser.post(manager, quick_sleep.WM_COMMAND, INSPECT_PROCESS)
        dialog = self.wait("renderer details", lambda: self.dialog("Process details"))
        try:
            # The message box also contains a static icon control.
            control = None
            while control := self.native.find_child(dialog, control, "Static", None):
                text = ctypes.create_unicode_buffer(8192)
                self.browser.send(control, smoke.WM_GETTEXT, len(text), text)
                if not text.value.startswith(f"Renderer · PID {pid}\r\n"):
                    continue
                match = re.search(
                    r"Cross-site pairs on different renderers (\d+) · Same renderer (\d+)",
                    text.value,
                )
                lifecycle.require(match, "Missing frame placement observations")
                return {
                    "pid": pid,
                    "separate": int(match[1]),
                    "together": int(match[2]),
                }
            raise smoke.SmokeFailure(f"Could not confirm inspected renderer {pid}")
        finally:
            self.browser.post(dialog, smoke.WM_CLOSE)
            self.wait("renderer details to close", lambda: not self.dialog("Process details"))

    def run(self, reader, report):
        self.report = report
        port = self.server.server_port
        parent = f"http://127.0.0.1:{port}"
        child = f"http://localhost:{port}"
        url = parent + "/site-parent"
        report.update(parent=url, child=child + "/site-child")
        # The existing fixture server is bound to IPv4 loopback. Readiness
        # requires the intended iframe window and exact child origin.
        lifecycle.PAGES["site-parent"] = f"""
            <h1>Parent</h1><script>
            const player = document.createElement("iframe");
            addEventListener("message", event => {{
                if (event.source === player.contentWindow && event.origin === "{child}"
                    && event.data === "frame-ready") document.title = "{TITLE}";
            }});
            player.src = "{child}/site-child";
            document.body.append(player);
            </script>"""
        lifecycle.PAGES["site-child"] = f"""
            <h1>Child</h1><script>
            addEventListener("load", () => parent.postMessage("frame-ready", "{parent}"));
            </script>"""
        self.launch()
        self.browser.navigate(self.frame, url)
        self.wait(
            "cross-site frame to finish loading",
            lambda: self.browser.state(self.frame) == (f"{TITLE} — Astra", url),
        )
        self.passed("The parent received the child frame's load message from localhost")
        manager = self.open_manager()

        def mapped():
            rows = reader.read(manager, self.browser.process.pid)
            if len(rows) != 1 or rows[0]["name"] != TITLE:
                return None
            cells = tab_memory.cells(rows[0])
            lifecycle.require(cells["Address"] == url, "Wrong fixture tab")
            value = cells.get("Renderer PID(s)", "")
            if re.fullmatch(r"\d+(?: \+ \d+)*", value):
                return [int(pid) for pid in value.split(" + ")]
            return None

        try:
            pids = self.wait("stable tab renderer mapping", mapped)
            report["mapped_pids"] = pids
            observations = report["observations"] = []
            lifecycle.require(len(pids) <= 2, "Unexpected extra renderer for two frames")
            for pid in pids:
                observations.append(self.inspect_renderer(manager, pid))
            lifecycle.require(
                len(set(pids)) == 2
                and sorted((row["separate"], row["together"]) for row in observations)
                == [(0, 0), (1, 0)],
                f"Expected one cross-site child in a separate renderer, got {observations}",
            )
            lifecycle.require(mapped() == pids, "Renderer mapping changed during inspection")
            report["child_pid"] = next(row["pid"] for row in observations if row["separate"])
            report["parent_pid"] = next(pid for pid in pids if pid != report["child_pid"])
            self.passed("Only the child renderer reported the cross-site pair")
        finally:
            self.close_manager(manager)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/site-isolation"))
    args = parser.parse_args()
    args.timeout = 15
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "exe": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed",
    }
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-sites-", ignore_cleanup_errors=True) as root,
            lifecycle.fixtures() as server,
            quick_sleep.TaskRows() as reader,
        ):
            test = SiteIsolation(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(reader, report)
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
                    test.browser.cleanup()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        lifecycle.PAGES.pop("site-parent", None)
        lifecycle.PAGES.pop("site-child", None)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
