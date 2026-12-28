"""Verify that Astra's native Set volume command changes only the selected tab."""

import argparse
from base64 import b64encode
import ctypes
import hashlib
from io import BytesIO
import json
from pathlib import Path
import subprocess
import sys
import time
from urllib.parse import urlsplit
import wave

from media_controls import DIALOG_TEXT, MediaBrowser, VOLUME_TITLE
from performance_settings import START_FRESH, WM_COMMAND
from smoke import SmokeFailure, VK_CONTROL, WM_SETTEXT
from wizard import IDOK, disposable_workspace

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
from runner import Fixtures  # noqa: E402


TABS = (("first", "Astra Volume First", 0.81), ("second", "Astra Volume Second", 0.63))
PERCENT = 37
PAGE = """<!doctype html><meta charset="utf-8"><title>@TITLE@</title>
<audio id="player" muted controls preload="auto"></audio>
<script>
const player = document.getElementById('player');
const instance = crypto.randomUUID();
player.volume = @VOLUME@;
let lastVolume = player.volume;
let changes = 0;
player.addEventListener('volumechange', () => {
    if (player.volume !== lastVolume) {
        changes++;
        lastVolume = player.volume;
    }
});
player.src = 'data:audio/wav;base64,@SOURCE@';
setInterval(() => {
    if (player.readyState < HTMLMediaElement.HAVE_METADATA) return;
    fetch(location.pathname + '/event', {
        method: 'POST',
        body: JSON.stringify({type: 'loaded', instance, changes,
            volume: player.volume, muted: player.muted, paused: player.paused,
            duration: player.duration, visibility: document.visibilityState}),
    }).catch(() => {});
}, 250);
</script>
"""


def fixture_urls(fixtures):
    wav = BytesIO()
    with wave.open(wav, "wb") as audio:
        audio.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
        audio.writeframes(bytes(16000))  # One second of silent PCM, even if unmuted.
    source = b64encode(wav.getvalue()).decode("ascii")
    urls = {}
    for key, title, initial in TABS:
        route = f"/paired-volume/{key}"
        page = PAGE.replace("@TITLE@", title).replace("@VOLUME@", str(initial))
        with fixtures.lock:
            fixtures.routes[route] = page.replace("@SOURCE@", source).encode("utf-8")
        urls[key] = f"http://127.0.0.1:{fixtures.http.server_port}{route}"
    return urls


def sample(browser, frame, fixtures, url, title, after, *, changed=False):
    def observe():
        if title and browser.state(frame) != (f"{title} — Astra", url):
            return None
        latest = fixtures.matching([url], after).get(urlsplit(url).path)
        if latest is None:
            return None
        _, reading = latest
        if changed and not reading["changes"]:
            return None
        return reading

    return browser.wait(f"fresh media observation from {urlsplit(url).path}", observe)


def verify(reading, volume, changes, initial=None):
    if (
        reading["volume"] != volume
        or reading["changes"] != changes
        or reading["muted"] is not True
        or reading["paused"] is not True
        or reading["duration"] != 1
        or (initial is not None and reading["instance"] != initial["instance"])
    ):
        raise SmokeFailure(
            f"Expected volume {volume} after {changes} changes. Read {reading!r}"
        )


def run(exe, out, timeout, report):
    with disposable_workspace() as workspace, Fixtures() as fixtures:
        urls = fixture_urls(fixtures)
        browser = MediaBrowser(
            exe, workspace / "data", out, fixtures.http.server_port, timeout
        )
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.wait(
                "the owned Astra frame",
                lambda: next(
                    (frame for frame in browser.frames() if browser.address(frame)),
                    None,
                ),
            )
            before = report["before"] = {}
            for key, title, volume in TABS:
                if key == "second":
                    browser.key(frame, ord("T"), VK_CONTROL)
                    browser.wait(
                        "a blank second tab",
                        lambda: browser.state(frame) == ("New tab — Astra", ""),
                    )
                after = time.perf_counter()
                browser.navigate(frame, urls[key])
                before[key] = sample(browser, frame, fixtures, urls[key], title, after)
                verify(before[key], volume, 0)

            browser.open_media_controls(frame)
            browser.choose("Control media on a tab", TABS[0][1])
            browser.choose("Media controls", f"{VOLUME_TITLE}…")
            dialog = browser.dialog(VOLUME_TITLE)
            edit = browser.control(dialog, DIALOG_TEXT)
            if not browser.send(
                edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(str(PERCENT))
            ):
                raise SmokeFailure(f"The volume field rejected {PERCENT}")
            applied = time.perf_counter()
            browser.post(dialog, WM_COMMAND, IDOK)
            report["requested_percent"] = PERCENT
            report["target_in_background"] = sample(
                browser, frame, fixtures, urls["first"], None, applied, changed=True
            )
            verify(report["target_in_background"], PERCENT / 100, 1, before["first"])
            observed_at = time.perf_counter()
            report["after"] = {
                "first": report["target_in_background"],
                "second": sample(
                    browser, frame, fixtures, urls["second"], TABS[1][1], observed_at
                ),
            }
            verify(report["after"]["second"], TABS[1][2], 0, before["second"])
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument(
        "--out", type=Path, required=True, help="directory for results.json"
    )
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if (
        sys.platform != "win32"
        or not exe.is_file()
        or not 0 < args.timeout < float("inf")
    ):
        parser.error("Provide a Windows Astra executable and a finite positive timeout")
    out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as binary:
        report = {
            "executable": str(exe),
            "sha256": hashlib.file_digest(binary, "sha256").hexdigest(),
        }
    try:
        run(exe, out, args.timeout, report)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    else:
        report["status"] = "passed"
        print(
            "PASS  Native Set volume changed the first tab to 37% and kept the second at 63%",
            flush=True,
        )
    (out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
