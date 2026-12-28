"""Play a generated 1080p60 clip while driving a WebGL2 game in a second Astra window."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
import tempfile
import time

import playback
from compositing_live import browser_endpoint, gpu_info, owned_gpu_and_renderers, session
from decoder import DiagnosticError, require_owned, target, update_player
from isolated_desktop import run_on_desktop
from video_monitor_move import PAGE, SIZE
import runner
import websites


def check(ok, reason):
    if not ok:
        raise DiagnosticError(reason)


def drive(job, port, game, video, players, report):
    def frame():
        result = video.call("Runtime.evaluate", {
            "expression": "sampleFixture()", "returnByValue": True,
        }, observe=lambda event: update_player(players, event))
        return result["result"].get("value")

    def game_state():
        return game.evaluate("window.gameSample?.()")

    check(runner.wait_for(lambda: (game_state() or {}).get("ready"), 4), "WebGL2 was unavailable")
    first = game_state()
    check(first["hardware"] and first["running"] and first["lane"] == 1, "Game did not start on hardware")
    start = frame()
    check(start["playing"] and start["size"] == SIZE, "Video stopped before the game started")
    moves = (("ArrowLeft", 37, 0), ("ArrowRight", 39, 1),
             ("ArrowRight", 39, 2), ("ArrowLeft", 37, 1))
    previous = start
    game_frames = first["frames"]
    intervals = report["intervals"] = []
    for index, (key, vk, lane) in enumerate(moves, start=1):
        require_owned(job, port)
        for kind in ("rawKeyDown", "keyUp"):
            game.call("Input.dispatchKeyEvent", {
                "type": kind, "code": key, "key": key,
                "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
            })
        time.sleep(0.65)
        now = game_state()
        current = frame()
        check(now["running"] and not now["lostContext"] and now["hardware"] and
              now["inputCount"] == first["inputCount"] + index and now["lane"] == lane and
              now["frames"] > game_frames, "A rendered game interval did not process the expected input")
        check(current["identity"] == start["identity"] and current["playing"] and
              current["size"] == SIZE and current["position"] > previous["position"] and
              current["frames"] > previous["frames"] and current["frameTime"] > previous["frameTime"] and
              all(current[k] == start[k] for k in ("hides", "seeks", "pauses")),
              "The video was interrupted while the game was running")
        intervals.append({
            "lane": lane, "game_frames": now["frames"] - game_frames,
            "video_frames": current["frames"] - previous["frames"],
            "media_seconds": round(current["position"] - previous["position"], 3),
            "dropped_frames": current["dropped"] - previous["dropped"],
        })
        previous, game_frames = current, now["frames"]
    report["video_seconds"] = round(previous["position"] - start["position"], 3)
    report["game_inputs"] = now["inputCount"] - first["inputCount"]
    report["game_score_delta"] = now["score"] - first["score"]
    check(report["video_seconds"] >= 2 and report["game_score_delta"] > 0,
          "Insufficient simultaneous progress in the game and video")
    report["decoders"] = list(players.values())
    check(len(players) == 1 and report["decoders"][0] == {
        "kVideoDecoderName": "D3D11VideoDecoder", "kIsPlatformVideoDecoder": True,
    }, "No stable D3D11 hardware video decoder")


def exercise(job, port, url, game_url, report):
    pid = job.process.pid
    ui = websites.WindowAPI()
    check(runner.wait_for(lambda: job.api.loopback_listener_owned(port, job.pids()), 8), "Missing listener")
    first = runner.wait_for(lambda: job.main_window("Astra"), 4)
    endpoint = runner.wait_for(lambda: target(job, port, url), 5)
    check(endpoint and first and job.api.pid(first) == pid, "The video window was unavailable")
    players = {}
    with session(job, port, endpoint) as video:
        def observe(event):
            update_player(players, event)

        check(runner.wait_for(lambda: video.evaluate("typeof playFixture === 'function'"), 3),
              "The loopback video document did not initialize")
        video.call("Media.enable", observe=observe)
        play = video.call("Runtime.evaluate", {
            "expression": "playFixture()", "returnByValue": True, "awaitPromise": True,
        }, observe=observe)
        check(play["result"].get("value") is True, "The generated clip did not start")
        job.key(first, ord("N"), (0x11,))
        second = runner.wait_for(lambda: next((h for h in ui.windows(pid, "AstraBrowserFrame")
                                             if h != first), None), 4)
        check(second and job.api.pid(second) == pid, "Missing second Astra window")
        bounds = job.api.monitor_bounds(first)
        x, y, width, height = bounds
        check(width >= 1400 and height >= 700, "The private desktop is too small for two windows")
        for i, hwnd in enumerate((first, second)):
            check(job.api.pid(hwnd) == pid and job.api.resize(
                hwnd, None, x + width // 2 * i, y, width // 2, height - 80, 0x4014,
            ), "Could not position both Astra windows")

        def adjacent():
            a, b = job.api.bounds(first), job.api.bounds(second)
            return (a and b and a[0] + a[2] <= b[0] and
                    all(job.api.pid(h) == pid and job.api.visible(h) and not job.api.minimized(h)
                        for h in (first, second)))

        check(runner.wait_for(adjacent, 2), "Overlapping or hidden windows")
        job.astra_navigate(second, game_url)
        game_endpoint = runner.wait_for(lambda: target(job, port, game_url), 5)
        check(game_endpoint and game_endpoint != endpoint, "Could not identify the game WebView")
        with session(job, port, browser_endpoint(job, port)) as browser:
            report["gpu"] = gpu_info(browser)
            owned_gpu_and_renderers(browser, job)
        with session(job, port, game_endpoint) as game:
            drive(job, port, game, video, players, report)
        check(adjacent() and target(job, port, url) == endpoint and target(job, port, game_url) == game_endpoint,
              "The app windows or WebViews changed")
    check(job.post_owned(second, 0x10) and
          runner.wait_for(lambda: ui.windows(pid, "AstraBrowserFrame") == [first], 4),
          "The game window did not close")


def run(desktop, exe, ffmpeg, report):
    candidate = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(candidate)
    game = (Path(__file__).parent / "fixtures/rail_game.html").read_bytes()
    with tempfile.TemporaryDirectory(prefix="astra-game-media-") as folder:
        clip, report["fixture"] = playback.generate(ffmpeg, 1080, Path(folder), "autoplay")
        profile = runner.disposable_profile()
        try:
            with (playback.fixture(clip, "autoplay", document=PAGE) as (url, _),
                  playback.fixture(clip, "autoplay", document=game) as (game_url, _)):
                port = runner.debug_port()
                argv, env = runner.browser_command(candidate, profile, [url], "fresh", port)
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
                check(playback.digest(exe) == report["sha256"], "Executable changed")
                with runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
                    exercise(job, port, url, game_url, report)
                    report["graceful_exit"] = job.graceful_exit("Astra", 5)
        finally:
            report["profile_removed"] = runner.remove_profile(profile, seconds=3)
    check(report["graceful_exit"] and report["profile_removed"], "The test failed to exit or clean up")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--ffmpeg", default=playback.ffmpeg_path(), type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if (sys.platform != "win32" or args.exe.name.lower() != "astra.exe" or not args.exe.is_file()
            or not args.ffmpeg or not args.ffmpeg.is_file()):
        parser.error("Use Windows with Astra.exe and FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "sha256": playback.digest(args.exe),
        "scope": "Simultaneous browser game and local video, two Astra windows on a private desktop",
        "passed": False,
    }
    try:
        run_on_desktop(lambda desktop: run(desktop, args.exe.resolve(), args.ffmpeg.resolve(), report))
        report["passed"] = True
    except DiagnosticError as error:
        report["error"] = str(error)
    except Exception as error:
        report["error"] = type(error).__name__
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print("PASS" if report["passed"] else "FAIL", report.get("error", "Concurrent video and WebGL2"))
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
