"""Exercise Astra with portable NVDA on the opt-in Windows desktop job."""

from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from urllib.request import urlopen

from address_ops_live import StationProcess, job_exit_code, launch_desktop_job
from keyboard_nav import GuiThreadInfo, VK_F6, VK_HOME, VK_SPACE, VK_TAB
from smoke import (
    Browser, Smoke, SmokeFailure, VK_CONTROL, VK_RETURN, VK_SHIFT, bind, loopback_fixture, win_error,
)
from wheel_live import MouseInput


REPOSITORY = "FahadArfin/Astra-Browser"
WORKFLOW_REF = f"{REPOSITORY}/.github/workflows/windows-desktop.yml@refs/heads/main"
NVDA_VERSION = "2026.3.3"
# https://www.nvaccess.org/post/nvda-2026-3-3/
NVDA_DIGEST = "30825468ff67afa161c7be0ba28560faa5a93a16a99f7e374a0f966612aeeb8e"
NVDA_URL = f"https://download.nvaccess.org/releases/{NVDA_VERSION}/nvda_{NVDA_VERSION}.exe"
NVDA_CONFIG = """schemaVersion = 25
[general]
saveConfigurationOnExit = False
showWelcomeDialogAtStartup = False
preventDisplayTurningOff = False
[speech]
synth = silence
[mouse]
enableMouseTracking = False
[keyboard]
NVDAModifierKeys = 4
speakTypedCharacters = 0
[virtualBuffers]
autoSayAllOnPageLoad = False
[update]
autoCheck = False
startupNotification = False
askedAllowUsageStats = True
allowUsageStats = False
"""
SPEECH = re.compile(r"^Speaking (\[.*\])$", re.MULTILINE)
INPUT_KEYBOARD = 1
KEYEVENTF_EXTENDEDKEY = 1
KEYEVENTF_KEYUP = 2
VK_INSERT = 0x2D
WM_QUIT = 0x0012


def candidate():
    env = os.environ
    expected = {
        "ASTRA_DESKTOP_SCOPE": "screen-reader",
        "GITHUB_ACTIONS": "true",
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_JOB": "desktop",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": REPOSITORY,
        "GITHUB_WORKFLOW_REF": WORKFLOW_REF,
        "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "Windows",
        "RUNNER_ARCH": "X64",
        "ImageOS": "win22",
    }
    root = Path(__file__).resolve().parents[1]
    if (os.name != "nt" or ctypes.sizeof(ctypes.c_void_p) != 8
            or any(env.get(key) != value for key, value in expected.items())
            or not re.fullmatch(r"[1-9][0-9]{0,17}", env.get("GITHUB_RUN_ID", ""))
            or not re.fullmatch(r"[0-9a-f]{40}", env.get("GITHUB_SHA", ""))
            or env.get("GITHUB_WORKFLOW_SHA") != env["GITHUB_SHA"]
            or any(key in env for key in ("ASTRA_DIAGNOSTIC_DESKTOP", "ASTRA_ADDRESS_TEST_STATION",
                                          "ASTRA_ADDRESS_TEST_PROFILE"))
            or not env.get("GITHUB_WORKSPACE") or root != Path.cwd().resolve()
            or root != Path(env["GITHUB_WORKSPACE"]).resolve()):
        raise SystemExit("Screen-reader verification requires the opt-in GitHub-hosted Windows job")
    version = sys.getwindowsversion()
    if version.platform_version[2] != 20348 or version.product_type != 3:
        raise SystemExit("Screen-reader verification requires the Windows Server 2022 image")
    exe = root / "candidate/astra.exe"
    if not exe.is_file() or exe.resolve() != exe:
        raise SystemExit("Screen-reader verification requires the extracted exact candidate")
    with exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    if digest != env.get("ASTRA_BUILD_SHA256"):
        raise SystemExit("The candidate changed after artifact verification")
    return exe, digest


class KeyInput(ctypes.Structure):
    _fields_ = [("key", w.WORD), ("scan", w.WORD), ("flags", w.DWORD),
                ("time", w.DWORD), ("extra", ctypes.c_size_t)]


class InputData(ctypes.Union):
    _fields_ = [("key", KeyInput), ("mouse", MouseInput)]


class Input(ctypes.Structure):
    _fields_ = [("kind", w.DWORD), ("data", InputData)]


def key_event(key, flags=0):
    if key in (VK_HOME, VK_INSERT):
        flags |= KEYEVENTF_EXTENDEDKEY
    return Input(INPUT_KEYBOARD, InputData(key=KeyInput(key, 0, flags)))


class Keyboard:
    def __init__(self, smoke, frame, user):
        self.browser = smoke.browser
        self.frame = frame
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.activate = bind(user, "SetForegroundWindow", w.BOOL, w.HWND)
        self.gui_info = bind(user, "GetGUIThreadInfo", w.BOOL, w.DWORD, ctypes.POINTER(GuiThreadInfo))
        self.is_child = bind(user, "IsChild", w.BOOL, w.HWND, w.HWND)
        self.send = bind(user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(Input), ctypes.c_int)

    def focus(self):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not self.gui_info(0, ctypes.byref(info)):
            raise win_error("GetGUIThreadInfo")
        return info.focus if info.active == self.frame else None

    def key(self, key, *modifiers):
        self.browser.require_owned(self.frame)
        if self.foreground() != self.frame:
            raise SmokeFailure("Astra lost the foreground before a screen-reader keystroke")
        keys = (*modifiers, key)
        presses = [key_event(vk) for vk in keys]
        releases = [key_event(vk, KEYEVENTF_KEYUP) for vk in reversed(keys)]
        events = (Input * (len(presses) + len(releases)))(*presses, *releases)
        if self.send(len(events), events, ctypes.sizeof(Input)) != len(events):
            raise win_error("SendInput keyboard")


class FixtureBrowser(Browser):
    def __init__(self, smoke):
        self.native = smoke.native
        server = smoke.server
        env = {name: value for name, value in os.environ.items() if not name.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            "--disable-background-networking "
            f"--proxy-server=http://127.0.0.1:{server.server_port} --proxy-bypass-list=127.0.0.1"
        )
        command = [
            str(smoke.args.exe), "--data-dir", str(smoke.profile), "--no-first-run",
            "--size", "1280x800", "--no-restore", server.url("one"),
        ]
        self.process = StationProcess(command, env, None)

    def cleanup(self):
        try:
            super().cleanup()
        finally:
            # The frame can exit before WebView2 releases its profile files.
            self.process.job.close()


def read_log(path):
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        return ""


def prepare_nvda(directory, runtime, find_window):
    import winreg

    if find_window():
        raise SmokeFailure("The hosted desktop already has NVDA running")
    # Registered NVDA can notify Ease of Access via a per-user registry write.
    registry_key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Accessibility\ATs\nvda_nvda_v1"
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, registry_key, 0,
                           winreg.KEY_READ | winreg.KEY_WOW64_64KEY):
            raise SmokeFailure("The hosted desktop already has NVDA registered with Windows")
    except FileNotFoundError:
        pass
    launcher = runtime / "nvda-launcher.exe"
    with urlopen(NVDA_URL, timeout=30) as response, launcher.open("wb") as download:
        shutil.copyfileobj(response, download)
    with launcher.open("rb") as binary:
        if hashlib.file_digest(binary, "sha256").hexdigest() != NVDA_DIGEST:
            raise SmokeFailure("The NV Access launcher checksum did not match")

    portable = runtime / "nvda"
    config = directory / "nvda-config"
    config.mkdir()
    (config / "nvda.ini").write_text(NVDA_CONFIG, encoding="utf-8")
    env = {**os.environ, "TEMP": str(runtime), "TMP": str(runtime)}
    shared = ["--minimal", "--no-sr-flag", "--disable-addons", "--lang=en", "-c", str(config)]
    setup = [str(launcher), *shared, "--create-portable-silent", "--portable-path", str(portable),
             "-f", str(directory / "nvda-setup.log")]
    with launch_desktop_job(setup, env, None) as process:
        result = job_exit_code(process, 60000)
        if result != 0 or not (portable / "nvda.exe").is_file():
            raise SmokeFailure(f"Portable NVDA setup failed or timed out (exit {result})")
    log = directory / "nvda.log"
    command = [str(portable / "nvda.exe"), *shared, "-l", "12", "-f", str(log)]
    return command, env, log


@contextmanager
def nvda(command, env, find_window, report):
    if find_window():
        raise SmokeFailure("The hosted desktop already has NVDA running")
    with launch_desktop_job(command, env, None) as process:
        try:
            yield process
        finally:
            status = job_exit_code(process, 0)
            if status is None:
                # NVDA uses WM_QUIT on this window for its own --quit command.
                window = find_window()
                if window and process.post_owned(window, WM_QUIT):
                    status = job_exit_code(process, 4000)
            # The job context terminates any remaining owned processes.
            report["nvda_exit_code_before_job_close"] = status


def start_fixture(smoke, report):
    # Establish WebView2 and verify its first load before NVDA adds concurrent
    # accessibility queries to Astra's startup window messages.
    smoke.browser = FixtureBrowser(smoke)
    try:
        frame, = smoke.wait("one Astra window", lambda: smoke.window_count(1))
        smoke.page(frame, "one", previous_beacons=0)
        return frame
    finally:
        with smoke.server.lock:
            report["startup_fixture"] = {
                "document_requests": smoke.server.documents["one"],
                "ready_callbacks": smoke.server.ready["one"],
            }


def exercise(smoke, frame, process, log, user, report):
    evidence = report["speech"]

    def initialized():
        if job_exit_code(process, 0) is not None:
            raise SmokeFailure("Portable NVDA exited during startup")
        transcript = read_log(log)
        return ("NVDA initialized" in transcript and f"Starting NVDA version {NVDA_VERSION}" in transcript
                and "Loaded synthDriver silence" in transcript)

    smoke.wait(f"NVDA {NVDA_VERSION} to initialize", initialized)
    report["nvda_initialized"] = True
    keyboard = Keyboard(smoke, frame, user)
    if keyboard.foreground() != frame:
        keyboard.activate(frame)
    smoke.wait("Astra to own foreground input", lambda: keyboard.foreground() == frame)
    address = smoke.browser.address(frame)

    def matching_speech(mark, words):
        if job_exit_code(process, 0) is not None:
            raise SmokeFailure("NVDA exited before the screen-reader checks completed")
        required = tuple(repr(word).casefold() for word in words)
        return next((line for line in SPEECH.findall(read_log(log)[mark:])
                     if all(word in line.casefold() for word in required)), None)

    def speech_since(mark, label, *words):
        evidence[label] = smoke.wait(f"NVDA to announce {' / '.join(words)} after {label}",
                                     lambda: matching_speech(mark, words))

    def announce(label, key, *modifiers, words):
        mark = len(read_log(log))
        keyboard.key(key, *modifiers)
        speech_since(mark, label, *words)

    announce("address_edit", ord("L"), VK_CONTROL, words=("Address and search bar", "edit"))
    smoke.wait("keyboard focus in the native address edit", lambda: keyboard.focus() == address)
    announce("site_information", VK_TAB, VK_SHIFT, words=("Site information", "button"))
    announce("return_to_address", VK_TAB, words=("Address and search bar", "edit"))
    announce("first_painted_tab", VK_F6, words=("Astra Fixture One", "tab"))

    announce("new_tab_address", ord("T"), VK_CONTROL, words=("Address and search bar", "edit"))
    smoke.blank_tab(frame)
    smoke.navigate(frame, "two")
    keyboard.key(ord("L"), VK_CONTROL)
    smoke.wait("address focus in the second tab", lambda: keyboard.focus() == address)
    announce("second_painted_tab", VK_F6, words=("Astra Fixture Two", "tab"))
    announce("focus_first_without_switching", VK_HOME, words=("Astra Fixture One", "tab"))
    if not smoke.has_page(frame, "two"):
        raise SmokeFailure("Moving tab focus unexpectedly changed the selected document")

    keyboard.key(VK_SPACE)
    smoke.page(frame, "one")
    if keyboard.focus() != frame:
        raise SmokeFailure("Selecting a focused tab moved keyboard focus out of the tab strip")
    # Extended Insert+Tab asks NVDA itself to report its current focus object.
    announce("focus_after_tab_activation", VK_TAB, VK_INSERT,
             words=("Astra Fixture One", "tab", "focused", "selected"))
    report["retained_tab_focus"] = True

    def document_has_focus():
        focused = keyboard.focus()
        return focused and focused != address and keyboard.is_child(frame, focused)

    mark = len(read_log(log))
    keyboard.key(VK_F6)
    smoke.wait("keyboard focus to enter the selected WebView", document_has_focus)
    # Some WebView2 versions report the first focusable target at entry.
    link = ("Open fixture two", "link")
    deadline = time.monotonic() + 0.75
    while time.monotonic() < deadline and not matching_speech(mark, link):
        time.sleep(0.05)
    if not matching_speech(mark, link):
        keyboard.key(VK_TAB)
    speech_since(mark, "webview_link", *link)
    if not document_has_focus() or not smoke.has_page(frame, "one"):
        raise SmokeFailure("Enter requires Fixture One to be selected with focus inside its WebView")
    before = smoke.server.beacons("two")
    keyboard.key(VK_RETURN)
    smoke.page(frame, "two", before)
    if job_exit_code(process, 0) is not None:
        raise SmokeFailure("NVDA exited before Enter navigation completed")
    report["link_navigation"] = True


def main():
    exe, digest = candidate()
    output = Path("out/desktop/screen-reader").resolve()
    output.mkdir(parents=True, exist_ok=False)
    user = ctypes.WinDLL("user32.dll", use_last_error=True)
    find_window = bind(user, "FindWindowW", w.HWND, w.LPCWSTR, w.LPCWSTR)

    def find_nvda_window():
        return find_window("wxWindowClassNR", "NVDA")

    report = {
        "sha256": digest, "commit": os.environ["GITHUB_SHA"], "scope": "hosted-nvda",
        "nvda_version": NVDA_VERSION, "nvda_launcher_sha256": NVDA_DIGEST,
        "status": "failed", "speech": {},
    }
    runtime_path = None
    functional_failure = None
    try:
        # Windows can keep NVDA's accessibility proxy DLL mapped after the reader
        # exits. Confine those binaries to the disposable VM's temporary storage.
        with (
            tempfile.TemporaryDirectory(prefix="astra-nvda-") as directory,
            tempfile.TemporaryDirectory(prefix="astra-nvda-runtime-", ignore_cleanup_errors=True) as runtime,
            loopback_fixture() as server,
        ):
            temp = Path(directory).resolve()
            runtime_path = Path(runtime).resolve()
            smoke = Smoke(SimpleNamespace(exe=exe, out=temp, timeout=12), temp / "astra-profile", server)
            try:
                command, env, log = prepare_nvda(temp, runtime_path, find_nvda_window)
                frame = start_fixture(smoke, report)
                with nvda(command, env, find_nvda_window, report) as process:
                    try:
                        exercise(smoke, frame, process, log, user, report)
                    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
                        functional_failure = error
                        raise
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
                if functional_failure is None:
                    functional_failure = error
                raise
            finally:
                # Stop the reader before closing Astra so it releases WebView2
                # accessibility objects before deleting the disposable profile.
                if smoke.browser:
                    smoke.browser.cleanup()
        report["status"] = "passed"
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        report["failure"] = str(functional_failure if functional_failure is not None else error)
        if functional_failure is not None and error is not functional_failure:
            report["cleanup_failure"] = str(error)
    finally:
        if runtime_path is not None:
            report["nvda_runtime_removed"] = not runtime_path.exists()
        (output / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(report), flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
