#!/usr/bin/env python3
"""Generate Astra's third-party notices from checksum-verified archives."""

import argparse
import hashlib
import io
import json
import os
import re
import sys
import tarfile
import tomllib
import urllib.request
import zipfile
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "THIRD_PARTY_NOTICES.txt"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
NOTICE_FILENAME = re.compile(
    r"^(?:copying|copyright|licen[cs]e|notice|patents|third[_ -]?party|unlicense)(?:$|[._ -])",
    re.IGNORECASE,
)

WEBVIEW2_VERSION = "1.0.3650.58"
WEBVIEW2_NUGET = (
    f"https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/{WEBVIEW2_VERSION}/"
    f"microsoft.web.webview2.{WEBVIEW2_VERSION}.nupkg"
)
WEBVIEW2_NUGET_HASH = "911a472128c82ac8baa0c486c23342cc9dd6e7dc50d754e676726642ca065c60"
NSIS_VERSION = "3.13"
NSIS_DOWNLOAD = (
    f"https://downloads.sourceforge.net/project/nsis/NSIS%203/{NSIS_VERSION}"
)
NSIS_ARCHIVE_HASH = "ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8"
APACHE_2_URL = "https://www.apache.org/licenses/LICENSE-2.0.txt"
APACHE_2_HASH = "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30"

RAGE_LICENSE_FILES = (
    ("LICENSE-APACHE", "3708458dee7f359ac6c9c5558023ed481be87e5372c43ebd7f2ca7ad23c12026"),
    ("LICENSE-MIT", "fe56c030c2d8c3404a37fe711cebb27ebea13d0aacf7e3524db4198335ad8cd1"),
)
UPSTREAM_LICENSES = {
    "age": (
        "str4d/rage",
        "7f29934dc58e058e7a588ac3a9a7e946198a73a7",
        RAGE_LICENSE_FILES,
    ),
    "age-core": (
        "str4d/rage",
        "17446612f865c705e44fe392d9d41dd102fed137",
        RAGE_LICENSE_FILES,
    ),
    "cookie-factory": (
        "rust-bakery/cookie-factory",
        "d36b805dbd7dd65f2df947235c5bcc573afe2c76",
        (("LICENSES/MIT.txt", "d09216dc1ea5f273997667935a8d6514d80f00b89fb6954ecc3a43e0a6e360de"),),
    ),
    "fluent-langneg": (
        "projectfluent/fluent-langneg-rs",
        "7fdc590466ea63ca2367ac10fb1b881fe561f1a8",
        (
            ("LICENSE-APACHE", "b40930bbcf80744c86c46a12bc9da056641d722716c378f5659b9e555ef833e1"),
            ("LICENSE-MIT", "016fcc02048817d628b04b140c54db290fd9d29a5e8a55b77871194e810716ac"),
        ),
    ),
    "intl_pluralrules": (
        "zbraniecki/pluralrules",
        "d0715d5b7cca72e228d6e6c4de154bd30dfdd06a",
        (
            ("intl_pluralrules/LICENSE-APACHE", "62c7a1e35f56406896d7aa7ca52d0cc0d272ac022b5d2796e7d6905db8a3636a"),
            ("intl_pluralrules/LICENSE-MIT", "23f18e03dc49df91622fe2a76176497404e46ced8a715d9d2b67a7446571cca3"),
        ),
    ),
    "rsqlite-vfs": (
        "Spxg/sqlite-wasm-rs",
        "3d8318430bacd7d6a1aafdf5b5e54fb0fee8d451",
        (("LICENSE", "e1c1975c3474cce31722836f101a40ffaf1cc784e4d2f38ce3e77b9712934e78"),),
    ),
    "webview2-com": (
        "wravery/webview2-rs",
        "b74dc5e2b394044bea5191052868ce7a106c202c",
        (("LICENSE", "0dcf41516e608bbcb6cdc5229feb7b86fe4a643b85e7df251133c93408fdac73"),),
    ),
    "webview2-com-macros": (
        "wravery/webview2-rs",
        "dffa41a8a46d3f5565eefbff2de57d38d399f158",
        (("LICENSE", "0dcf41516e608bbcb6cdc5229feb7b86fe4a643b85e7df251133c93408fdac73"),),
    ),
    "webview2-com-sys": (
        "wravery/webview2-rs",
        "b74dc5e2b394044bea5191052868ce7a106c202c",
        (("LICENSE", "0dcf41516e608bbcb6cdc5229feb7b86fe4a643b85e7df251133c93408fdac73"),),
    ),
}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def read_archive(cache, stem, checksum):
    for path in sorted(cache.glob(f"*/{stem}.crate")):
        contents = path.read_bytes()
        if sha256(contents) == checksum:
            return contents
    raise ValueError(
        f"No verified {stem}.crate in the Cargo cache. Run cargo fetch --locked."
    )


def vendor_file(cache, filename, url, checksum, fetch):
    path = cache / filename
    if path.is_file():
        contents = path.read_bytes()
        if sha256(contents) == checksum:
            return contents
    if not fetch:
        raise ValueError(f"Missing or invalid {filename}. Retry with --fetch-vendor.")

    with urllib.request.urlopen(url, timeout=40) as response:
        contents = response.read()
    if sha256(contents) != checksum:
        raise ValueError(f"The download for {filename} failed SHA-256 verification.")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(contents)
    return contents


def archive_file(archive, path):
    member = archive.extractfile(path)
    if member is None:
        raise ValueError(f"Expected a regular file in the crate: {path}")
    with member:
        return member.read()


def upstream_licenses(archive, stem, package, vendor_cache, fetch):
    repository, revision, files = UPSTREAM_LICENSES[package["name"]]
    metadata = json.loads(archive_file(archive, f"{stem}/.cargo_vcs_info.json"))
    if (
        metadata["git"]["sha1"] != revision
        or package.get("repository") != f"https://github.com/{repository}"
    ):
        raise ValueError(f"The pinned upstream license source for {stem} needs review.")
    for path, checksum in files:
        url = f"https://raw.githubusercontent.com/{repository}/{revision}/{path}"
        filename = f"{revision}-{path.replace('/', '_')}"
        yield path, url, vendor_file(vendor_cache, filename, url, checksum, fetch)


def reviewed_source(archive, stem, path, checksum):
    contents = archive_file(archive, f"{stem}/{path}")
    if sha256(contents) != checksum:
        raise ValueError(f"Review the license notice in {stem}/{path}.")
    return contents


def text_block(documents, contents):
    clean = (
        contents.decode("utf-8-sig")
        .replace("\r\n", "\n")
        .replace("\r", "\n")
        .rstrip("\n")
    )
    if not clean.strip():
        raise ValueError("Found an empty license or notice file.")
    return documents.setdefault(clean, f"Text {len(documents) + 1}")


def sqlite_notice(archive, stem):
    source = archive_file(archive, f"{stem}/sqlite3/sqlite3.c")
    version = re.search(rb"\bversion ([0-9.]+)\.  By combining", source[:2048])
    disclaimer = re.search(
        rb"\*\* The author disclaims copyright.*?\*\*    May you share freely[^\r\n]*",
        source[:4096],
        re.DOTALL,
    )
    if version is None or disclaimer is None:
        raise ValueError(f"Review the bundled SQLite source notice in {stem}.")
    return version[1].decode("ascii"), disclaimer[0]


def render(cargo_home, vendor_cache, fetch):
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))[
        "package"
    ]
    # WebRust2 Media is our first-party library, pinned in its own source
    # repository. Only this exact revision is exempt from registry notices.
    revision = "0898cdbd1c7b69cdece91b4e15f18b2769344299"
    first_party = {
        "name": "webrust2-media",
        "version": "0.2.0",
        "source": f"git+https://github.com/FahadArfin/WebRust2.git?rev={revision}#{revision}",
        "dependencies": ["url"],
    }
    if packages.count(first_party) != 1:
        raise ValueError("Review the pinned WebRust2 media source and its dependencies.")
    locked = sorted(
        (package for package in packages if "source" in package and package != first_party),
        key=lambda package: (package["name"], package["version"], package["source"]),
    )
    documents = {}
    inventory = []
    gaps = []
    sqlite = None
    loaders = {}
    cache = cargo_home / "registry" / "cache"

    for locked_package in locked:
        if locked_package["source"] != REGISTRY:
            raise ValueError(f"Review registry source {locked_package['source']}.")
        stem = f"{locked_package['name']}-{locked_package['version']}"
        checksum = locked_package["checksum"]
        with tarfile.open(
            fileobj=io.BytesIO(read_archive(cache, stem, checksum))
        ) as archive:
            package = tomllib.loads(
                archive_file(archive, f"{stem}/Cargo.toml").decode()
            )["package"]
            paths = {
                member.name.removeprefix(f"{stem}/")
                for member in archive.getmembers()
                if member.isfile()
                and member.name.startswith(f"{stem}/")
                and NOTICE_FILENAME.match(PurePosixPath(member.name).name)
            }
            # r-efi distributes the license texts in AUTHORS.
            if package["name"] == "r-efi":
                paths.add("AUTHORS")
            if "license-file" in package:
                paths.add(PurePosixPath(package["license-file"]).as_posix())

            inventory += [
                f"{package['name']} {package['version']}",
                f"  Declared license: {package.get('license', 'See license file or gap below')}",
                f"  Archive SHA-256: {checksum}",
            ]
            for path in sorted(paths):
                block = text_block(documents, archive_file(archive, f"{stem}/{path}"))
                inventory.append(f"  {path}: {block}")
            if not paths:
                if package["name"] in UPSTREAM_LICENSES:
                    for path, url, contents in upstream_licenses(
                        archive, stem, package, vendor_cache, fetch
                    ):
                        block = text_block(documents, contents)
                        inventory += [f"  Upstream {path}: {block}", f"  {url}"]
                elif stem == "bech32-0.9.1":
                    # The published crate retains the MIT text in the source header.
                    source = reviewed_source(
                        archive, stem, "src/lib.rs",
                        "8a4efd91229148ea1e86234c9513628910a7419a3c8a6500e8ce18149b8f3a85",
                    )
                    header = source.split(b"\n\n", 1)[0]
                    contents = b"\n".join(line[2:].lstrip(b" ") for line in header.splitlines())
                    block = text_block(documents, contents)
                    inventory.append(f"  MIT license in src/lib.rs: {block}")
                elif stem == "io_tee-0.1.1":
                    # The README grants an Apache-2.0 option without the full text.
                    readme = reviewed_source(
                        archive, stem, "README.md",
                        "0ba20a4b5d8188a85014c5f6d52b5407aec2077986c05f6ba686f9899b767b95",
                    )
                    grant = text_block(documents, b"## License\n" + readme.split(b"## License\n", 1)[1])
                    contents = vendor_file(
                        vendor_cache, "apache-LICENSE-2.0.txt", APACHE_2_URL, APACHE_2_HASH, fetch
                    )
                    block = text_block(documents, contents)
                    inventory += [
                        f"  License grant in README.md: {grant}",
                        f"  Apache-2.0 license selected for distribution: {block}",
                        f"  {APACHE_2_URL}",
                    ]
                else:
                    inventory.append(
                        "  No license or notice file was found in the crate."
                    )
                    gaps.append(stem)
            inventory.append("")

            if package["name"] == "libsqlite3-sys":
                sqlite = stem, *sqlite_notice(archive, stem)
            if package["name"] == "webview2-com-sys":
                changelog = archive_file(archive, f"{stem}/CHANGELOG.md")
                if (
                    f"update WebView2 SDK to {WEBVIEW2_VERSION}".encode()
                    not in changelog
                ):
                    raise ValueError(
                        f"Review the pinned Microsoft WebView2 SDK for {stem}."
                    )
                for arch in ("arm64", "x64", "x86"):
                    name = f"{arch}/WebView2LoaderStatic.lib"
                    loaders[name] = sha256(archive_file(archive, f"{stem}/{name}"))

    extras = []
    if sqlite:
        stem, version, contents = sqlite
        block = text_block(documents, contents)
        extras += [
            f"SQLite {version}",
            f"  Bundled C source: {stem}/sqlite3/sqlite3.c",
            f"  Source copyright disclaimer: {block}",
            "  SQLite's public domain dedication: https://www.sqlite.org/copyright.html",
            "",
        ]
    if loaders:
        nuget = vendor_file(
            vendor_cache,
            f"webview2-sdk-{WEBVIEW2_VERSION}.nupkg",
            WEBVIEW2_NUGET,
            WEBVIEW2_NUGET_HASH,
            fetch,
        )
        with zipfile.ZipFile(io.BytesIO(nuget)) as archive:
            for name, checksum in loaders.items():
                if sha256(archive.read(f"build/native/{name}")) != checksum:
                    raise ValueError(
                        f"Cargo and Microsoft WebView2 binaries differ for {name}."
                    )
            license_text = text_block(documents, archive.read("LICENSE.txt"))
            notice_text = text_block(documents, archive.read("NOTICE.txt"))
        extras += [
            f"Microsoft WebView2 SDK {WEBVIEW2_VERSION}",
            "  The MSVC build statically links the Microsoft WebView2 loader.",
            "  The bundled loader files match the Microsoft NuGet package:",
            *(f"    {checksum}  {name}" for name, checksum in loaders.items()),
            f"  Package LICENSE.txt: {license_text}",
            f"  Package NOTICE.txt: {notice_text}",
            f"  Package SHA-256: {WEBVIEW2_NUGET_HASH}",
            f"  {WEBVIEW2_NUGET}",
            "  The Microsoft Edge WebView2 Evergreen Runtime is installed separately.",
            "",
        ]

    extras += [
        f"WebRust2 Media {first_party['version']}",
        "  First-party library included in astra.exe.",
        f"  Source: https://github.com/FahadArfin/WebRust2/tree/{revision}/media",
        "  The optional WebRust2 MSE, stock Servo and Gecko components are installed separately.",
        "",
    ]

    nsis_filename = f"nsis-{NSIS_VERSION}.zip"
    nsis = vendor_file(
        ROOT / ".local" / "packaging",
        nsis_filename,
        f"{NSIS_DOWNLOAD}/{nsis_filename}",
        NSIS_ARCHIVE_HASH,
        fetch,
    )
    with zipfile.ZipFile(io.BytesIO(nsis)) as archive:
        block = text_block(documents, archive.read(f"nsis-{NSIS_VERSION}/COPYING"))
    extras += [
        f"Nullsoft Scriptable Install System {NSIS_VERSION} (default Setup compiler)",
        "  These notices apply to Setup built with the checksum-pinned default distribution.",
        "  Custom Setup builds supply compiler notices at the end of this file.",
        f"  Windows installer and compression module notices from COPYING: {block}",
        f"  Distribution SHA-256: {NSIS_ARCHIVE_HASH}",
        f"  {NSIS_DOWNLOAD}/{nsis_filename}",
        f"  {NSIS_DOWNLOAD}/nsis-{NSIS_VERSION}-src.tar.bz2",
        "",
    ]

    lines = [
        "Astra Browser Third-Party Notices",
        "================================",
        "",
        "Generated from Cargo.lock and checksum-verified upstream materials.",
        "To regenerate with Python 3.11 or newer:",
        "  cargo fetch --locked",
        "  python scripts/notices.py --fetch-vendor",
        "To verify against local archives: python scripts/notices.py --check",
        "",
        f"Cargo inventory ({len(locked)} registry packages)",
        f"Registry source: {REGISTRY}",
        "The lockfile includes alternate platforms and build dependencies.",
        "",
        *inventory,
        "Native components and installer",
        "-------------------------------",
        "",
        *extras,
    ]
    if gaps:
        lines += ["Missing license texts", "---------------------", "", *gaps, ""]
    lines += ["License and notice texts", "------------------------", ""]
    for text, label in documents.items():
        lines += [label, "=" * len(label), text, ""]
    return "\n".join(lines).encode("utf-8"), gaps


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--cargo-home",
        type=Path,
        default=os.getenv("CARGO_HOME", Path.home() / ".cargo"),
    )
    parser.add_argument(
        "--vendor-cache", type=Path, default=ROOT / ".local" / "notices"
    )
    parser.add_argument(
        "--fetch-vendor", action="store_true", help="Download missing pinned inputs."
    )
    parser.add_argument(
        "--check", action="store_true", help="Verify the notice without rewriting it."
    )
    args = parser.parse_args()

    try:
        notices, gaps = render(args.cargo_home, args.vendor_cache, args.fetch_vendor)
        if args.check:
            if (
                not OUTPUT.is_file()
                or OUTPUT.read_bytes().replace(b"\r\n", b"\n") != notices
            ):
                raise ValueError(
                    "THIRD_PARTY_NOTICES.txt is stale. Run scripts/notices.py to regenerate it."
                )
        else:
            OUTPUT.write_bytes(notices)
        if gaps:
            raise ValueError(f"Review the license-text gaps for {', '.join(gaps)}.")
    except (
        OSError,
        ValueError,
        KeyError,
        tarfile.TarError,
        zipfile.BadZipFile,
    ) as error:
        print(f"notices: {error}", file=sys.stderr)
        return 1
    print(
        f"{OUTPUT.name} {'verified' if args.check else 'generated'} ({len(notices):,} bytes)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
