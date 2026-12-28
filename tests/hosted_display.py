"""Check Windows accessibility preferences on the opt-in disposable Actions VM."""

import ctypes
from ctypes import wintypes as w
from configparser import ConfigParser, Error as ConfigError
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

if os.name == "nt":
    import winreg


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
THEMES_KEY = r"Software\Microsoft\Windows\CurrentVersion\Themes"
CONTRAST_KEY = r"Control Panel\Accessibility\HighContrast"
CONTRAST_SCHEME_VALUES = (
    "Flags", "High Contrast Scheme", "Previous High Contrast Scheme MUI Value", "Previous High Contrast Scheme MUI Ptr",
)
PALETTE = {
    "window_rgb": (5, "Window"), "window_text_rgb": (8, "WindowText"),
    "highlight_rgb": (13, "Hilight"), "highlight_text_rgb": (14, "HilightText"),
}
# The eight system color roles documented for current Windows contrast themes.
ACCESSIBILITY_PALETTE = {
    **PALETTE, "button_rgb": (15, "ButtonFace"), "button_text_rgb": (18, "ButtonText"),
    "disabled_text_rgb": (17, "GrayText"), "link_rgb": (26, "HotTrackingColor"),
}


class Unavailable(RuntimeError):
    pass


def hosted(environment, *, scope="display"):
    expected = {
        "ASTRA_DESKTOP_SCOPE": scope,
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
        self.get_color = bind(user, "GetSysColor", w.DWORD, ctypes.c_int)
        self.set_colors = bind(user, "SetSysColors", w.BOOL, ctypes.c_int,
                               ctypes.POINTER(ctypes.c_int), ctypes.POINTER(w.DWORD))

    def spi(self, name, action, size, value, flags=0):
        ctypes.set_last_error(0)
        if not self.query(action, size, value, flags):
            raise Unavailable(f"{name} failed with Windows error {ctypes.get_last_error()}")

    def contrast(self):
        info = HighContrast(size=ctypes.sizeof(HighContrast))
        self.spi("SPI_GETHIGHCONTRAST", SPI_GETHIGHCONTRAST, info.size, ctypes.byref(info))
        # Copy the system-owned scheme as in the Microsoft WinForms Win32 interop.
        scheme = ctypes.wstring_at(info.scheme) if info.scheme else ""
        return Contrast(info.flags, scheme or None)

    def animation(self):
        value = w.BOOL()
        self.spi("SPI_GETCLIENTAREAANIMATION", SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(value))
        return bool(value.value)

    def palette(self, roles=PALETTE):
        palette = {}
        for role, (index, _) in roles.items():
            color = self.get_color(index)
            palette[role] = [(color >> shift) & 255 for shift in (0, 8, 16)]
        return palette

    def set_palette(self, palette):
        size = len(palette)
        indices = (ctypes.c_int * size)(*(ACCESSIBILITY_PALETTE[role][0] for role in palette))
        colors = (w.DWORD * size)(*(red | green << 8 | blue << 16 for red, green, blue in palette.values()))
        ctypes.set_last_error(0)
        if not self.set_colors(size, indices, colors):
            raise Unavailable(f"SetSysColors failed with Windows error {ctypes.get_last_error()}")

    def set_contrast(self, state):
        # An empty buffer is the original default when the fresh account has no scheme.
        scheme = ctypes.create_unicode_buffer(state.scheme or "")
        # Preserve the captured flags when round-tripping the session setting.
        info = HighContrast(size=ctypes.sizeof(HighContrast),
                            flags=state.flags & ~HCF_OPTION_NOTHEMECHANGE,
                            scheme=ctypes.cast(scheme, ctypes.c_void_p))
        self.spi("SPI_SETHIGHCONTRAST", SPI_SETHIGHCONTRAST, info.size, ctypes.byref(info), SPIF_SENDCHANGE)

    def set_animation(self, enabled):
        # The getter takes a BOOL pointer. The setter takes the BOOL value in pvParam.
        self.spi("SPI_SETCLIENTAREAANIMATION", SPI_SETCLIENTAREAANIMATION, 0,
                 ctypes.c_void_p(int(enabled)), SPIF_SENDCHANGE)


def registered_theme():
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, THEMES_KEY) as key:
        value, kind = winreg.QueryValueEx(key, "CurrentTheme")
    if kind not in (winreg.REG_SZ, winreg.REG_EXPAND_SZ):
        raise Unavailable("Windows did not provide a valid active theme path")
    return Path(os.path.expandvars(value))


def contrast_theme_settings(theme):
    config = ConfigParser(interpolation=None)
    try:
        contents = theme.read_bytes()
        encoding = "utf-16" if contents.startswith((b"\xff\xfe", b"\xfe\xff")) else "mbcs"
        config.read_string(contents.decode(encoding))
        if config.getint("VisualStyles", "HighContrast") <= 0:
            raise ValueError("the visual style does not enable contrast")
        colors = config[r"Control Panel\Colors"]
        palette = {role: [int(channel) for channel in colors[name].split()]
                   for role, (_, name) in ACCESSIBILITY_PALETTE.items()}
        if any(len(rgb) != 3 or any(not 0 <= channel <= 255 for channel in rgb) for rgb in palette.values()):
            raise ValueError("the theme contains an invalid RGB color")
        name = config["Theme"]["DisplayName"].strip()
        if name.startswith("@"):
            from smoke import bind

            shell = ctypes.WinDLL("shlwapi", use_last_error=True)
            load = bind(shell, "SHLoadIndirectString", w.LONG, w.LPCWSTR, w.LPWSTR, w.UINT, w.LPVOID)
            resolved = ctypes.create_unicode_buffer(256)
            if load(os.path.expandvars(name), resolved, len(resolved), None) != 0:
                raise ValueError("Windows could not resolve the installed theme's display name")
            name = resolved.value.strip()
        if not name:
            raise ValueError("the installed theme has no display name")
    except (OSError, ConfigError, KeyError, ValueError) as error:
        raise Unavailable(f"Cannot load the installed Windows contrast palette: {error}") from error
    return name, palette


def saved_contrast_schemes(key):
    values = {}
    for name in CONTRAST_SCHEME_VALUES:
        try:
            values[name] = winreg.QueryValueEx(key, name)
        except FileNotFoundError:
            values[name] = None
    return values


def restore_contrast_schemes(key, saved):
    current = saved_contrast_schemes(key)
    for name, value in saved.items():
        if current[name] == value:
            continue
        if value is None:
            winreg.DeleteValue(key, name)
        else:
            data, kind = value
            winreg.SetValueEx(key, name, 0, kind, data)


def apply_theme(windows, theme):
    # Use the Windows .theme association's own handler and wait for that
    # process. No external theme tool or synthetic app preference is involved.
    system = windows / "System32"
    command = [str(system / "rundll32.exe"), f"{system / 'themecpl.dll'},OpenThemeAction", str(theme)]
    subprocess.run(command, timeout=10, check=True, creationflags=subprocess.CREATE_NO_WINDOW)


def wait_for_appearance(read, expected, description):
    deadline = time.monotonic() + 8
    settled = 0
    observed = None
    while time.monotonic() < deadline:
        observed = read()
        settled = settled + 1 if observed == expected else 0
        if settled == 3:
            return
        time.sleep(0.15)
    raise Unavailable(f"Windows did not settle on {description}: {observed!r}")


def restored_contrast_matches(original, current, installed_scheme):
    if current == original:
        return True
    if original.enabled or current.enabled:
        return False

    # HCF_HOTKEYAVAILABLE is a read-only capability. On the disposable server
    # session it can disappear after SPI_SETHIGHCONTRAST. The writable hotkey
    # bits and the stored Flags registry value must still be restored.
    same_flags = current.flags in (original.flags, original.flags & ~HCF_HOTKEYAVAILABLE)
    # Toggling contrast can resolve an unnamed session default to the installed
    # scheme. The callers independently require the persisted scheme to match.
    same_scheme = current.scheme == original.scheme or (
        original.scheme is None and current.scheme == installed_scheme
    )
    return same_flags and same_scheme


def verify_contrast_theme(settings, probe, result):
    # A fresh runner can expose no default scheme. Keep that preference intact
    # and use the installed theme's colors for the temporary native palette.
    windows = Path(os.environ["SystemRoot"]).resolve(strict=True)
    resources = windows / "Resources"
    app_themes = (Path(os.environ["LOCALAPPDATA"]) / "Microsoft/Windows/Themes").resolve()
    original = registered_theme().resolve(strict=True)
    if (original.suffix.lower() != ".theme" or not original.is_file()
            or not (original.is_relative_to(resources) or original.is_relative_to(app_themes))):
        raise Unavailable("The active Windows theme cannot be safely reapplied")
    contrast_theme = resources / "Ease of Access Themes/hcblack.theme"
    if contrast_theme.resolve(strict=True) != contrast_theme:
        raise Unavailable("The installed Windows contrast theme does not resolve inside Windows")
    scheme, palette = contrast_theme_settings(contrast_theme)
    before = settings.contrast(), settings.palette(ACCESSIBILITY_PALETTE)
    before_animation = settings.animation()
    result["native_original"] = {"high_contrast": before[0].enabled, "flags": before[0].flags,
                                 "scheme": before[0].scheme, "palette": before[1],
                                 "animation_effects": before_animation}
    if before[0].enabled:
        raise Unavailable("Windows changed contrast preferences before the probe started")
    if palette == before[1]:
        raise Unavailable("The installed contrast theme must differ from the runner's original palette")

    def read_appearance():
        return settings.contrast().enabled, settings.palette(ACCESSIBILITY_PALETTE)

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, CONTRAST_KEY, 0, winreg.KEY_READ | winreg.KEY_SET_VALUE) as key:
        schemes = saved_contrast_schemes(key)
        result["activation"] = {"palette_name": scheme, "palette_source": contrast_theme.name,
                                "method": "SPI_SETHIGHCONTRAST", "update_user_profile": False}
        try:
            settings.set_contrast(Contrast(before[0].flags | HCF_HIGHCONTRASTON, before[0].scheme))
            wait_for_appearance(lambda: settings.contrast().enabled, True, "the native high contrast flag")
            if settings.palette(ACCESSIBILITY_PALETTE) != palette:
                # The desktop shell can leave colors at the baseline. Apply
                # the installed palette through the session's real Win32 colors.
                settings.set_palette(palette)
                result["activation"]["method"] += " and SetSysColors"
            wait_for_appearance(read_appearance, (True, palette), "the installed high contrast palette")
            active = settings.contrast(), settings.animation(), settings.palette(ACCESSIBILITY_PALETTE)
            if not active[0].enabled or active[2] != palette:
                raise Unavailable("Windows changed the high contrast palette before launching the probe")
            result["native_before_probe"] = {"high_contrast": True,
                                             "palette": {role: active[2][role] for role in PALETTE},
                                             "animation_effects": active[1]}
            probe()
            if (settings.contrast(), settings.animation(), settings.palette(ACCESSIBILITY_PALETTE)) != active:
                raise RuntimeError("The Windows high contrast theme changed during the probe")
        finally:
            result["restored"] = False
            try:
                try:
                    restore_if_changed(settings.contrast, settings.set_contrast, before[0])
                    if registered_theme().resolve(strict=True) != original:
                        apply_theme(windows, original)
                    wait_for_appearance(lambda: settings.contrast().enabled, False, "the original contrast flag")
                    if settings.palette(ACCESSIBILITY_PALETTE) != before[1]:
                        settings.set_palette(before[1])
                finally:
                    try:
                        restore_contrast_schemes(key, schemes)
                    finally:
                        restore_if_changed(settings.animation, settings.set_animation, before_animation)

                def read_restored():
                    contrast = settings.contrast()
                    appearance = {"high_contrast": contrast.enabled, "flags": contrast.flags,
                                  "scheme": contrast.scheme, "palette": settings.palette(ACCESSIBILITY_PALETTE),
                                  "animation_effects": settings.animation()}
                    result["native_after_restore"] = appearance
                    result["contrast_readback_exact"] = contrast == before[0]
                    result["theme_restored"] = registered_theme().resolve(strict=True) == original
                    result["registry_restored"] = saved_contrast_schemes(key) == schemes
                    appearance_restored = (
                        restored_contrast_matches(before[0], contrast, scheme)
                        and appearance["palette"] == before[1]
                        and appearance["animation_effects"] == before_animation
                    )
                    return appearance_restored, result["theme_restored"], result["registry_restored"]

                wait_for_appearance(read_restored, (True, True, True),
                                    "the original contrast settings, palette, animation, theme and registry")
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                raise RuntimeError(f"Restoring the original Windows theme failed: {error}") from error
            result["restored"] = True


def restore_if_changed(read, write, saved):
    try:
        current = read()
    except Unavailable:
        current = object()
    if current != saved:
        write(saved)


def verify_preference_case(settings, contrast_on, probe, result):
    saved_contrast = settings.contrast()
    if contrast_on and not saved_contrast.enabled and not (saved_contrast.scheme or "").strip():
        return verify_contrast_theme(settings, probe, result)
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
        if contrast_on:
            result["native_before_probe"]["palette"] = settings.palette()
        probe()
        if (settings.contrast(), settings.animation()) != current:
            raise RuntimeError("The Windows preferences changed during the probe")
        if contrast_on and settings.palette() != result["native_before_probe"]["palette"]:
            raise RuntimeError("The Windows contrast palette changed during the probe")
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
            and report["contrast_suggestions"]["status"] == "verified"
            and all(report["contrast_suggestions"][state]["passed"] is True for state in ("unselected", "selected"))
            and set(captures) == CONTRAST_CAPTURES
            and all(capture["contrast_selected_tab"]["passed"] is True for capture in captures.values())
        )
    if case == "web_motion_reduced":
        from web_motion_live import HOSTED_INPUT_DESKTOP, verify_observation
        from wheel_live import WEBVIEW_RENDER_CLASS

        expected = {"animation_effects": False, "high_contrast": False}
        rows = report["page_observations"]
        if (report["mode"] != "reduced" or report["require_reduced"] is not True or len(rows) != 1
                or report["desktop"] != HOSTED_INPUT_DESKTOP or report["stage"] != "complete"
                or report["webview_profile_policy_checked"] is not True
                or report["renderer_window_class"] != WEBVIEW_RENDER_CLASS
                or type(report["document_requests"]) is not int or report["document_requests"] < 1
                or type(report["observation_posts"]) is not int or report["observation_posts"] != 1
                or type(report["astra_exit"]) is not int or report["astra_exit"] != 0):
            return False
        verify_observation(rows[0], reduced=True)
        return all(report[key] == expected for key in (
            "preference_before", "preference_before_navigation",
            "preference_after_observation", "preference_after_exit",
        ))
    if case != "reduced_motion_live":
        return False
    from reduced_motion_live import immediate_change

    expected = {"animation_effects": False, "high_contrast": False}
    if any(report[key] != expected for key in ("preference_before", "preference_after_startup", "preference_after")):
        return False
    for attempt in report["attempts"]:
        rows = attempt["transitions"]
        if attempt.get("status") != "verified" or [row["direction"] for row in rows] != ["focus", "blur"] * 2:
            continue
        endpoints = [row["settled"] for row in rows]
        if endpoints[:2] == endpoints[2:] and all(
            row["baseline"] == endpoints[index - 1]
            and immediate_change(row["baseline"], row["settled"], row["samples"]) is None
            for index, row in enumerate(rows)
        ):
            return True
    return False


def run_candidate(exe, digest, out, case):
    if case == "web_motion_reduced":
        # WebView2 opened loopback documents on the Actions input desktop. A
        # separate, non-input desktop previously failed before the first HTTP request.
        command = [sys.executable, "-B", "tests/web_motion_live.py", "--exe", str(exe),
                   "--out", str(out / case), "--require-reduced", "--hosted-display"]
    else:
        command = [sys.executable, "-B", "tests/isolated_checks.py", "--exe", str(exe),
                   "--out", str(out), "--seconds", "55", case]
    process = subprocess.run(command, timeout=65, check=False)
    report = json.loads((out / case / "results.json").read_text(encoding="utf-8"))
    print(json.dumps({case: report}), flush=True)
    if process.returncode or not matches_case(case, report, digest):
        raise RuntimeError(f"{case} did not produce complete evidence for the exact candidate")
    return report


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
            ("reduced_motion_live", False), ("web_motion_reduced", False), ("appearance_contrast", True),
        ):
            record = results[case] = {"status": "failed"}

            def probe():
                report = run_candidate(exe, digest, out / case, case)
                if contrast_on:
                    expected = {"contrast": True, **record["native_before_probe"]["palette"]}
                    if report["windows_appearance"] != expected:
                        raise RuntimeError("The isolated Astra probe did not see the hosted Windows contrast palette")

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
