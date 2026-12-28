"""Exercise the Windows portable ZIP from extraction through clean shutdown.

    python -B tests/portable_launcher.py --zip PATH --out PATH

The batch launcher and its descendants run in a new Windows Job. UI messages
target the extracted Astra executable only after its PID and arguments match.
"""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import stat
import subprocess
import sys
from zipfile import BadZipFile, ZipFile

from features import ChildProcess
from renderer_recovery import Job, Windows, command_args, wait_for
from smoke import Browser, Native, SmokeFailure, WM_CLOSE, bind, loopback_fixture
from wizard import TDM_CLICK_BUTTON, disposable_workspace, run_server


LAUNCHER = "Launch Astra Portable.cmd"
START_FRESH = 101


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def unsafe_part(part):
    if not part or part in (".", "..") or part.endswith((" ", ".")):
        return True
    if any(ord(c) < 32 or c in '<>:"/\\|?*' for c in part):
        return True
    if hasattr(os.path, "isreserved"):
        return os.path.isreserved(part)
    return Path(part).is_reserved()


def extract(archive, folder):
    seen = set()
    with ZipFile(archive) as bundle:
        for entry in bundle.infolist():
            name = entry.filename.rstrip("/")
            parts = name.split("/")
            if (
                name.casefold() in seen
                or "\\" in name
                or stat.S_ISLNK(entry.external_attr >> 16)
                or any(unsafe_part(part) for part in parts)
            ):
                raise SmokeFailure(f"Invalid or repeated ZIP member: {entry.filename!r}")
            seen.add(name.casefold())
            target = folder.joinpath(*parts)
            if not target.resolve().is_relative_to(folder):
                raise SmokeFailure(f"ZIP member leaves the extraction folder: {entry.filename!r}")
            if entry.is_dir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with bundle.open(entry) as source, target.open("xb") as output:
                    shutil.copyfileobj(source, output)


def launcher_environment(workspace, port):
    environment = {k: v for k, v in os.environ.items() if not k.upper().startswith("WEBVIEW2_")}
    for key, name in [("TEMP", "temp"), ("TMP", "temp"), ("LOCALAPPDATA", "local"), ("APPDATA", "appdata")]:
        location = workspace / name
        location.mkdir(exist_ok=True)
        environment[key] = str(location)
    environment["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
        f"--disable-background-networking --proxy-server=http://127.0.0.1:{port}"
    )
    return environment


class PortableBrowser(Browser):
    @classmethod
    def discover(cls, job, executable, profile):
        for pid in job.pids():
            if pid == job.process.pid:
                continue
            try:
                child = ChildProcess(pid)
            except OSError:
                continue
            try:
                if child.poll() is not None or pid not in job.pids():
                    continue
                image = ctypes.create_unicode_buffer(32768)
                size = wintypes.DWORD(len(image))
                if not job.api.process_image(child.handle, 0, image, ctypes.byref(size)):
                    continue
                if Path(image.value).resolve() != executable:
                    continue
                argv = command_args(child.handle)
                if (
                    len(argv) != 3
                    or argv[1] != "--data-dir"
                    or not Path(argv[0]).is_absolute()
                    or Path(argv[0]).resolve() != executable
                    or not Path(argv[2]).is_absolute()
                    or Path(argv[2]).resolve() != profile
                ):
                    raise SmokeFailure("The portable launcher did not pass the adjacent profile directory")
                browser = cls(job, child)
                if not browser.owned_process():
                    raise SmokeFailure("The portable browser process identity changed during discovery")
                child = None
                return browser
            finally:
                if child is not None:
                    child.close(child.handle)
        return None

    def __init__(self, job, child):
        self.job = job
        self.process = child
        self.native = Native()
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.get_pid = bind(kernel, "GetProcessId", wintypes.DWORD, wintypes.HANDLE)
        self.is_member = bind(kernel, "IsProcessInJob", wintypes.BOOL,
                              wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL))

    def owned_process(self):
        member = wintypes.BOOL()
        return (
            self.process.poll() is None
            and self.get_pid(self.process.handle) == self.process.pid
            and self.is_member(self.process.handle, self.job.handle, ctypes.byref(member))
            and bool(member.value)
        )

    def owns(self, hwnd):
        return self.owned_process() and self.native.pid(hwnd) == self.process.pid

    def close(self):
        self.process.close(self.process.handle)

    def welcome(self):
        available = []

        @self.native.enumerator
        def visit(hwnd, _):
            if self.owns(hwnd) and self.native.visible(hwnd):
                if self.job.api.class_name(hwnd) == "#32770" and self.job.api.title(hwnd) == "Astra setup":
                    available.append(hwnd)
            return True

        self.native.enum_windows(visit, 0)
        return next(iter(available), None)

    def wait_for(self, description, predicate, timeout):
        def poll():
            self.ensure_running()
            return predicate()
        result = wait_for(poll, timeout)
        if result is None:
            raise SmokeFailure(f"Timed out waiting for {description}")
        return result


def verify_profile(profile, url):
    browser_profile = profile / "profiles" / "Default"
    database = browser_profile / "session.sqlite3"
    if not (
        (profile / ".astra-data-v1").is_file()
        and (browser_profile / ".astra-profile-v1").is_file()
        and (browser_profile / "WebView2").is_dir()
        and database.is_file()
    ):
        raise SmokeFailure("The adjacent portable profile is missing its database or WebView2 directory")
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as connection:
        dirty = connection.execute("SELECT dirty FROM run_state WHERE id = 1").fetchone()
        settings = connection.execute("SELECT payload FROM session_rows WHERE kind = 0").fetchone()
        tabs = connection.execute("SELECT payload FROM session_rows WHERE kind = 4").fetchall()
    if dirty != (0,) or not settings or json.loads(settings[0]).get("first_run") is not False:
        raise SmokeFailure("Astra did not complete first-run setup and close the portable profile cleanly")
    if not any(json.loads(record)["url"] == url for (record,) in tabs):
        raise SmokeFailure("The loopback page was not saved in the portable profile")


def run(archive, timeout, report):
    with disposable_workspace() as workspace, loopback_fixture() as fixture, run_server() as proxy:
        folder = workspace / "Extracted Astra"
        folder.mkdir()
        extract(archive, folder)
        launcher = folder / LAUNCHER
        executable = folder / "astra.exe"
        profile = folder / "profile"
        source = Path(__file__).resolve().parents[1] / "packaging" / LAUNCHER
        if not launcher.is_file() or not executable.is_file() or profile.exists():
            raise SmokeFailure("The portable ZIP needs the launcher and astra.exe beside a fresh profile path")
        if launcher.read_bytes().splitlines() != source.read_bytes().splitlines():
            raise SmokeFailure("The ZIP's batch launcher differs from the project's portable launcher")
        if any(character in str(launcher) for character in '%!^&|<>\r\n'):
            raise SmokeFailure("The temporary path contains special characters for cmd.exe")
        report["exe_sha256"] = sha256(executable)
        report["launcher_sha256"] = sha256(launcher)
        cmd = Path(os.environ["SystemRoot"]) / "System32" / "cmd.exe"
        # CALL precedes the quoted script path, preserving spaces in both the
        # extraction directory and the batch file name through cmd /c parsing.
        argv = [str(cmd), "/d", "/v:off", "/c", "call", str(launcher)]
        environment = launcher_environment(workspace, proxy.server_port)
        with Job(Windows(), argv, environment) as job:
            browser = wait_for(lambda: PortableBrowser.discover(job, executable, profile), timeout)
            if browser is None:
                raise SmokeFailure("The batch launcher did not start the expected Astra executable")
            with closing(browser):
                report["astra_pid"] = browser.process.pid
                report["process_verified"] = True
                welcome = browser.wait_for("first-run welcome", browser.welcome, timeout)
                browser.post(welcome, TDM_CLICK_BUTTON, START_FRESH)
                frame = browser.wait_for(
                    "the first-run dialog to close and the frame to remain",
                    lambda: next(iter(browser.frames()), None) if not browser.welcome() else None,
                    timeout,
                )
                report["start_fresh"] = True
                url = fixture.url("one")
                browser.navigate(frame, url)
                browser.wait_for("the portable loopback page", lambda: fixture.beacons("one"), timeout)
                report["loopback_loaded"] = True
                browser.post(frame, WM_CLOSE)
                if browser.process.wait(timeout) != 0:
                    raise SmokeFailure("Astra returned an error during portable shutdown")
                report["clean_shutdown"] = True
        verify_profile(profile, url)
        if (workspace / "local" / "Astra").exists():
            raise SmokeFailure("The portable launcher also created a default Astra data directory")
        report["adjacent_profile"] = "profile/profiles/Default/session.sqlite3"
    report["disposable_directory_removed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zip", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("This test requires an interactive Windows desktop")
    if not args.zip.is_file() or args.timeout <= 0:
        parser.error("An existing portable ZIP and a positive timeout are required")
    args.out.mkdir(parents=True, exist_ok=True)
    archive = args.zip.resolve()
    report = {"archive": str(archive), "status": "failed"}
    try:
        report["zip_sha256"] = sha256(archive)
        run(archive, args.timeout, report)
        report["status"] = "passed"
    except (OSError, RuntimeError, ValueError, sqlite3.Error, BadZipFile, subprocess.TimeoutExpired) as error:
        report["reason"] = str(error)
    result = json.dumps(report, indent=2)
    (args.out / "portable-launcher-result.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
