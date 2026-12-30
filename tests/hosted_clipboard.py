"""Fail-closed admission for clipboard fixtures on the hosted Windows VM."""

import ctypes
from ctypes import wintypes as w
import hashlib
import os
from pathlib import Path
import re
import subprocess

from smoke import SmokeFailure, bind, win_error


HOSTED_CLIPBOARD = "github-hosted-vm"
REPOSITORY = "FahadArfin/Astra-Browser"
WORKFLOW = f"{REPOSITORY}/.github/workflows/windows-desktop.yml@refs/heads/main"
EXPECTED_RUNNER = {
    "GITHUB_ACTIONS": "true",
    "GITHUB_EVENT_NAME": "workflow_dispatch",
    "GITHUB_REPOSITORY": REPOSITORY,
    "GITHUB_REF": "refs/heads/main",
    "GITHUB_WORKFLOW_REF": WORKFLOW,
    "GITHUB_JOB": "desktop",
    "RUNNER_ENVIRONMENT": "github-hosted",
    "RUNNER_OS": "Windows",
    "RUNNER_ARCH": "X64",
}
WINDOWS_RUNNERS = {
    "clipboard": (("win22",), "20348", "2022"),
    "rich-clipboard": (("win22",), "20348", "2022"),
    # The hosted windows-2025 label can resolve to either image.
    "ime": (("win25", "win25-vs2026"), "26100", "2025"),
}


def valid_runner_context(env, *, scope="clipboard"):
    runner = WINDOWS_RUNNERS.get(scope)
    commit = env.get("GITHUB_SHA", "")
    return (
        runner is not None
        and env.get("ImageOS") in runner[0]
        and all(env.get(key) == value for key, value in EXPECTED_RUNNER.items())
        and env.get("ASTRA_DESKTOP_SCOPE") == scope
        and re.fullmatch(r"[1-9][0-9]{0,17}", env.get("GITHUB_RUN_ID", "")) is not None
        and re.fullmatch(r"[0-9a-f]{40}", commit) is not None
        and env.get("GITHUB_WORKFLOW_SHA") == commit
        and re.fullmatch(r"[0-9a-f]{64}", env.get("ASTRA_BUILD_SHA256", "")) is not None
    )


def require_hosted_candidate(candidate, *, scope="clipboard"):
    if os.name != "nt" or ctypes.sizeof(w.HANDLE) != 8 or not valid_runner_context(os.environ, scope=scope):
        raise SmokeFailure(f"Hosted {scope} requires the public Windows desktop workflow on main")
    _, build, server_version = WINDOWS_RUNNERS[scope]
    workspace = Path(os.environ.get("GITHUB_WORKSPACE", "")).resolve(strict=True)
    if workspace != Path(__file__).resolve().parents[1] or candidate != workspace / "candidate" / "astra.exe":
        raise SmokeFailure(f"Hosted {scope} requires the exact workflow candidate")
    with candidate.open("rb") as executable:
        if hashlib.file_digest(executable, "sha256").hexdigest() != os.environ["ASTRA_BUILD_SHA256"]:
            raise SmokeFailure(f"The hosted {scope} candidate changed after download")

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    system_dir = bind(kernel, "GetSystemDirectoryW", w.UINT, w.LPWSTR, w.UINT)
    path = ctypes.create_unicode_buffer(260)
    if not 0 < system_dir(path, len(path)) < len(path):
        raise win_error("GetSystemDirectoryW")
    powershell = Path(path.value) / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    # Confirm the physical runtime context independently of process environment variables.
    probe = r"""
$ErrorActionPreference = 'Stop'
$machine = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if ($machine.Manufacturer -cne 'Microsoft Corporation' -or $machine.Model -cne 'Virtual Machine' -or
    $machine.PartOfDomain -or $os.BuildNumber -cne 'ASTRA_RUNNER_BUILD' -or $os.ProductType -ne 3 -or
    $identity.Name -ine "$($machine.Name)\runneradmin") { exit 1 }
""".replace("ASTRA_RUNNER_BUILD", build)
    result = subprocess.run(
        [str(powershell), "-NoProfile", "-NonInteractive", "-Command", probe],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        timeout=10, check=False,
    )
    if result.returncode != 0:
        raise SmokeFailure(
            f"Hosted {scope} requires the dedicated unjoined Windows Server {server_version} VM account"
        )
    return powershell
