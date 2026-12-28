"""Verify Windows media transport against a disposable Astra video fixture."""

import argparse
from base64 import b64encode
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
from queue import Empty
import secrets
import subprocess
import sys
import time
from urllib.parse import urlsplit

import playback
from isolated_checks import check_desktop
from media_controls import MediaBrowser
from smoke import Native, SmokeFailure, bind
from wizard import disposable_workspace


ARTIST = "Astra disposable media session check"
SHARE = "Share playback with Windows"
DISCONNECT = "Disconnect Windows controls"
PAGE = """<!doctype html><meta charset="utf-8"><title>@PAGE_TITLE@</title>
<style>body {margin:0;background:#111} video {width:100vw;height:100vh}</style>
<video playsinline loop preload="auto" src="clip.mp4"></video>
<script>
const video = document.querySelector('video');
const session = navigator.mediaSession;
const actions = [];
let sequence = 0;
function report(event, details = {}) {
    return fetch('report', {
        method: 'POST', keepalive: true, headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({event, actions, sequence: ++sequence, paused: video.paused,
            muted: video.muted, volume: video.volume, media_session_state: session?.playbackState,
            ...details})
    }).catch(() => {});
}
function play() {
    video.play().catch(error => report('error', {code: error.name}));
}
video.addEventListener('error', () => report('error', {code: video.error?.code}));
if (!session) {
    report('error', {code: 'Media Session API unavailable'});
} else {
    session.metadata = new MediaMetadata({title: @TITLE@, artist: @ARTIST@});
    session.setActionHandler('play', () => {
        actions.push('play');
        play();
    });
    session.setActionHandler('pause', () => {
        actions.push('pause');
        video.pause();
    });
    video.addEventListener('playing', () => {
        session.playbackState = 'playing';
        if (video.muted || video.volume === 0) {
            report('error', {code: 'The fixture element has an active mute'});
            return;
        }
        video.requestVideoFrameCallback((_, first) => {
            function confirmProgress(_, frame) {
                if (video.paused) return;
                if (frame.mediaTime === first.mediaTime) {
                    video.requestVideoFrameCallback(confirmProgress);
                    return;
                }
                report('playing', {presented_frames: frame.presentedFrames,
                    decoded_audio_bytes: video.webkitAudioDecodedByteCount});
            }
            video.requestVideoFrameCallback(confirmProgress);
        });
    });
    video.addEventListener('pause', () => {
        session.playbackState = 'paused';
        report('paused', {position: video.currentTime});
    });
    document.addEventListener('click', event => {
        if (!event.isTrusted || !navigator.userActivation.hasBeenActive) {
            report('error', {code: 'untrusted-activation'});
            return;
        }
        play();
    }, {once: true});
    // Wait for WebView2 to attach a visible surface and present an initial
    // frame before the harness sends a native click to this owned renderer.
    const ready = () => requestAnimationFrame(() => requestAnimationFrame(() => report('ready')));
    if (video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) ready();
    else video.addEventListener('loadeddata', ready, {once: true});
}
</script>"""

# Use the built-in WinRT projection in Windows PowerShell. Leave the current
# system session alone and dispatch only to the unique matching fixture.
WINRT = r"""
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
trap {
    [Console]::Error.WriteLine($_.Exception.GetBaseException().Message)
    exit 1
}
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$managerType = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType=WindowsRuntime]
$propertiesType = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties, Windows.Media.Control, ContentType=WindowsRuntime]
$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethodDefinition -and
    $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
} | Select-Object -First 1
function Wait-WinRt($operation, [Type]$resultType, [int]$milliseconds, [string]$name) {
    $task = $asTask.MakeGenericMethod($resultType).Invoke($null, @($operation))
    if (-not $task.Wait($milliseconds)) { throw "Windows media $name timed out" }
    return $task.Result
}
$script:fixtureTitle = $false
$script:fixtureArtist = $false
$script:astraSource = $false
function Test-Fixture($session, [int]$milliseconds) {
    $properties = Wait-WinRt ($session.TryGetMediaPropertiesAsync()) $propertiesType $milliseconds 'metadata lookup'
    if ($session.SourceAppUserModelId -ceq 'io.github.fahadarfin.astrabrowser') { $script:astraSource = $true }
    if ($properties.Title -ceq $env:ASTRA_TEST_MEDIA_TITLE) { $script:fixtureTitle = $true }
    if ($properties.Artist -ceq $env:ASTRA_TEST_MEDIA_ARTIST) { $script:fixtureArtist = $true }
    return $null -ne $properties -and
        $properties.Title -ceq $env:ASTRA_TEST_MEDIA_TITLE -and
        $properties.Artist -ceq $env:ASTRA_TEST_MEDIA_ARTIST
}

$action = $env:ASTRA_TEST_MEDIA_ACTION
$expectedSource = $env:ASTRA_TEST_MEDIA_SOURCE
switch ($action) {
    'pause' { $before = 'Playing'; $after = 'Paused' }
    'play'  { $before = 'Paused'; $after = 'Playing' }
    'disconnect' {
        if (-not $expectedSource) { throw 'Fixture source is required to verify disconnection' }
    }
    default { throw 'Unsupported fixture media command' }
}
$manager = Wait-WinRt ($managerType::RequestAsync()) $managerType 2500 'manager request'
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$deadline = [int]$env:ASTRA_TEST_MEDIA_WAIT_MS
if ($action -ceq 'disconnect') {
    $absent = 0
    do {
        $present = @($manager.GetSessions() | Where-Object { $_.SourceAppUserModelId -ceq $expectedSource })
        $absent = if ($present.Count) { 0 } else { $absent + 1 }
        if ($absent -ge 2) {
            @{source_app_user_model_id = $expectedSource; removed = $true} | ConvertTo-Json -Compress
            exit 0
        }
        Start-Sleep -Milliseconds 150
    } while ($clock.ElapsedMilliseconds -lt $deadline)
    throw 'The fixture source remained in Windows media sessions after disconnection'
}
$session = $null
$observed = $null
$maxSessions = 0
$metadataFailures = 0
while ($clock.ElapsedMilliseconds -lt $deadline) {
    $candidates = @($manager.GetSessions())
    $maxSessions = [Math]::Max($maxSessions, $candidates.Count)
    $matched = @(
        foreach ($candidate in $candidates) {
            $remaining = $deadline - $clock.ElapsedMilliseconds
            if ($remaining -le 0) { break }
            if ($expectedSource -and $candidate.SourceAppUserModelId -cne $expectedSource) { continue }
            try {
                if (Test-Fixture $candidate ([Math]::Min(400, $remaining))) { $candidate }
            } catch {
                $metadataFailures++
            }
        }
    )
    if ($clock.ElapsedMilliseconds -ge $deadline) { break }
    if ($matched.Count -gt 1) { throw 'More than one Windows session matched the fixture' }
    if ($matched.Count -eq 1) {
        $candidate = $matched[0]
        $info = $candidate.GetPlaybackInfo()
        $observed = @{
            status = [string]$info.PlaybackStatus
            play_enabled = [bool]$info.Controls.IsPlayEnabled
            pause_enabled = [bool]$info.Controls.IsPauseEnabled
            toggle_enabled = [bool]$info.Controls.IsPlayPauseToggleEnabled
        }
        $enabled = if ($before -eq 'Playing') { $observed.pause_enabled } else { $observed.play_enabled }
        if ($enabled -and $observed.status -ceq $before) {
            $session = $candidate
            break
        }
    }
    Start-Sleep -Milliseconds 150
}
if ($null -eq $session) {
    if ($null -eq $observed) {
        throw "No Windows session matched the fixture metadata (maximum sessions: $maxSessions, metadata lookup failures: $metadataFailures, app ID: $script:astraSource, fixture title: $script:fixtureTitle, artist: $script:fixtureArtist)"
    }
    throw "Fixture Windows session expected $before with $action enabled; observed $($observed | ConvertTo-Json -Compress)"
}
$source = $session.SourceAppUserModelId
if (-not $source -or ($expectedSource -and $source -cne $expectedSource)) {
    throw 'Fixture Windows media session has an unexpected source'
}
if (-not (Test-Fixture $session 400)) {
    throw 'Fixture Windows media session changed metadata before dispatch'
}
$accepted = if ($before -eq 'Playing') {
    Wait-WinRt ($session.TryPauseAsync()) ([bool]) 2000 'pause command'
} else {
    Wait-WinRt ($session.TryPlayAsync()) ([bool]) 2000 'play command'
}
if (-not $accepted) { throw 'Windows rejected the fixture transport command' }
$clock.Restart()
do {
    $state = [string]$session.GetPlaybackInfo().PlaybackStatus
    if ($state -ceq $after) {
        @{source_app_user_model_id = $source; before = $before; after = $state; controls = $observed} |
            ConvertTo-Json -Compress
        exit 0
    }
    Start-Sleep -Milliseconds 100
} while ($clock.ElapsedMilliseconds -lt $deadline)
throw "Fixture Windows media session expected $after after an accepted command; last observed state was '$state'"
"""


def windows_command(powershell, title, action, timeout, source=""):
    env = {
        **os.environ,
        "ASTRA_TEST_MEDIA_TITLE": title,
        "ASTRA_TEST_MEDIA_ARTIST": ARTIST,
        "ASTRA_TEST_MEDIA_ACTION": action,
        "ASTRA_TEST_MEDIA_WAIT_MS": str(round(1_000 * timeout)),
        "ASTRA_TEST_MEDIA_SOURCE": source,
    }
    encoded = b64encode(WINRT.encode("utf-16-le")).decode("ascii")
    result = subprocess.run(
        [str(powershell), "-NoProfile", "-NonInteractive", "-MTA", "-EncodedCommand", encoded],
        env=env, capture_output=True, encoding="utf-8", errors="replace",
        timeout=2 * timeout + 8, creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if result.returncode:
        detail = result.stderr.strip() or f"PowerShell exited with status {result.returncode}"
        raise SmokeFailure(f"Windows media {action} failed: {detail}")
    return json.loads(result.stdout)


class SessionBrowser(MediaBrowser):
    """Drive the native menus of an existing job-owned Astra window."""

    def __init__(self, job, timeout):
        self.job = job
        self.timeout = timeout
        self.native = Native()
        self.control_id = job.api.control_id
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.enum_children = bind(
            user32, "EnumChildWindows", wintypes.BOOL, wintypes.HWND,
            self.native.enumerator, wintypes.LPARAM,
        )

    def ensure_running(self):
        if self.job.process.pid not in self.job.pids():
            raise SmokeFailure("Astra exited before the media fixture finished")

    def owns(self, hwnd):
        return self.native.pid(hwnd) == self.job.process.pid and self.job.process.pid in self.job.pids()

    def transport(self, frame, title, action):
        self.open_media_controls(frame)
        self.choose("Control media on a tab", title, single=True)
        picker = self.dialog("Media controls")
        self.choose("Media controls", action)
        self.wait(f"{action!r} picker to close", lambda: picker not in self.owned_windows())


def await_page(job, events, name, actions, timeout, *, after=0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if job.process.pid not in job.pids():
            raise SmokeFailure("Astra exited before the media fixture finished")
        try:
            event = events.get(timeout=min(0.2, max(0, deadline - time.monotonic())))
        except Empty:
            continue
        if event["event"] == "error":
            raise SmokeFailure(f"Fixture reported {event.get('code')!r}")
        if event["event"] == name and event["sequence"] > after:
            if event["actions"] != actions:
                raise SmokeFailure(f"Fixture {name!r} reported unexpected page actions {event['actions']!r}")
            return event
    raise SmokeFailure(f"Fixture did not report {name!r} after media actions {actions!r}")


def run(exe, ffmpeg, powershell, timeout, report):
    astra_transport = report["astra_transport"]
    desktop = None
    if astra_transport:
        desktop = os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP")
        if not desktop:
            raise SmokeFailure("Run Astra transport checks through the isolated desktop runner")
        check_desktop()
    title = "Astra SMTC " + secrets.token_hex(16)
    page_title = title if astra_transport else "Astra media session check"
    document = (PAGE.replace("@PAGE_TITLE@", page_title).replace("@TITLE@", json.dumps(title))
                .replace("@ARTIST@", json.dumps(ARTIST)))
    browser = playback.Browser("Astra", exe, report["exe_sha256"])
    with disposable_workspace() as workspace:
        clip = workspace / "session.mp4"
        # Keep the element unmuted with a real AAC track of silent samples.
        subprocess.run(
            [ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin",
             "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=8",
             "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=8",
             "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
             "-c:a", "aac", "-movflags", "+faststart", clip],
            check=True, timeout=12,
        )
        report["fixture_sha256"] = playback.digest(clip)
        with playback.fixture(clip, "media-session", document=document.encode("utf-8")) as (url, events):
            argv, env = playback.browser_command(browser, workspace / "data", [url], "normal")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                ("--enable-features=HardwareMediaKeyHandling " if report["requested_media_keys"]
                 else "--disable-background-networking ")
                + f"--proxy-server=http://127.0.0.1:{urlsplit(url).port}"
            )
            with playback.Job(playback.Windows(), argv, env, desktop=desktop) as job:
                try:
                    await_page(job, events, "ready", [], timeout)
                    playback.click_video(job)
                    initial = await_page(job, events, "playing", [], timeout)
                    report["started"] = initial
                    if astra_transport:
                        controls = SessionBrowser(job, timeout)
                        frame = job.main_window("Astra")
                        if not frame:
                            raise SmokeFailure("Missing Astra media controls frame")
                        controls.wait("the fixture's native tab title and address",
                                      lambda: controls.state(frame) == (f"{title} — Astra", url))
                        controls.transport(frame, title, SHARE)
                        report["share_action"] = SHARE
                    try:
                        report["windows_pause"] = windows_command(powershell, title, "pause", timeout)
                    except SmokeFailure:
                        if astra_transport:
                            for handle in controls.owned_windows():
                                if controls.caption(handle) == "Windows media controls":
                                    message = controls.edit_text(controls.control(handle, 100))
                                    raise SmokeFailure(f"Astra media transport could not connect: {message}")
                            controls.transport(frame, title, DISCONNECT)
                            report["local_disconnect_after_missing_session"] = True
                        raise
                    pause_actions = [] if astra_transport else ["pause"]
                    paused = await_page(job, events, "paused", pause_actions, timeout,
                                        after=initial["sequence"])
                    if paused["paused"] is not True:
                        raise SmokeFailure("The Windows pause action did not pause the fixture")
                    report["paused"] = paused
                    source = report["windows_pause"]["source_app_user_model_id"]
                    report["windows_play"] = windows_command(powershell, title, "play", timeout, source)
                    play_actions = [] if astra_transport else ["pause", "play"]
                    resumed = await_page(job, events, "playing", play_actions, timeout,
                                         after=paused["sequence"])
                    if resumed["paused"] is not False or resumed["presented_frames"] <= initial["presented_frames"]:
                        raise SmokeFailure("The Windows play action did not advance video frames")
                    report["resumed"] = resumed
                    if astra_transport:
                        controls.transport(frame, title, DISCONNECT)
                        report["disconnect_action"] = DISCONNECT
                        report["windows_removed"] = windows_command(
                            powershell, title, "disconnect", timeout, source
                        )
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra")
                if not report["graceful_exit"]:
                    raise SmokeFailure("Astra did not exit gracefully")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--timeout", type=float, default=6, help="seconds to wait per playback state")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--request-media-keys", action="store_true",
                       help="request HardwareMediaKeyHandling in a separate diagnostic run")
    modes.add_argument("--astra-transport", action="store_true",
                       help="opt in through Astra's native Media controls on an isolated desktop")
    args = parser.parse_args()
    powershell = Path(os.environ.get("SystemRoot", r"C:\Windows")) / (
        "System32/WindowsPowerShell/v1.0/powershell.exe"
    )
    if (sys.platform != "win32" or not args.exe.is_file() or not powershell.is_file()
            or not args.ffmpeg or not args.ffmpeg.is_file() or not 0 < args.timeout <= 120):
        parser.error("Provide Windows PowerShell, FFmpeg with libx264, and a Windows Astra executable")

    exe = args.exe.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"exe_sha256": playback.digest(exe), "api": "Windows.Media.Control",
              "astra_transport": args.astra_transport,
              "requested_media_keys": args.request_media_keys}
    try:
        run(exe, args.ffmpeg.resolve(), powershell, args.timeout, report)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    else:
        report["status"] = "passed"
        if args.astra_transport:
            print("PASS  Astra shared playback, Windows paused and resumed it, and Astra disconnected it",
                  flush=True)
        else:
            print("PASS  Windows paused and resumed the isolated WebView2 media session", flush=True)
    (args.out / "media-session-result.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
