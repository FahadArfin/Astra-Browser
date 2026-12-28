"""Check Pause detected playback on two independent local videos in owned Astra windows."""

import argparse
import time
import ctypes
import json
import hashlib
from pathlib import Path
import playback
import websites
from ram_delta import runner
from isolated_desktop import run_on_desktop


def go(desktop, args):
    if not __debug__:
        raise RuntimeError("Window ownership and playback checks require assertions")
    exe = args.exe.resolve(strict=True)
    result = {"hash": hashlib.sha256(exe.read_bytes()).hexdigest()}
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    api = runner.Windows()
    ui = websites.WindowAPI()
    p = runner.disposable_profile()
    try:
        doc = b"""<!doctype html><title>Test player</title><video muted playsinline loop autoplay src="clip.mp4"></video>
<script>
const v=document.querySelector("video");v.muted=true;
document.title="Player "+location.hash.slice(1);
for (let event of ['playing','pause','error']) v.addEventListener(event,()=>fetch("report",{method:"POST",body:JSON.stringify({tab:location.hash,event,time:v.currentTime,frames:v.getVideoPlaybackQuality().totalVideoFrames})}));
</script>"""
        with playback.fixture(
            args.clip.resolve(strict=True), "autoplay", document=doc
        ) as (url, q):
            command, env = runner.browser_command(browser, p, [url + "#first"], "fresh")
            with runner.Job(api, command, env, desktop=desktop) as job:
                frame = runner.wait_for(lambda: job.main_window("Astra"), 6)
                assert frame
                pid = job.process.pid

                def event():
                    x = q.get(timeout=5)
                    print(x)
                    return x

                result["first"] = event()
                assert result["first"]["event"] == "playing"
                job.key(frame, ord("N"), (0x11,))
                previous = frame
                frame = runner.wait_for(
                    lambda: next(
                        (
                            f
                            for f in ui.windows(pid, "AstraBrowserFrame")
                            if f != previous
                        ),
                        None,
                    ),
                    3,
                )
                assert frame
                time.sleep(0.2)
                job.astra_navigate(frame, url + "#second")
                result["second"] = event()
                assert result["second"]["event"] == "playing"
                time.sleep(0.6)
                job.key(frame, ord("F"), (0x12,))
                time.sleep(0.2)
                job.post_owned(frame, 0x102, ord("o"), 1)
                time.sleep(0.2)
                job.post_owned(frame, 0x102, ord("m"), 1)

                def dialog():
                    return next(
                        (
                            h
                            for h in ui.windows(pid, websites.DIALOG_CLASS)
                            if ui.get_window(h, websites.GW_OWNER) == frame
                            and job.owned_title(h).startswith("Control media on a tab")
                        ),
                        None,
                    )

                dlg = runner.wait_for(dialog, 3)
                assert dlg, [
                    job.owned_title(h) for h in ui.windows(pid, websites.DIALOG_CLASS)
                ]
                lb = ui.get_dialog_item(dlg, 102)
                assert ui.owned(lb, pid, "ListBox")

                def cmd(msg, w=0, param=0):
                    n = ctypes.c_size_t()
                    assert api.send(lb, msg, w, param, 0x23, 750, ctypes.byref(n))
                    return n.value

                count = cmd(0x18B)
                assert 0 < count < 20
                rows = []
                for i in range(count):
                    assert cmd(0x18A, i) < 256
                    s = ctypes.create_unicode_buffer(256)
                    cmd(0x189, i, ctypes.addressof(s))
                    rows.append(s.value)
                assert sum("Playing muted" in text for text in rows) == 2
                result["rows"] = rows
                i = rows.index("Pause detected playback")
                assert cmd(0x186, i) == i
                assert job.post_owned(dlg, 0x111, 1)
                result["paused"] = [event(), event()]
                assert {r["tab"] for r in result["paused"]} == {
                    "#first",
                    "#second",
                } and all(
                    r["event"] == "pause" and r["time"] > 0 and r["frames"] > 0
                    for r in result["paused"]
                )
                assert job.post_owned(frame, 0x10)
                assert runner.wait_for(
                    lambda: ui.windows(pid, "AstraBrowserFrame") == [previous], 5
                )
                result["closed"] = job.graceful_exit("Astra", 5)
    finally:
        result["removed"] = runner.remove_profile(p)
        with args.out.open("x", encoding="utf8") as stream:
            stream.write(json.dumps(result, indent=2) + "\n")
    assert result["closed"] and result["removed"]
    print("Both windows reported a pause and closed cleanly.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument(
        "--clip", required=True, type=Path, help="Generated silent H.264 MP4"
    )
    parser.add_argument("--out", required=True, type=Path, help="Result JSON")
    args = parser.parse_args()
    if (
        args.out.exists()
        or args.out.suffix.lower() != ".json"
        or args.clip.suffix.lower() != ".mp4"
    ):
        parser.error("Supply a new JSON output and an MP4 clip")
    args.out.parent.mkdir(exist_ok=True, parents=True)
    run_on_desktop(lambda desktop: go(desktop, args))
