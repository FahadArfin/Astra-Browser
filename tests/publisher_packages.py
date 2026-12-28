"""Stage selected publisher release ZIPs for manual Astra extension testing."""

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo


DEFAULT_ROOT = Path(os.environ.get("LOCALAPPDATA", tempfile.gettempdir())) / "AstraTests" / "PublisherPackages"
MAX_ZIP_BYTES = 64 * 1024 * 1024
MAX_FILE_BYTES = 32 * 1024 * 1024
MAX_EXTRACTED_BYTES = 128 * 1024 * 1024
MAX_MANIFEST_BYTES = 1024 * 1024
MAX_MEMBERS = 12000
CHUNK_BYTES = 64 * 1024
RESERVED_NAMES = {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"} | {
    f"{prefix}{number}" for prefix in ("COM", "LPT") for number in "123456789¹²³"
}


@dataclass(frozen=True)
class Package:
    repo: str
    tag: str
    asset: str
    sha256: str
    version: str
    require_release_digest: bool = True

    @property
    def release(self) -> str:
        return f"https://github.com/{self.repo}/releases/tag/{self.tag}"


PACKAGES = {
    "ublock-origin-lite": Package(
        "uBlockOrigin/uBOL-home", "2026.1223.54", "uBOLite_2026.1223.54.chromium.zip",
        "23786d6edc047dbb0705bfa23b1abaea564e0569baa8868599f858c35450ebb5", "2026.1223.54",
    ),
    "bitwarden": Package(
        "bitwarden/clients", "browser-v2026.11.2", "oss-dist-chrome-2026.11.2.zip",
        "cc2b928a0eb132266b60f495a672e3f3e46b5900b0033ce13546beb49004c28d", "2026.11.2",
    ),
    "sponsorblock": Package(
        "ajayyy/SponsorBlock", "6.1.7", "ChromeExtension.zip",
        "7c8e3dc8b5e560b480ae8efdf28f4f1101fce0cc32434562a336a89e4962eda3", "6.1.7",
    ),
    "return-youtube-dislike": Package(
        "Anarios/return-youtube-dislike", "v4.1.7", "return-youtube-dislike-chrome-4.1.7.zip",
        "c63456be2c4c543b8ba85189aca95aeeedb56ef32326ec2eaf483374022d86db", "4.1.7",
    ),
    "frankerfacez": Package(
        "FrankerFaceZ/Extension", "chrome-stable/4.83.2.21", "frankerfacez-extension-4.83.2.21.zip",
        "3255722d3f7f045db6f681349eb9a82cdd1ac9fd8b8fd258da77ac581adf4b8a", "4.83.2.21",
    ),
    "dark-reader": Package(
        "darkreader/darkreader", "v4.9.138", "darkreader-chrome-mv3.zip",
        "78670b6509aa75776e21d85d9587cb8e9c77450df98dc17d46f05e4c2ed1ab19", "4.9.138",
    ),
    # This historical publisher release has no digest in GitHub's asset metadata.
    # The download must still match the SHA-256 pinned from the publisher ZIP.
    "7tv": Package(
        "SevenTV/Extension", "v3.1.6", "7tv-webextension-mv3.zip",
        "a117dd42f3aa5b1ca65347f900b3e585f93f01ce8a7617294706c628279cad71", "3.1.6",
        require_release_digest=False,
    ),
    "reddit-enhancement-suite": Package(
        "honestbleeps/Reddit-Enhancement-Suite", "v5.26.3", "chrome.zip",
        "9c41dabc5388124d99645e9b3b0b23f4bf885f837ab0249aba0e6b330f49d6d4", "5.26.3",
    ),
}


def gh(*args: str, timeout: int) -> bytes:
    env = {**os.environ, "GH_PROMPT_DISABLED": "1"}
    process = subprocess.run(["gh", *args], capture_output=True, timeout=timeout, env=env)
    if process.returncode:
        # Error output can include temporary signed download URLs.
        raise ValueError(f"GitHub CLI {args[0]} {args[1]} failed with exit code {process.returncode}")
    return process.stdout


def verify_release(package: Package) -> int:
    release = json.loads(gh(
        "api", "--hostname", "github.com", f"repos/{package.repo}/releases/tags/{package.tag}",
        timeout=30,
    ))
    if release.get("tag_name") != package.tag or release.get("draft") or release.get("prerelease"):
        raise ValueError("tag does not identify the selected stable release")
    matches = [asset for asset in release["assets"] if asset["name"] == package.asset]
    if len(matches) != 1:
        raise ValueError("selected release asset is missing or ambiguous")
    asset = matches[0]
    expected_url = f"https://github.com/{package.repo}/releases/download/{package.tag}/{package.asset}"
    if asset.get("browser_download_url") != expected_url or asset.get("state") != "uploaded":
        raise ValueError("selected asset does not match the publisher release URL")
    digest = asset.get("digest")
    if digest is None:
        if package.require_release_digest:
            raise ValueError("published SHA-256 is absent")
    elif digest != f"sha256:{package.sha256}":
        raise ValueError("published SHA-256 differs from the pinned digest")
    size = asset.get("size")
    if type(size) is not int or not 0 < size <= MAX_ZIP_BYTES:
        raise ValueError("published ZIP size exceeds the staging limits")
    return size


def member_parts(member: ZipInfo) -> tuple[str, ...]:
    name = member.orig_filename
    parts = tuple(name.removesuffix("/").split("/"))
    if len(parts) > 32 or len(name) > 500:
        raise ValueError("ZIP member path exceeds the staging limits")
    for part in parts:
        if (
            not part or part in (".", "..") or part.endswith((" ", "."))
            or len(part.encode("utf-16-le")) > 510
            or any(ord(char) < 32 or char in '\\:*?"<>|' for char in part)
            or part.split(".", 1)[0].rstrip().upper() in RESERVED_NAMES
        ):
            raise ValueError(f"unsafe ZIP member path {name!r}")
    return parts


def inspect_zip(archive: ZipFile) -> tuple[list[tuple[ZipInfo, tuple[str, ...]]], tuple[str, ...]]:
    members = archive.infolist()
    if not 0 < len(members) <= MAX_MEMBERS:
        raise ValueError("ZIP member count exceeds the staging limits")
    total_size = 0
    paths = {}
    entries = []
    seen_entries = set()
    for member in members:
        parts = member_parts(member)
        is_dir = member.is_dir()
        mode = stat.S_IFMT(member.external_attr >> 16)
        if mode not in (0, stat.S_IFDIR if is_dir else stat.S_IFREG) or member.external_attr & 0x400:
            raise ValueError(f"unsupported ZIP member type for {member.filename!r}")
        if member.flag_bits & 1 or member.compress_type not in (ZIP_STORED, ZIP_DEFLATED):
            raise ValueError(f"unsupported ZIP member encoding for {member.filename!r}")
        total_size += member.file_size
        if member.file_size > MAX_FILE_BYTES or total_size > MAX_EXTRACTED_BYTES or (is_dir and member.file_size):
            raise ValueError("ZIP member sizes exceed the staging limits")
        for depth in range(1, len(parts) + 1):
            prefix = parts[:depth]
            key = tuple(part.casefold() for part in prefix)
            path = (prefix, is_dir or depth < len(parts))
            if paths.setdefault(key, path) != path:
                raise ValueError(f"colliding ZIP member path {member.filename!r}")
        if parts in seen_entries:
            raise ValueError(f"duplicate ZIP member path {member.filename!r}")
        seen_entries.add(parts)
        entries.append((member, parts))

    root_manifest = ("manifest.json",)
    if paths.get(root_manifest) == (root_manifest, False):
        return entries, ()
    wrappers = [
        parts[:-1] for member, parts in entries
        if len(parts) == 2 and parts[-1] == "manifest.json" and not member.is_dir()
    ]
    if len(wrappers) != 1 or any(parts[:1] != wrappers[0] for _, parts in entries):
        raise ValueError("ZIP must contain a root manifest or a single wrapped extension folder")
    return entries, wrappers[0]


def unpack(archive_path: Path, folder: Path, package: Package) -> dict:
    with ZipFile(archive_path) as archive:
        entries, prefix = inspect_zip(archive)
        manifest_entry = archive.getinfo("/".join((*prefix, "manifest.json")))
        if manifest_entry.file_size > MAX_MANIFEST_BYTES:
            raise ValueError("manifest.json exceeds the staging limit")
        manifest = json.loads(archive.read(manifest_entry))
        if not isinstance(manifest, dict) or manifest.get("manifest_version") != 3:
            raise ValueError("manifest.json must describe a Manifest V3 extension")
        if manifest.get("version") != package.version:
            raise ValueError(f"manifest version differs from the expected version {package.version}")

        folder.mkdir()
        for member, parts in entries:
            target = folder.joinpath(*parts[len(prefix):])
            if member.is_dir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(member) as source, target.open("xb") as output:
                remaining = member.file_size
                while chunk := source.read(CHUNK_BYTES):
                    remaining -= len(chunk)
                    if remaining < 0:
                        raise ValueError("ZIP member exceeds its declared size")
                    output.write(chunk)
                if remaining:
                    raise ValueError("ZIP member is shorter than its declared size")
    return manifest


def package_record(slug: str, package: Package, root: Path) -> dict:
    return {
        "package": slug,
        "tag": package.tag,
        "release": package.release,
        "archive": str(root / slug / package.asset),
        "folder": str(root / slug / "folder"),
        "sha256": package.sha256,
        "version": package.version,
    }


def stage(slug: str, package: Package, root: Path) -> dict:
    destination = root / slug
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"staging directory already exists at {destination}")
    size = verify_release(package)
    destination.mkdir()
    try:
        with tempfile.TemporaryDirectory(prefix=".stage-", dir=destination) as temp:
            work = Path(temp).resolve(strict=True)
            if work.parent != destination:
                raise ValueError("temporary package path resolves outside the staging directory")
            gh("release", "download", package.tag, "--repo", f"github.com/{package.repo}",
               "--pattern", package.asset, "--dir", str(work), timeout=180)
            archive = work / package.asset
            if archive.stat().st_size != size:
                raise ValueError("downloaded ZIP size differs from release metadata")
            with archive.open("rb") as source:
                if hashlib.file_digest(source, "sha256").hexdigest() != package.sha256:
                    raise ValueError("downloaded ZIP SHA-256 differs from the pinned digest")
            manifest = unpack(archive, work / "folder", package)
            archive.rename(destination / package.asset)
            try:
                (work / "folder").rename(destination / "folder")
            except OSError:
                (destination / package.asset).unlink()
                raise
    except (OSError, ValueError, RuntimeError, KeyError, BadZipFile, subprocess.SubprocessError):
        try:
            destination.rmdir()
        except OSError:
            pass
        raise

    action = manifest.get("action")
    return {
        **package_record(slug, package, root),
        "manifest_version": manifest["manifest_version"],
        "options_ui": manifest.get("options_ui"),
        "options_page": manifest.get("options_page"),
        "action_popup": action.get("default_popup") if isinstance(action, dict) else None,
        "side_panel": manifest.get("side_panel"),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("packages", nargs="*", metavar="PACKAGE", help="one or more package slugs")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--list", action="store_true", help="show package pins without fetching")
    selection.add_argument("--all", action="store_true", help="stage every pinned package")
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="Local directory for publisher packages")
    args = parser.parse_args()
    root = args.root.absolute()
    if args.packages and (args.all or args.list):
        parser.error("use package slugs, --all, or --list by itself")
    if args.list:
        for slug, package in PACKAGES.items():
            print(json.dumps(package_record(slug, package, root)))
        return 0
    if not args.packages and not args.all:
        parser.error("pass a package slug or --all to fetch, or use --list to see the available packages")
    for slug in args.packages:
        if slug not in PACKAGES:
            parser.error(f"unknown package {slug!r}. Use --list to see available packages")

    try:
        if os.name != "nt" or root.drive.startswith("\\\\") or ".." in root.parts:
            raise ValueError("choose an absolute local Windows staging directory")
        if root.resolve() != root:
            raise ValueError("the staging root must not traverse a link or junction")
        root.mkdir(parents=True, exist_ok=True)
        if root.resolve(strict=True) != root:
            raise ValueError("the staging root resolves outside its designated location")
    except (OSError, ValueError) as error:
        print(str(error), file=sys.stderr)
        return 1

    failed = False
    for slug in PACKAGES if args.all else dict.fromkeys(args.packages):
        try:
            print(json.dumps(stage(slug, PACKAGES[slug], root)), flush=True)
        except (OSError, ValueError, RuntimeError, KeyError, BadZipFile, subprocess.SubprocessError) as error:
            print(f"{slug}: {error}", file=sys.stderr, flush=True)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
