"""Check a verified portable ZIP's profile migration on Windows, offline."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZipFile


HELPER = "copy-portable-profile.ps1"
PACKAGE_MEMBERS = (HELPER, "Launch Astra Portable.cmd", "astra.exe")
LOCK = "profiles/Default/session.lock"
IMPORT = "profiles/.import-abandoned"
PAYLOAD = "profiles/Default/WebView2/fixture.bin"


def snapshot(root):
    tree = {}

    def visit(path):
        info = path.lstat()
        if info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError(f"Unexpected redirect in the synthetic profile: {path}")
        relative = path.relative_to(root).as_posix()
        if stat.S_ISDIR(info.st_mode):
            tree[relative] = None
            for child in path.iterdir():
                visit(child)
        elif stat.S_ISREG(info.st_mode):
            tree[relative] = path.read_bytes()
        else:
            raise ValueError(f"Unexpected synthetic profile entry: {path}")

    visit(root)
    return tree


def stage_package(archive, package, expected_hash):
    reviewed_helper = Path(__file__).resolve().parents[1] / "packaging" / HELPER
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != expected_hash:
            raise ValueError("The ZIP SHA-256 differs from the reviewed checksum")
        stream.seek(0)
        with ZipFile(stream) as bundle:
            members = [entry.orig_filename.casefold() for entry in bundle.infolist()]
            for name in PACKAGE_MEMBERS:
                if members.count(name.casefold()) != 1:
                    raise ValueError(f"The ZIP is missing a unique root {name}")
                with bundle.open(name) as source, (package / name).open("xb") as target:
                    shutil.copyfileobj(source, target)
    packaged = (package / HELPER).read_bytes().replace(b"\r\n", b"\n")
    reviewed = reviewed_helper.read_bytes().replace(b"\r\n", b"\n")
    if packaged != reviewed:
        raise ValueError("The ZIP helper differs from the reviewed source")


def check(archive, expected_hash, pwsh):
    temp_root = Path(tempfile.gettempdir()).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="astra-portable-upgrade-", dir=temp_root) as temporary:
        workspace = Path(temporary)
        if workspace.parent != temp_root or workspace.resolve(strict=True) != workspace:
            raise ValueError("The disposable workspace resolves outside the temporary directory")
        package = workspace / "New Astra"
        package.mkdir()
        stage_package(archive, package, expected_hash)
        source = workspace / "Old Astra" / "profile"
        destination = package / "profile"
        for name, content in {
            ".astra-data-v1": b"",
            "profiles/Default/.astra-profile-v1": b"",
            LOCK: b"closed synthetic session",
            PAYLOAD: b"\x00default WebView2 fixture\xff",
            "profiles/Work/.astra-profile-v1": b"",
            "profiles/Work/WebView2/fixture.bin": b"work WebView2 fixture",
            f"{IMPORT}/discard.txt": b"abandoned synthetic import",
        }.items():
            file = source / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(content)
        original = snapshot(source)
        expected = {
            name: content for name, content in original.items()
            if name not in (LOCK, IMPORT) and not name.startswith(IMPORT + "/")
        }

        environment = dict(os.environ, POWERSHELL_TELEMETRY_OPTOUT="1", POWERSHELL_UPDATECHECK="Off")
        for variable, folder in (("LOCALAPPDATA", "Local"), ("APPDATA", "Roaming"), ("TEMP", "Temp"), ("TMP", "Temp")):
            path = workspace / folder
            path.mkdir(exist_ok=True)
            environment[variable] = str(path)
        command = [
            pwsh, "-NoLogo", "-NoProfile", "-NonInteractive", "-File", str(package / HELPER),
            "-SourceProfile", str(source),
        ]
        options = dict(cwd=package, env=environment, capture_output=True, encoding="utf-8",
                       errors="replace", timeout=30)
        result = subprocess.run(command, **options)
        if result.returncode:
            raise ValueError(f"The packaged migration failed: {result.stderr.strip()}")
        if snapshot(destination) != expected or snapshot(source) != original:
            raise ValueError("The migrated profile differs from the expected copy or the source changed")

        (destination / PAYLOAD).write_bytes(b"new destination data")
        expected[PAYLOAD] = b"new destination data"
        result = subprocess.run(command, **options)
        if not result.returncode or "The destination profile already exists" not in result.stderr:
            raise ValueError("The packaged migration did not reject the existing destination")
        if snapshot(destination) != expected or snapshot(source) != original:
            raise ValueError("The overwrite attempt changed the source or destination")
        if any(package.glob(".astra-profile-copy-*")):
            raise ValueError("The packaged migration left a staging directory")

    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != expected_hash:
            raise ValueError("The original ZIP changed during the check")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True, help="verified Astra portable release ZIP")
    parser.add_argument("--sha256", required=True, help="ZIP SHA-256 from the reviewed distribution checksum")
    args = parser.parse_args()
    if os.name != "nt" or not (pwsh := shutil.which("pwsh.exe")):
        parser.error("This check requires Windows and PowerShell 7.3 or later")
    version = re.fullmatch(r"Astra-Browser-(\d+\.\d+\.\d+)-win-x64-portable\.zip", args.archive.name)
    if not version or not re.fullmatch(r"[0-9a-fA-F]{64}", args.sha256):
        parser.error("An Astra portable release ZIP name and a 64-digit SHA-256 are required")
    digest = args.sha256.lower()
    report = {"version": version[1], "zip_sha256": digest, "status": "failed"}
    try:
        check(args.archive.resolve(strict=True), digest, pwsh)
    except (OSError, BadZipFile, KeyError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        report["reason"] = str(error)
    else:
        report.update(status="passed", source_preserved=True, destination_verified=True,
                      overwrite_rejected=True, archive_preserved=True)
    print(json.dumps(report, indent=2))
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
