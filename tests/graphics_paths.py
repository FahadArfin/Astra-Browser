"""Compare decoder and ANGLE separately on a generated, silent 1080p60 clip."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace

import codec_comparison
from isolated_desktop import run_on_desktop
import playback
import site_efficiency as sites

DOCUMENT = b"""<!doctype html><title>Astra graphics study</title>
<style>body{margin:0;background:black} video{width:100vw;height:100vh}</style>
<video src="clip.mp4" muted autoplay playsinline loop></video>"""


def headless_smoke(url):
    """Control only. This exercises standalone Edge, not Astra's WebView2."""
    from playwright.sync_api import sync_playwright
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="msedge", headless=True, chromium_sandbox=True)
        try:
            page = browser.new_page()
            page.goto(url, timeout=8000)
            page.wait_for_function("document.querySelector('video').currentTime > 0.5", timeout=6000)
            sample = """v => {const q=v.getVideoPlaybackQuality();
                return [v.currentTime,q.totalVideoFrames-q.droppedVideoFrames,v.videoWidth,v.videoHeight]}"""
            video = page.locator("video")
            a = video.evaluate(sample)
            page.wait_for_timeout(1000)
            b = video.evaluate(sample)
            return {"browser": "Standalone headless Edge", "version": browser.version,
                    "before": a, "after": b, "progress": b[0] > a[0] and b[1] > a[1]}
        finally:
            browser.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--headless-edge", action="store_true")
    parser.add_argument("--codec", choices=("av1", "h264"), default="av1")
    opt = parser.parse_args()
    opt.exe = opt.exe.resolve(strict=True)
    opt.out.mkdir(parents=True, exist_ok=False)
    ok = True
    with tempfile.TemporaryDirectory(prefix="astra-graphics-") as folder:
        clip, info = codec_comparison.make(playback.ffmpeg_path(), shutil.which("ffprobe"),
                                           Path(folder), opt.codec, 1080, duration=12)
        with playback.fixture(clip, "autoplay", document=DOCUMENT) as (url, _):
            for experiment in ("default", "vulkan"):
                path = opt.out / experiment
                path.mkdir()
                args = SimpleNamespace(
                    exe=opt.exe, out=path, url=url, seconds=2, isolated_desktop=True,
                    lean=False, compact_js=False, player=False, switch=False, background=False, split=False,
                    play=False, click_play=False, frame_decoder=False, inspect_gpu=True,
                    extra_tabs=0, experiment=experiment,
                )
                report = {"fixture": info, "requested_experiment": experiment,
                          "settle_seconds": 3, "isolated_desktop": True}
                try:
                    run_on_desktop(lambda name: sites.run(args, report, name))
                    report["renderer"] = next((line for line in report["active_gpu"].get(
                        "dialog", "").splitlines() if line.startswith("ANGLE (")), None)
                    report["decoder"] = report["after"].get("video_decoder")
                    report["progress"] = report["playback"]["status"] == "video_progress_observed"
                    ok &= bool(report["progress"] and report["profile_removed"] and report["graceful_exit"])
                finally:
                    (path / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
                print(experiment, report["renderer"], report["decoder"], report["playback"]["status"])
            if opt.headless_edge:
                result = headless_smoke(url)
                (opt.out / "headless.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
                print(result)
                ok &= result["progress"]
    return int(not ok)


if __name__ == "__main__":
    raise SystemExit(main())
