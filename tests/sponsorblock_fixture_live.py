"""Exercise Astra's SponsorBlock seek script against generated loopback media.

This loads the source script into an owned WebView2 test page and checks its
effect on a real media element in a watch document or a lightweight iframe.
The native frame dispatcher, panel, consent, service response, timer and
publisher extension are outside this fixture's coverage.
"""

import argparse
import hashlib
import json
from pathlib import Path
from queue import Empty
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

import playback
from isolated_desktop import run_on_desktop


HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT / "benchmarks"))
import runner  # noqa: E402


STEPS = (
    ("loopback_guard", "page_changed", 0, None),
    ("video_id_guard", "page_changed", 0, None),
    ("stale_document_guard", "page_changed", 0, None),
    ("segment_start", "jumped", 5, None),
    ("selected_end", "jumped", 7, None),
    ("manual_undo", "restored", 5, None),
    ("skip_current", "jumped", 8, 1),
    ("skip_undo", "restored", 5, None),
    ("paused_auto_guard", "unavailable", 5, None),
    ("automatic_skip", "jumped", 10, 3),
    ("automatic_undo", "restored", None, None),
)


def check_result(sample, route):
    if sample.get("status") != "passed" or sample.get("route") != route:
        raise RuntimeError("The loopback playback fixture reported a failure")
    if (sample.get("ready") != {"duration": 16, "width": 320, "height": 180}
            or sample.get("observed_playing") is not True or not 10.15 <= sample["continued"] < 16):
        raise RuntimeError("The fixture did not verify genuine playback and continued progress")
    observations = sample["observations"]
    steps = STEPS
    if route == "lightweight":
        steps = (("frame_scope_guard", "page_changed", 0, None), *steps)
    if len(observations) != len(steps):
        raise RuntimeError("The fixture did not complete the seek and guard sequence")
    for row, (name, result, target, index) in zip(observations, steps, strict=True):
        if (row["name"], row["result"], row["row"]) != (name, result, index):
            raise RuntimeError(f"Unexpected seek outcome for {name}")
        seeking = result in ("jumped", "restored")
        if row["events"] != (["seeking", "seeked"] if seeking else []):
            raise RuntimeError(f"Unexpected trusted playback events for {name}")
        if target is None:
            target = observations[-2]["before"]
        if abs(row["destination"] - target) > 0.075:
            raise RuntimeError(f"Unexpected media position for {name}")


def run(desktop, exe, ffmpeg, report, route):
    script = (ROOT / "crates/app/src/segments/seek.js").read_bytes()
    page = (HERE / "fixtures/sponsorblock_seek.html").read_bytes()
    if (page.count(b"__SEEK_SOURCE__") != 2 or page.count(b"__PLAYER_ROUTE__") != 1
            or b"</script" in script.lower()):
        raise RuntimeError("Could not embed the production source safely in the loopback fixture")
    report["seek_script_sha256"] = hashlib.sha256(script).hexdigest()
    page = page.replace(b"__SEEK_SOURCE__", script).replace(b"__PLAYER_ROUTE__", route.encode("ascii"))

    candidate = runner.Browser("Astra", exe, runner.browser_version(exe))
    report["astra_version"] = candidate.version
    runner.verify_profile_policy(candidate)
    with TemporaryDirectory(prefix="astra-sponsorblock-clip-") as folder:
        clip, report["fixture"] = playback.generate(ffmpeg, 180, Path(folder), "autoplay")
        profile = runner.disposable_profile()
        try:
            with playback.fixture(clip, "autoplay", document=page) as (url, events):
                argv, env = runner.browser_command(candidate, profile, [url], "fresh")
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                    f"--disable-background-networking --proxy-server=http://127.0.0.1:{urlsplit(url).port} "
                    "--proxy-bypass-list=127.0.0.1"
                )
                with runner.Job(runner.Windows(), argv, env, desktop=desktop):
                    try:
                        sample = events.get(timeout=25)
                    except Empty as error:
                        raise RuntimeError("Timed out waiting for the owned WebView2 fixture") from error
                    report["playback"] = sample
                    check_result(sample, route)
        finally:
            report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError("The disposable Astra profile could not be removed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--lightweight", action="store_true", help="run the media in a real loopback iframe")
    args = parser.parse_args()
    route = "lightweight" if args.lightweight else "watch"
    exe = args.exe.resolve()
    if (sys.platform != "win32" or exe.name.lower() != "astra.exe" or not exe.is_file()
            or args.ffmpeg is None or not args.ffmpeg.is_file()):
        parser.error("Use Windows, an Astra executable, and FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "astra_sha256": playback.digest(exe),
        "started_utc": runner.timestamp(),
        "route": route,
        "scope": "production seek.js with a synthetic player URL and loopback HTML video in Astra WebView2",
    }
    try:
        run_on_desktop(lambda desktop: run(desktop, exe, args.ffmpeg.resolve(), report, route))
    except (OSError, RuntimeError, subprocess.SubprocessError, KeyError, TypeError, ValueError) as error:
        report.update(status="failed", error_type=type(error).__name__)
        if type(error) is RuntimeError:
            report["reason"] = str(error)
    else:
        report["status"] = "passed"
    (args.out / "sponsorblock-fixture.json").write_text(
        json.dumps(report, indent=2, allow_nan=False) + "\n", encoding="utf-8",
    )
    print(report["status"])
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
