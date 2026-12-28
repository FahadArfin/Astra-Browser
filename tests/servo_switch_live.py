"""Open pinned Servo MSE from Astra, then verify WebView2 exits after tab unload."""

import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
from queue import Empty
import re
import tempfile
import time

from isolated_checks import check_desktop
from msaa_live import client_for, require
from smoke import VK_SHIFT, WM_CLOSE, SmokeFailure, bind, win_error
from tab_memory import cells
from tabflows import VK_ESCAPE, loopback_tabs
from tabs_live import STATE_BUSY, description
from unload_live import BLANK, UnloadLive, job_processes
from webrust2_routes import (
    SERVO_TITLE, checked_host, file_hash, loopback_fixture, runner,
)
from wheel_live import IsolatedWheel


WEBVIEW = "msedgewebview2.exe"
ASTRA = "astra.exe"
SERVO = "webrust2-mse.exe"
SERVO_ROLE = "WebRust2 Servo"
PROMPT = "WebRust2 \u00b7 Servo MSE"
MANAGER_TITLE = "Browser Task Manager"
PROCESS_LIST = 107
LVM_GETITEMCOUNT = 0x1004
MSE_REQUIRED = (
    "original_page", "media_source", "source_buffer", "media_source_object_url",
    "mse_h264", "mse_aac", "mse_vp8", "mse_opus",
)


class ServoSwitch(UnloadLive):
    def job_members(self):
        # A NULL job handle queries membership in the runner job of this
        # Python process. Only that job can supply the Servo teardown target.
        buffer = ctypes.create_string_buffer(8 + 256 * ctypes.sizeof(ctypes.c_size_t))
        if not self.api.query_job(None, 3, buffer, len(buffer), None):
            raise win_error("QueryInformationJobObject(JobObjectBasicProcessIdList)")
        count = ctypes.cast(buffer, ctypes.POINTER(wintypes.DWORD))[1]
        ids = ctypes.cast(ctypes.byref(buffer, 8), ctypes.POINTER(ctypes.c_size_t))
        pids = set(ids[:count])
        require(
            os.getpid() in pids and self.browser.process.pid in pids,
            "The fixture and Astra are not both in the isolated job",
        )
        return pids

    def servo_window(self):
        matches = [
            hwnd for hwnd in self.api.windows(self.job_members())
            if self.api.title(hwnd) == SERVO_TITLE
        ]
        require(len(matches) <= 1, "Multiple standalone Servo windows appeared")
        return matches[0] if matches else None

    def servo_process(self, hwnd, binary):
        pid = self.api.pid(hwnd)
        require(pid in self.job_members(), "The Servo window is outside the isolated job")
        self.isolated.window_thread(self.browser, hwnd)
        # Hold the specific process through teardown so its PID cannot be reused.
        access = 0x00100400  # SYNCHRONIZE | PROCESS_QUERY_INFORMATION
        process = self.api.open_process(access, False, pid)
        if not process:
            raise win_error("OpenProcess(Servo)")
        try:
            image = ctypes.create_unicode_buffer(32768)
            length = wintypes.DWORD(len(image))
            if not self.api.process_image(process, 0, image, ctypes.byref(length)):
                raise win_error("QueryFullProcessImageNameW(Servo)")
            require(
                Path(image.value).resolve(strict=True) == binary,
                "The Servo window is not owned by the pinned host",
            )
            return pid, process
        except Exception:
            self.api.close(process)
            raise

    def close_servo(self, hwnd, pid, process):
        require(
            self.api.pid(hwnd) == pid and pid in self.job_members()
            and self.api.title(hwnd) == SERVO_TITLE,
            "The standalone window changed before teardown",
        )
        self.isolated.window_thread(self.browser, hwnd)
        require(self.api.post(hwnd, WM_CLOSE, 0, 0), "The owned Servo window rejected close")
        require(self.api.wait_handle(process, 3000) == 0, "Servo did not exit after its window closed")
        get_exit_code = bind(
            ctypes.WinDLL("kernel32", use_last_error=True), "GetExitCodeProcess",
            wintypes.BOOL, wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD),
        )
        result = wintypes.DWORD()
        require(
            get_exit_code(process, ctypes.byref(result)) and result.value == 0,
            "The pinned Servo host did not exit cleanly",
        )

    def servo_image_policy(self, process):
        get_policy = bind(
            ctypes.WinDLL("kernel32", use_last_error=True), "GetProcessMitigationPolicy",
            wintypes.BOOL, wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, ctypes.c_size_t,
        )
        flags = wintypes.DWORD()
        if not get_policy(process, 10, ctypes.byref(flags), ctypes.sizeof(flags)):
            raise win_error("GetProcessMitigationPolicy(ProcessImageLoadPolicy)")
        observed = {"block_remote_images": bool(flags.value & 1),
                    "block_low_integrity_images": bool(flags.value & 2),
                    "prefer_system32": bool(flags.value & 4)}
        if not get_policy(process, 13, ctypes.byref(flags), ctypes.sizeof(flags)):
            raise win_error("GetProcessMitigationPolicy(ProcessChildProcessPolicy)")
        observed["block_child_processes"] = flags.value & 5 == 1
        # Query the live, pinned player selected by the Tools menu.
        flags.value = 0
        if not get_policy(process, 6, ctypes.byref(flags), ctypes.sizeof(flags)):
            raise win_error("GetProcessMitigationPolicy(ProcessExtensionPointDisablePolicy)")
        observed["disable_legacy_extension_points"] = bool(flags.value & 1)
        require(all(observed.values()), f"The pinned Servo process lacks launch policies: {observed}")
        return observed

    def sample(self, stage):
        result = job_processes(self.browser.process.pid)
        self.process_observations[stage] = result
        require("unavailable" not in result, f"The job sample is unavailable for {stage}")
        return result

    def process_rows(self, listing):
        count = self.browser.send(listing, LVM_GETITEMCOUNT, 0, ctypes.c_int())
        require(0 < count <= 256, f"Unexpected Task Manager process count {count}")
        try:
            with client_for(self, listing) as client:
                rows = [
                    (client.name(index), description(client, index))
                    for index in range(1, count + 1)
                ]
        except SmokeFailure:
            if self.browser.send(listing, LVM_GETITEMCOUNT, 0, ctypes.c_int()) != count:
                return None  # The native list changed during the read.
            raise
        if self.browser.send(listing, LVM_GETITEMCOUNT, 0, ctypes.c_int()) != count:
            return None
        return [{"role": name, **cells({"details": details})} for name, details in rows]

    def registered_servo(self, listing, pid):
        rows = self.wait("native Task Manager process rows", lambda: self.process_rows(listing))
        matched = [row for row in rows if row["role"] == SERVO_ROLE or row.get("PID") == str(pid)]
        require(
            len(matched) == 1 and matched[0]["role"] == SERVO_ROLE and matched[0].get("PID") == str(pid),
            f"Task Manager did not list one {SERVO_ROLE} row for the owned PID {pid}. Rows were {rows!r}.",
        )
        row = matched[0]
        result = {"role": row["role"], "pid": pid}
        for column, key in (("Private WS", "private_working_set_mib"), ("Private commit", "private_commit_mib")):
            reading = row.get(column, "")
            require(re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", reading),
                    f"Task Manager displayed no numeric {column} for Servo PID {pid}. Value was {reading!r}.")
            result[key] = float(reading)
        return result

    def wait_for_servo_row_removal(self, listing, pid):
        def remaining():
            rows = self.process_rows(listing)
            if not rows or any(row["role"] == SERVO_ROLE or row.get("PID") == str(pid) for row in rows):
                return None
            return rows if any(row["role"] == "Browser UI" and row.get("PID") == str(self.browser.process.pid)
                               for row in rows) else None

        return self.wait("the same Task Manager to remove the exited Servo host", remaining)

    def run_switch(self, binary, url, fixture, report):
        self.api = runner.Windows()
        with self.session("servo-switch", (2,)):
            original = self.active(2)
            title = self.tab_name(2)
            source_url = self.server.url(2)
            selected = f"{title} \u2014 Astra", source_url
            self.wait("the source tab to finish loading", lambda: not self.layout()[title][1] & STATE_BUSY)
            tabs = {tab["url"]: tab["id"] for tab in self.committed_tabs()}
            require(self.requests(2) == original.document == 1, "Unexpected source page load")
            before = self.sample("webview2_before_servo")
            require(
                {ASTRA, WEBVIEW} <= before["images"].keys(),
                "Astra and WebView2 were not both observed before the switch",
            )

            self.menu("o", "v")  # T&ools → WebRust2 · Ser&vo MSE
            self.isolated.window_thread(self.browser, self.dialog(PROMPT))
            self.submit(PROMPT, url)
            hwnd = self.wait("the owned pinned Servo window", self.servo_window)
            pid, process = self.servo_process(hwnd, binary)
            manager = None
            try:
                report["servo_image_policy"] = self.servo_image_policy(process)
                try:
                    capabilities = fixture.get(timeout=self.args.timeout)
                except Empty:
                    raise SmokeFailure("The standalone Servo fixture did not report capabilities") from None
                report["servo_fixture"] = capabilities
                missing = [key for key in MSE_REQUIRED if not capabilities[key]]
                require(not missing, f"The pinned Servo fixture lacked these capabilities: {missing}")
                require(
                    self.browser.state(self.frame) == selected and self.requests(2) == 1,
                    "Starting Servo changed the original Astra tab",
                )
                self.retained_tabs(tabs)
                overlap = self.sample("servo_and_webview2")
                require(
                    {ASTRA, SERVO, WEBVIEW} <= overlap["images"].keys(),
                    "Astra, WebView2 and Servo were not all observed before unload",
                )

                self.unload(2, confirmed=True)
                self.wait("a new blank active Astra tab", lambda: self.browser.state(self.frame) == BLANK)
                status = self.unloaded_status(title)
                self.retained_tabs(tabs, new_blank=True)

                def servo_and_no_webview():
                    pids = self.job_members() - {os.getpid()}
                    names = self.api.image_names(pids)
                    return (
                        {ASTRA, SERVO} <= names.keys()
                        and WEBVIEW not in names
                        and sum(names.values()) == len(pids)
                    )

                self.wait(
                    "Astra and Servo to remain after WebView2 exits",
                    servo_and_no_webview,
                    diagnostic=lambda: self.api.image_names(self.job_members() - {os.getpid()}),
                )
                require(
                    self.api.pid(hwnd) == pid and self.servo_window() == hwnd,
                    "The pinned Servo window did not survive Astra tab unload",
                )
                self.hold_without_reload(2, 1, BLANK)
                after = self.sample("servo_after_webview2_exit")
                require(
                    {ASTRA, SERVO} <= after["images"].keys()
                    and WEBVIEW not in after["images"]
                    and not after["unidentified"],
                    "The process sample changed after WebView2 exited",
                )
                report["source_tab"] = {"id": tabs[source_url], "status": status, "requests": 1}
                if self.args.check_accounting:
                    self.browser.stroke(self.frame, VK_SHIFT, False)
                    self.browser.key(self.frame, VK_ESCAPE, VK_SHIFT)
                    manager = self.dialog(MANAGER_TITLE)
                    self.isolated.window_thread(self.browser, manager)
                    get_item = bind(self.isolated.user, "GetDlgItem", wintypes.HWND, wintypes.HWND, ctypes.c_int)
                    listing = get_item(manager, PROCESS_LIST)
                    require(listing, "Task Manager is missing the native process list")
                    self.browser.require_owned(listing)
                    report["servo_task_manager"] = {"after_unload": self.registered_servo(listing, pid)}
            finally:
                try:
                    self.close_servo(hwnd, pid, process)
                    report["servo_graceful_exit"] = True
                    if "servo_task_manager" in report:
                        rows = self.wait_for_servo_row_removal(listing, pid)
                        report["servo_task_manager"]["after_servo_exit"] = rows
                finally:
                    try:
                        if manager and self.browser.owns(manager):
                            self.browser.post(manager, WM_CLOSE)
                            self.wait("Task Manager to close", lambda: not self.browser.owns(manager))
                            self.browser.stroke(self.frame, VK_SHIFT, False)
                    finally:
                        self.api.close(process)
            self.browser.post(self.frame, WM_CLOSE)
            require(self.browser.process.wait(timeout=3) == 0, "Astra did not exit cleanly")
            report["astra_graceful_exit"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--check-accounting", action="store_true",
                        help="Check the owned Servo process row before and after its exit")
    args = parser.parse_args()
    isolated = IsolatedWheel()
    check_desktop()
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 4
    started = time.monotonic()
    report = {"status": "failed", "astra_sha256": file_hash(args.exe), "launcher": "Tools menu"}
    try:
        binary = checked_host(args.exe, "mse", report)
        with (
            tempfile.TemporaryDirectory(prefix="astra-servo-switch-", ignore_cleanup_errors=True) as temp,
            loopback_tabs() as server,
            loopback_fixture() as (url, fixture),
        ):
            suite = ServoSwitch(args, Path(temp).resolve(), server, isolated)
            report["owned_job_processes"] = suite.process_observations
            suite.run_switch(binary, url, fixture, report)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - started, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
