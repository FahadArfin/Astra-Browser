"""Stage the Astra clipboard check for offline Windows Sandbox.

Use a reviewed Astra executable and the official Windows x64 embeddable
Python 3.11+ ZIP. Open the generated .wsb on a Windows 11 test host that
already has Windows Sandbox enabled. It runs the existing address probe and
writes its evidence into the bundle's initially empty reports directory.

    python -B tests/clipboard_sandbox.py --exe target/release/astra.exe \
        --python-zip C:/fixtures/python-3.13.11-embed-amd64.zip --out out/clipboard-sandbox
"""

import argparse
import hashlib
import json
from pathlib import Path, PureWindowsPath
import re
import shutil
from xml.etree import ElementTree
from zipfile import BadZipFile, ZipFile


ROOT = Path(__file__).resolve().parents[1]
GUEST_DESKTOP = r"C:\Users\WDAGUtilityAccount\Desktop"
GUEST_INPUTS = GUEST_DESKTOP + r"\AstraFixtureInput"
GUEST_REPORTS = GUEST_DESKTOP + r"\AstraFixtureReports"
FIXTURE_FILES = (
    "benchmarks/runner.py",
    "tests/address_ops_live.py",
    "tests/features.py",
    "tests/fixtures/smoke.html",
    "tests/hosted_clipboard.py",
    "tests/isolated_checks.py",
    "tests/isolated_desktop.py",
    "tests/keyboard_nav.py",
    "tests/performance_settings.py",
    "tests/smoke.py",
    "tests/wheel_live.py",
    "tests/wizard.py",
)


def copy_python(archive, destination):
    with ZipFile(archive) as package:
        members = package.infolist()
        names = {member.filename.lower() for member in members}
        if (len(names) != len(members) or len(members) > 100
                or sum(member.file_size for member in members) > 128 * 1024 * 1024
                or any(not re.fullmatch(r"[a-z0-9_][a-z0-9_.-]{0,127}", name)
                       or name.endswith(".") or PureWindowsPath(name).is_reserved() for name in names)):
            raise ValueError("Expected a flat, bounded Python embeddable archive")
        versions = [name[:-4] for name in names if re.fullmatch(r"python3\d{2}\.zip", name)]
        if len(versions) != 1 or int(versions[0][7:]) < 11:
            raise ValueError("Use the official embeddable package for Python 3.11 or newer")
        python = versions[0]
        if not {"python.exe", f"{python}.dll", f"{python}._pth"} <= names:
            raise ValueError("The Python embeddable archive is incomplete")
        destination.mkdir()
        for member in members:
            with package.open(member) as source, (destination / member.filename).open("xb") as output:
                shutil.copyfileobj(source, output)
        # Keep Python isolated from the guest's PATH, registry and site modules.
        (destination / f"{python}._pth").write_text(
            f"{python}.zip\n.\n../tests\n", encoding="ascii",
        )


def configure_sandbox(inputs, reports, path):
    root = ElementTree.Element("Configuration")
    for setting in ("vGPU", "Networking", "ClipboardRedirection", "AudioInput",
                    "VideoInput", "PrinterRedirection"):
        ElementTree.SubElement(root, setting).text = "Disable"
    ElementTree.SubElement(root, "ProtectedClient").text = "Enable"
    folders = ElementTree.SubElement(root, "MappedFolders")
    for host, guest, read_only in ((inputs, GUEST_INPUTS, "true"), (reports, GUEST_REPORTS, "false")):
        folder = ElementTree.SubElement(folders, "MappedFolder")
        ElementTree.SubElement(folder, "HostFolder").text = str(host)
        ElementTree.SubElement(folder, "SandboxFolder").text = guest
        ElementTree.SubElement(folder, "ReadOnly").text = read_only
    logon = ElementTree.SubElement(root, "LogonCommand")
    ElementTree.SubElement(logon, "Command").text = (
        rf"C:\Windows\System32\cmd.exe /d /c {GUEST_INPUTS}\run.cmd > {GUEST_REPORTS}\worker.log 2>&1"
    )
    ElementTree.indent(root)
    ElementTree.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)


def guest_command(mode):
    return rf'''@echo off
setlocal
if /i not "%USERNAME%"=="WDAGUtilityAccount" exit /b 31
set "fixture=%LOCALAPPDATA%\AstraClipboardFixture"
if exist "%fixture%\" exit /b 32
C:\Windows\System32\xcopy.exe "%~dp0*" "%fixture%\" /e /i /q /y
if errorlevel 1 exit /b 33
"%fixture%\python\python.exe" -B "%fixture%\tests\address_ops_live.py" --exe "%fixture%\astra.exe" --out "%fixture%\result"{mode}
set "result=%ERRORLEVEL%"
if exist "%fixture%\result\results.json" copy /y "%fixture%\result\results.json" "{GUEST_REPORTS}\results.json" >nul
echo Address probe exit code %result%
exit /b %result%
'''


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--python-zip", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--spellcheck-only", dest="mode", action="store_const", const=" --spellcheck-only")
    modes.add_argument("--paste-go-only", dest="mode", action="store_const", const=" --paste-go-only")
    parser.set_defaults(mode="")
    args = parser.parse_args()
    executable = args.exe.resolve()
    if not executable.is_file() or executable.name.lower() != "astra.exe":
        parser.error("Provide the reviewed Windows Astra executable")

    bundle = args.out.resolve()
    inputs, reports = bundle / "inputs", bundle / "reports"
    config = bundle / "AstraClipboard.wsb"
    try:
        bundle.mkdir(parents=True, exist_ok=False)
        inputs.mkdir()
        reports.mkdir()
        shutil.copyfile(executable, inputs / "astra.exe")
        for relative in FIXTURE_FILES:
            target = inputs / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, target)
        copy_python(args.python_zip, inputs / "python")
        (inputs / "run.cmd").write_text(guest_command(args.mode), encoding="ascii", newline="\r\n")
        evidence = {"astra_sha256": digest(inputs / "astra.exe"),
                    "python_archive_sha256": digest(args.python_zip)}
        (bundle / "inputs.json").write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")
        configure_sandbox(inputs, reports, config)
    except (BadZipFile, OSError, ValueError) as error:
        parser.exit(1, f"Could not stage the clipboard fixture: {error}\n")
    print(config)


if __name__ == "__main__":
    main()
