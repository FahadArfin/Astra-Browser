"""Check Windows accessibility preferences on the opt-in disposable Actions VM."""

import ctypes
from ctypes import wintypes as w
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


REPOSITORY = "FahadArfin/Astra-Browser"
WORKFLOW_REF = f"{REPOSITORY}/.github/workflows/windows-desktop.yml@refs/heads/main"
SPI_GETHIGHCONTRAST = 0x0042
SPI_SETHIGHCONTRAST = 0x0043
SPI_GETCLIENTAREAANIMATION = 0x1042
SPI_SETCLIENTAREAANIMATION = 0x1043
HCF_HIGHCONTRASTON = 0x0001
HCF_AVAILABLE = 0x0002
HCF_HOTKEYAVAILABLE = 0x0040
HCF_OPTION_NOTHEMECHANGE = 0x1000
SPIF_SENDCHANGE = 0x0002
CONTRAST_CAPTURES = {
    "system_before", "light_regular", "dark_regular", "light_compact", "dark_compact", "system_compact",
}


class Unavailable(RuntimeError):
    pass


def hosted(environment):
    expected = {
        "ASTRA_DESKTOP_SCOPE": "display",
        "GITHUB_ACTIONS": "true",
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": REPOSITORY,
        "GITHUB_WORKFLOW_REF": WORKFLOW_REF,
        "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "Windows",
        "RUNNER_ARCH": "X64",
        "ImageOS": "win22",
    }
    return (
        all(environment.get(key) == value for key, value in expected.items())
        and re.fullmatch(r"[1-9][0-9]{0,17}", environment.get("GITHUB_RUN_ID", "")) is not None
        and re.fullmatch(r"[0-9a-f]{40}", environment.get("GITHUB_SHA", "")) is not None
        and environment.get("GITHUB_WORKFLOW_SHA") == environment.get("GITHUB_SHA")
        and re.fullmatch(r"[0-9a-f]{64}", environment.get("ASTRA_BUILD_SHA256", "")) is not None
        and bool(environment.get("GITHUB_WORKSPACE"))
        and not any(key in environment for key in (
            "ASTRA_DIAGNOSTIC_DESKTOP", "ASTRA_ADDRESS_TEST_STATION", "ASTRA_ADDRESS_TEST_PROFILE",
        ))
    )


class HighContrast(ctypes.Structure):
    _fields_ = [("size", w.UINT), ("flags", w.DWORD), ("scheme", ctypes.c_void_p)]


@dataclass(frozen=True)
class Contrast:
    flags: int
    scheme: str | None

    @property
    def enabled(self):
        return bool(self.flags & HCF_HIGHCONTRASTON)


class Preferences:
    def __init__(self):
        from smoke import bind

        user = ctypes.WinDLL("user32", use_last_error=True)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        session = w.DWORD()
        process_session = bind(kernel, "ProcessIdToSessionId", w.BOOL, w.DWORD, ctypes.POINTER(w.DWORD))
        if not process_session(os.getpid(), ctypes.byref(session)) or not session.value:
            raise Unavailable("The desktop job has no interactive Windows session")
        open_input_desktop = bind(user, "OpenInputDesktop", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        close_desktop = bind(user, "CloseDesktop", w.BOOL, w.HANDLE)
        desktop = open_input_desktop(0, False, 0x0001)  # DESKTOP_READOBJECTS
        if not desktop or not close_desktop(desktop):
            raise Unavailable("The desktop job cannot read its interactive desktop")
        self.query = bind(user, "SystemParametersInfoW", w.BOOL, w.UINT, w.UINT, w.LPVOID, w.UINT)

    def spi(self, name, action, size, value, flags=0):
        ctypes.set_last_error(0)
        if not self.query(action, size, value, flags):
            raise Unavailable(f"{name} failed with Windows error {ctypes.get_last_error()}")

    def contrast(self):
        info = HighContrast(size=ctypes.sizeof(HighContrast))
        self.spi("SPI_GETHIGHCONTRAST", SPI_GETHIGHCONTRAST, info.size, ctypes.byref(info))
        # Copy the system-owned scheme as in the Microsoft WinForms Win32 interop.
        return Contrast(info.flags, ctypes.wstring_at(info.scheme) if info.scheme else None)

    def animation(self):
        value = w.BOOL()
        self.spi("SPI_GETCLIENTAREAANIMATION", SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(value))
        return bool(value.value)

    def set_contrast(self, state):
        if not state.scheme:
            raise Unavailable("Windows supplied no named high-contrast scheme")
        scheme = ctypes.create_unicode_buffer(state.scheme)
        info = HighContrast(size=ctypes.sizeof(HighContrast),
                            flags=state.flags & ~(HCF_HOTKEYAVAILABLE | HCF_OPTION_NOTHEMECHANGE),
                            scheme=ctypes.cast(scheme, ctypes.c_void_p))
        self.spi("SPI_SETHIGHCONTRAST", SPI_SETHIGHCONTRAST, info.size, ctypes.byref(info), SPIF_SENDCHANGE)

    def set_animation(self, enabled):
        # The getter takes a BOOL pointer. The setter takes the BOOL value in pvParam.
        self.spi("SPI_SETCLIENTAREAANIMATION", SPI_SETCLIENTAREAANIMATION, 0,
                 ctypes.c_void_p(int(enabled)), SPIF_SENDCHANGE)


def restore_if_changed(read, write, saved):
    try:
        current = read()
    except Unavailable:
        current = object()
    if current != saved:
        write(saved)


def verify_preference_case(settings, contrast_on, probe, result):
    saved_contrast = settings.contrast()
    saved_animation = settings.animation()
    try:
        if saved_contrast.enabled != contrast_on:
            if not saved_contrast.flags & HCF_AVAILABLE or not saved_contrast.scheme:
                raise Unavailable("The runner exposes no available, named contrast scheme to restore")
            desired = saved_contrast.flags ^ HCF_HIGHCONTRASTON
            settings.set_contrast(Contrast(desired, saved_contrast.scheme))
        if not contrast_on and settings.animation():
            settings.set_animation(False)
        current = settings.contrast(), settings.animation()
        if current[0].enabled != contrast_on or not contrast_on and current[1]:
            raise Unavailable("Windows readback did not confirm the requested accessibility preferences")
        result["native_before_probe"] = {"high_contrast": current[0].enabled, "animation_effects": current[1]}
        probe()
        if (settings.contrast(), settings.animation()) != current:
            raise RuntimeError("The Windows preferences changed during the probe")
    finally:
        # Theme changes can alter the animation preference, so restore it after the theme.
        try:
            try:
                restore_if_changed(settings.contrast, settings.set_contrast, saved_contrast)
            finally:
                restore_if_changed(settings.animation, settings.set_animation, saved_animation)
            if (settings.contrast(), settings.animation()) != (saved_contrast, saved_animation):
                raise RuntimeError("Windows did not restore the original accessibility preferences")
        except Exception as error:
            result["restored"] = False
            raise RuntimeError(f"Restoring Windows accessibility preferences failed: {error}") from error
        result["restored"] = True


def matches_case(case, report, digest):
    if report["status"] != "passed" or report["sha256"] != digest:
        return False
    if case == "appearance_contrast":
        captures = report["captures"]
        return (
            report["require_high_contrast"] is True
            and report["windows_appearance"]["contrast"] is True
            and report["contrast_address_hint"]["status"] == "verified"
            and set(captures) == CONTRAST_CAPTURES
            and all(capture["contrast_selected_tab"]["passed"] is True for capture in captures.values())
        )
    if case == "web_motion_reduced":
        from web_motion_live import verify_observation

        expected = {"animation_effects": False, "high_contrast": False}
        rows = report["page_observations"]
        if report["mode"] != "reduced" or report["require_reduced"] is not True or len(rows) != 1:
            return False
        verify_observation(rows[0], reduced=True)
        return all(report[key] == expected for key in (
            "preference_before", "preference_before_navigation",
            "preference_after_observation", "preference_after_exit",
        ))
    if case != "reduced_motion_live":
        return False
    expected = {"animation_effects": False, "high_contrast": False}
    return all(report[key] == expected for key in (
        "preference_before", "preference_after_startup", "preference_after",
    )) and any(
        attempt.get("status") == "verified"
        and [row["direction"] for row in attempt["transitions"]] == ["focus", "blur"] * 2
        for attempt in report["attempts"]
    )


def run_candidate(exe, digest, out, case):
    command = [sys.executable, "-B", "tests/isolated_checks.py", "--exe", str(exe),
               "--out", str(out), "--seconds", "55", case]
    process = subprocess.run(command, timeout=65, check=False)
    report = json.loads((out / case / "results.json").read_text(encoding="utf-8"))
    print(json.dumps({case: report}), flush=True)
    if process.returncode or not matches_case(case, report, digest):
        raise RuntimeError(f"{case} did not produce complete evidence for the exact candidate")


def main():
    if os.name != "nt" or not hosted(os.environ):
        raise SystemExit("Display verification requires the opt-in GitHub-hosted Windows job")
    version = sys.getwindowsversion()
    if version.platform_version[2] != 20348 or version.product_type != 3:
        raise SystemExit("Display verification requires the Windows Server 2022 image")
    root = Path(__file__).resolve().parents[1]
    if root != Path.cwd().resolve() or root != Path(os.environ["GITHUB_WORKSPACE"]).resolve(strict=True):
        raise SystemExit("Run display verification from the trusted Actions checkout")
    exe = root / "candidate/astra.exe"
    if exe.resolve(strict=True) != exe or not exe.is_file():
        raise SystemExit("Display verification requires the extracted exact candidate")
    with exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    if digest != os.environ["ASTRA_BUILD_SHA256"]:
        raise SystemExit("The candidate changed after artifact verification")

    out = root / "out/desktop/display"
    out.mkdir(parents=True, exist_ok=False)
    results = {}
    evidence = {"sha256": digest, "commit": os.environ["GITHUB_SHA"], "cases": results}
    try:
        settings = Preferences()
        for case, contrast_on in (
            ("appearance_contrast", True), ("reduced_motion_live", False), ("web_motion_reduced", False),
        ):
            record = results[case] = {"status": "failed"}

            def probe():
                run_candidate(exe, digest, out / case, case)

            try:
                verify_preference_case(settings, contrast_on, probe, record)
            except Unavailable as error:
                record.update(status="unavailable", reason=str(error))
            except (OSError, RuntimeError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as error:
                record["reason"] = str(error)
                if record.get("restored") is False:
                    break
            else:
                record["status"] = "passed"
    except Unavailable as error:
        evidence["unavailable"] = str(error)
    finally:
        (out / "results.json").write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(evidence), flush=True)
    return int(len(results) != 3 or any(record["status"] != "passed" for record in results.values()))


if __name__ == "__main__":
    sys.exit(main())
