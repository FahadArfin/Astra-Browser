r"""Verify Astra's standalone WebRust2 CLI routes on a private Windows desktop.

    python -B tests/webrust2_routes.py --engine mse --exe 'C:\Astra\astra.exe'
    python -B tests/webrust2_routes.py --engine mse --exe 'C:\Astra\astra.exe' --usage-title --playback
    python -B tests/webrust2_routes.py --engine mse --exe 'C:\Astra\astra.exe' --parent-job
    python -B tests/webrust2_routes.py --engine gecko --exe 'C:\Astra\astra.exe' --url $silentPublicVideo

Stage the matching WebRust2 bundle beside the trusted Astra build. The default
MSE workload uses a resource-free loopback document. Optional playback adds a
silent synthetic video generated with local FFmpeg. Gecko requires a
direct public YouTube or Twitch URL. Choose a silent clip because the Astra
route supplies only the URL and the Gecko launcher permits autoplay.
"""

import argparse
from contextlib import contextmanager, nullcontext
import ctypes
from ctypes import wintypes as w
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import ntpath
import os
from pathlib import Path
from queue import Empty, Full, Queue
import re
import secrets
import subprocess
import sys
from threading import Event, Thread, Timer
import time

from isolated_desktop import run_on_desktop
from native_streaming import environment, runner
from native_streaming_support.provenance import Provenance


HOST_SOURCE = Path(__file__).resolve().parents[1] / "crates/app/src/webrust2_routes/host.rs"
MEDIA_URL = re.compile(
    r"https://www\.(?:youtube\.com/watch\?v=[A-Za-z0-9_-]{11}"
    r"|twitch\.tv/(?:[A-Za-z0-9_]{1,25}|videos/[0-9]{1,20}))"
)
SERVO_TITLE = "WebRust2 \u2022 Experimental Servo"
USAGE_TITLE = re.compile(
    r"WebRust2 \u2022 Private RAM (?P<private_ram>[0-9]+) MiB \u00b7 Commit (?P<commit>[0-9]+) MiB"
    r" \u00b7 VRAM (?:(?P<vram>[0-9]+) MiB|\u2014) \u00b7 Shared GPU (?:(?P<shared_gpu>[0-9]+) MiB|\u2014)"
)
USAGE_TIMEOUT = 7
VK_F8 = 0x77
CAPABILITY_TYPES = {
    "h264": 'video/mp4; codecs="avc1.640028"',
    "aac": 'audio/mp4; codecs="mp4a.40.2"',
    "vp8": 'video/webm; codecs="vp8"',
    "vp9": 'video/webm; codecs="vp09.00.41.08"',
    "opus": 'audio/webm; codecs="opus"',
    "av1": 'video/mp4; codecs="av01.0.08M.08"',
}
CAPABILITY_KEYS = {"original_page", "media_source", "source_buffer", "media_source_object_url"} | {
    f"{prefix}_{codec}" for prefix in ("mse", "html") for codec in CAPABILITY_TYPES
}
PLAYBACK_KEYS = {"avc_appended", "avc_playing", "avc_frames_advanced"}
PLAYBACK_BYTES = 256 * 1024
PLAYBACK_SCRIPT = """
    report.avc_appended = report.avc_playing = report.avc_frames_advanced = false;
    const once = (target, event) => new Promise(resolve => {
        target.addEventListener(event, resolve, { once: true });
    });
    async function playFixture() {
        const response = await fetch(location.pathname.replace(/page$/, "clip"));
        if (!response.ok) return;
        const clip = await response.arrayBuffer();
        const source = new MediaSource();
        const opened = once(source, "sourceopen");
        video.muted = true;
        const url = URL.createObjectURL(source);
        video.src = url;
        try {
            await opened;
            const buffer = source.addSourceBuffer('video/mp4; codecs="avc1.42C01E"');
            const updated = once(buffer, "updateend");
            const failed = once(buffer, "error");
            buffer.appendBuffer(clip);
            await Promise.race([updated, failed.then(() => { throw new Error(); })]);
            report.avc_appended = buffer.buffered.length > 0 && buffer.buffered.end(0) >= 1;
            if (!report.avc_appended) return;
            source.endOfStream();
            await video.play();
            report.avc_playing = video.videoWidth === 160 && video.videoHeight === 90
                && !video.paused && !video.error;
            const rendered = () => {
                const quality = video.getVideoPlaybackQuality();
                return quality.totalVideoFrames - quality.droppedVideoFrames;
            };
            const startTime = video.currentTime;
            const startFrames = rendered();
            while (!video.ended && !video.error) {
                await new Promise(resolve => setTimeout(resolve, 50));
                if (video.currentTime - startTime >= 0.25 && rendered() - startFrames >= 2) {
                    report.avc_frames_advanced = true;
                    return;
                }
            }
        } finally {
            video.pause();
            URL.revokeObjectURL(url);
        }
    }
    let playbackTimer;
    try {
        await Promise.race([playFixture(), new Promise(resolve => {
            playbackTimer = setTimeout(resolve, 3500);
        })]);
    } catch (_) {
        // The report identifies how far playback got.
    } finally {
        clearTimeout(playbackTimer);
    }
"""


class RouteFailure(RuntimeError):
    """A launch check failed. Messages contain only test-defined text."""


def playback_clip(explicit_ffmpeg):
    from playback import ffmpeg_path

    ffmpeg = explicit_ffmpeg or ffmpeg_path()
    if ffmpeg is None or not ffmpeg.is_file():
        raise RouteFailure("Playback requires an existing FFmpeg executable")
    result = subprocess.run([
        str(ffmpeg.resolve()), "-hide_banner", "-loglevel", "error", "-nostdin",
        "-filter_threads", "1", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=12",
        "-t", "1.5", "-an", "-c:v", "libx264", "-preset", "ultrafast",
        "-profile:v", "baseline", "-level:v", "3.0", "-pix_fmt", "yuv420p",
        "-threads:v", "1", "-g", "12", "-sc_threshold", "0", "-bf", "0",
        "-movflags", "+empty_moov+default_base_moof+frag_keyframe+skip_trailer",
        "-fs", str(PLAYBACK_BYTES), "-f", "mp4", "pipe:1",
    ], capture_output=True, timeout=4, creationflags=subprocess.CREATE_NO_WINDOW)
    if result.returncode or not 0 < len(result.stdout) <= PLAYBACK_BYTES:
        raise RouteFailure("FFmpeg did not produce the bounded fragmented AVC fixture")
    return result.stdout


@contextmanager
def loopback_fixture(clip=None):
    nonce = secrets.token_hex(24)
    page_path = f"/{nonce}/page"
    report_path = f"/{nonce}/report"
    clip_path = f"/{nonce}/clip"
    expected_keys = CAPABILITY_KEYS | PLAYBACK_KEYS if clip is not None else CAPABILITY_KEYS
    requested = Event()
    results = Queue(maxsize=1)
    page = f"""<!doctype html>
<meta charset="utf-8"><title>Astra WebRust2 route fixture</title>
<h1 id="fixture">Astra WebRust2 route fixture</h1>
<video muted preload="none" width="320" height="180"></video>
<script nonce="{nonce}">
addEventListener("load", async () => {{
    const video = document.querySelector("video");
    const report = {{
        original_page: location.href === location.origin + {json.dumps(page_path)}
            && self === top && document.referrer === ""
            && document.querySelector("#fixture").textContent === document.title
            && video.getBoundingClientRect().width === 320,
        media_source: typeof MediaSource === "function"
            && typeof MediaSource.isTypeSupported === "function",
        source_buffer: typeof SourceBuffer === "function",
        media_source_object_url: false,
    }};
    if (report.media_source) {{
        try {{
            const url = URL.createObjectURL(new MediaSource());
            report.media_source_object_url = url.startsWith("blob:");
            URL.revokeObjectURL(url);
        }} catch (_) {{}}
    }}
    for (const [codec, mime] of Object.entries({json.dumps(CAPABILITY_TYPES)})) {{
        report["mse_" + codec] = report.media_source && MediaSource.isTypeSupported(mime);
        report["html_" + codec] = Boolean(video.canPlayType(mime));
    }}
    {PLAYBACK_SCRIPT if clip is not None else ""}
    fetch({json.dumps(report_path)}, {{
        method: "POST",
        headers: {{ "Content-Type": "application/json" }},
        body: JSON.stringify(report),
    }});
}});
</script>""".encode("utf-8")

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(2)
            super().setup()

        def log_message(self, *_):
            pass

        def reply(self, status, body=b"", content_type="text/html; charset=utf-8"):
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            if body:
                self.send_header("Content-Type", content_type)
                self.send_header(
                    "Content-Security-Policy",
                    f"default-src 'none'; script-src 'nonce-{nonce}'; connect-src 'self'; "
                    "media-src blob:; base-uri 'none'; frame-ancestors 'none'",
                )
            self.end_headers()
            if body:
                self.wfile.write(body)

        def do_GET(self):
            if (self.headers.get("Host") == address and self.path == clip_path
                    and clip is not None and requested.is_set()):
                self.reply(200, clip, "video/mp4")
                return
            if self.headers.get("Host") != address or self.path != page_path:
                self.reply(404)
                return
            requested.set()
            self.reply(200, page)

        def do_POST(self):
            if (self.headers.get("Host") != address or self.path != report_path
                    or not requested.is_set()):
                self.reply(404)
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= 2048 or self.headers.get_content_type() != "application/json":
                    raise ValueError
                report = json.loads(self.rfile.read(length))
                if (not isinstance(report, dict) or report.keys() != expected_keys
                        or not all(type(value) is bool for value in report.values())):
                    raise ValueError
                results.put_nowait(report)
            except (OSError, ValueError, Full):
                self.reply(400)
                return
            self.reply(204)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        address = f"127.0.0.1:{server.server_port}"
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
        thread.start()
        try:
            yield f"http://{address}{page_path}", results
        finally:
            server.shutdown()
            thread.join()


def file_hash(path):
    with path.open("rb") as binary:
        return runner.hashlib_file(binary)


def path_hash(path):
    return sha256(ntpath.normcase(str(path)).encode("utf-8", errors="surrogatepass")).hexdigest()


def checked_host(exe, engine, report):
    path = exe.parent / "WebRust2" / engine / f"webrust2-{engine}.exe"
    source = HOST_SOURCE.read_text(encoding="utf-8")
    match = re.search(rf"\b{engine.upper()}_SHA256[^=]*= Some\(\[([^]]+)\]", source)
    if not match:
        raise RouteFailure("The reviewed source does not contain a host checksum")
    parts = re.findall(r"0x([0-9a-fA-F]{2})\b", match[1])
    if len(parts) != 32:
        raise RouteFailure("The reviewed host checksum must contain 32 bytes")
    pin = "".join(parts).lower()
    if not path.is_file():
        raise RouteFailure("The matching WebRust2 host bundle is missing beside Astra")
    if path.resolve(strict=True) != path or file_hash(path) != pin:
        raise RouteFailure("The installed WebRust2 executable differs from the reviewed host")
    report["host_sha256"] = pin
    return path


def checked_firefox(report):
    path = Path(os.environ["ProgramFiles"]).resolve(strict=True) / "Mozilla Firefox/firefox.exe"
    if path.resolve(strict=True) != path:
        raise RouteFailure("Firefox did not resolve to the standard installation path")
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    script = """
$result = Get-AuthenticodeSignature -LiteralPath $env:ASTRA_TEST_FIREFOX
if ($result.Status -eq 'Valid' -and
    $result.SignerCertificate.GetNameInfo('SimpleName', $false) -ceq 'Mozilla Corporation') { exit 0 }
exit 1
"""
    result = subprocess.run(
        [str(powershell), "-NoProfile", "-NonInteractive", "-Command", script],
        env={**os.environ, "ASTRA_TEST_FIREFOX": str(path)}, capture_output=True,
        creationflags=subprocess.CREATE_NO_WINDOW, timeout=10,
    )
    if result.returncode != 0:
        raise RouteFailure("Windows did not verify the standard Firefox image as Mozilla-signed")
    report["firefox_signer"] = "Mozilla Corporation"
    return path


def foreground_frame(job, engine):
    pids = set(job.pids())
    if job.process.pid not in pids:
        raise RouteFailure("Astra exited before the standalone window was verified")
    windows = job.api.windows(pids)
    if any(job.api.pid(hwnd) == job.process.pid or job.api.class_name(hwnd) == "AstraBrowserFrame"
           for hwnd in windows):
        raise RouteFailure("The direct route unexpectedly opened an Astra window")
    if not windows:
        return None
    hwnd = windows[0]  # Top visible application frame on the calling thread's desktop.
    if engine == "gecko":
        return hwnd if job.api.class_name(hwnd) == "MozillaWindowClass" else None
    return hwnd if job.owned_title(hwnd) == SERVO_TITLE else None


def verify_servo_policies(job, hwnd, report):
    pid = job.api.pid(hwnd)
    if not pid or pid not in set(job.pids()):
        raise RouteFailure("Servo disappeared before the launch policy check")
    handle = job.api.open_process(0x0400, False, pid)  # PROCESS_QUERY_INFORMATION
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        query = runner.define(ctypes.WinDLL("kernel32", use_last_error=True),
                              "GetProcessMitigationPolicy",
                              [w.HANDLE, ctypes.c_int, ctypes.POINTER(w.DWORD), ctypes.c_size_t])
        flags = {}
        for key, kind in (("image_load", 10), ("extension_points", 6), ("child_process", 13)):
            value = w.DWORD()
            if not query(handle, kind, ctypes.byref(value), ctypes.sizeof(value)):
                raise ctypes.WinError(ctypes.get_last_error())
            flags[key] = value.value
        if pid != job.api.pid(hwnd) or pid not in set(job.pids()):
            raise RouteFailure("Servo process changed during the policy check")
        report["active_policy_flags"] = flags
        if flags["image_load"] & 7 != 7:
            raise RouteFailure("A required image protection was absent from the live Servo process")
        if flags["extension_points"] & 1 == 0:
            raise RouteFailure("Legacy extension points were not disabled in the live Servo process")
        if flags["child_process"] & 5 != 1:
            raise RouteFailure("Servo did not inherit the requested child restriction")
    finally:
        job.api.close(handle)


def sample_job(job, provenance, exe, host, window_image, engine, hwnd):
    pids = set(job.pids())
    window_pid = job.api.pid(hwnd)
    provenance.sample(pids)
    sample = provenance.report()
    if sample["forbidden"]:
        raise RouteFailure("A sampled job image or module matched known Chromium/WebView2 components")
    images = {row["pid"]: row["image_path_sha256"] for row in sample["processes"] if row["pid"] in pids}
    if sample["unverified"] or set(images) != pids:
        raise RouteFailure("Windows could not inspect every image and module in the sampled job")
    if images.get(job.process.pid) != path_hash(exe):
        raise RouteFailure("The job root did not match the selected Astra executable")
    if path_hash(host) not in images.values():
        raise RouteFailure("The pinned WebRust2 child executable was missing from the sampled job")
    if images.get(window_pid) != path_hash(window_image):
        raise RouteFailure("The foreground window did not belong to the expected engine executable")
    if any(row["image"] == "firefox.exe" and row["image_path_sha256"] != path_hash(window_image)
           for row in sample["processes"]):
        raise RouteFailure("A sampled Firefox process used an unexpected installation path")
    if hwnd != foreground_frame(job, engine):
        raise RouteFailure("The foreground engine window changed during inspection")


def firefox_profile_active(env):
    profiles = Path(env["LOCALAPPDATA"]) / "AstraWebRust2GeckoProfiles"
    return any(
        (slot / ".astra-gecko-profile").is_file() and (slot / "parent.lock").is_file()
        for slot in profiles.glob("profile-[0-7]")
    )


def wait_for_frame(job, engine, reports, timeout, report):
    def ready():
        if reports is not None and "fixture" not in report:
            try:
                report["fixture"] = reports.get_nowait()
            except Empty:
                pass
        hwnd = foreground_frame(job, engine)
        if hwnd:
            report["engine_window_observed"] = True
        return hwnd if reports is None or "fixture" in report else None

    hwnd = runner.wait_for(ready, timeout)
    if not hwnd:
        raise RouteFailure("Timed out waiting for the engine window and any required fixture report")
    return hwnd


def check_usage_title(job, hwnd, report):
    title = job.owned_title(hwnd)
    if title != SERVO_TITLE:
        raise RouteFailure("The owned Servo window did not start with its default title")
    usage = report["usage_title"] = {"initial": title}
    deadline = time.perf_counter() + USAGE_TIMEOUT

    def wait_for_title(matches):
        def poll():
            title = job.owned_title(hwnd)
            usage["last_observed"] = title
            return matches(title)

        return runner.wait_for(poll, deadline - time.perf_counter())

    def toggle():
        try:
            job.key(hwnd, VK_F8)
        except runner.Unsupported as error:
            raise RouteFailure("The owned Servo window rejected the F8 key messages") from error

    toggle()
    reading = wait_for_title(USAGE_TITLE.fullmatch)
    if reading is None:
        raise RouteFailure("Timed out waiting for F8 private RAM and commit readings")
    usage["enabled"] = reading[0]
    usage["readings_mib"] = {
        name: int(value) if value is not None else None for name, value in reading.groupdict().items()
    }

    toggle()
    if wait_for_title(lambda title: title == SERVO_TITLE) is None:
        raise RouteFailure("Timed out waiting for F8 to restore the default Servo title")
    usage["restored"] = usage.pop("last_observed")


def verify_parent_job_close(job, hwnd, host):
    parent = job.process
    pid = job.api.pid(hwnd)
    if pid == parent.pid or pid not in set(job.pids()):
        raise RouteFailure("The Servo window does not belong to a distinct process in the test job")
    access = 0x00101000  # SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
    child = job.api.open_process(access, False, pid)
    if not child:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        image = ctypes.create_unicode_buffer(32768)
        length = w.DWORD(len(image))
        if not job.api.process_image(child, 0, image, ctypes.byref(length)):
            raise ctypes.WinError(ctypes.get_last_error())
        if Path(image.value).resolve(strict=True) != host or job.api.pid(hwnd) != pid:
            raise RouteFailure("The live Servo window changed before the parent-exit check")
        wait_timeout = 258
        if job.api.wait_handle(parent.process, 0) != wait_timeout or job.api.wait_handle(child, 0) != wait_timeout:
            raise RouteFailure("Astra and Servo were not both running before the parent-exit check")
        # Terminate just the verified Astra handle while the outer test job remains open.
        if not job.api.terminate_process(parent.process, 1):
            raise ctypes.WinError(ctypes.get_last_error())
        if job.api.wait_handle(parent.process, 3000) != 0:
            raise RouteFailure("The isolated Astra parent did not exit")
        if job.api.wait_handle(child, 3000) != 0:
            raise RouteFailure("Servo remained alive after its Astra parent exited")
    finally:
        job.api.close(child)


def observe(job, exe, host, window_image, engine, reports, env, timeout, report, usage_title=False,
            parent_job=False):
    provenance = Provenance()
    watchdog_fired = Event()

    def expire():
        watchdog_fired.set()
        job.api.terminate_job(job.handle, 1)

    watchdog = Timer(timeout + 5 + (USAGE_TIMEOUT if usage_title else 0), expire)
    watchdog.daemon = True
    watchdog.start()
    try:
        hwnd = wait_for_frame(job, engine, reports, timeout, report)
        if reports is not None:
            required = ("original_page", "media_source", "source_buffer",
                        "media_source_object_url", "mse_h264", "mse_aac", "mse_vp8", "mse_opus")
            if not all(report["fixture"][key] for key in required):
                raise RouteFailure("The browser did not confirm the original page and required MSE capabilities")
            if not all(report["fixture"].get(key, True) for key in PLAYBACK_KEYS):
                raise RouteFailure("The browser did not append and play advancing AVC frames through MSE")
        else:
            if not runner.wait_for(lambda: firefox_profile_active(env), 2):
                raise RouteFailure("Firefox did not open a dedicated profile in the disposable environment")
            report["disposable_firefox_profile"] = True
        for _ in range(2):
            sample_job(job, provenance, exe, host, window_image, engine, hwnd)
            time.sleep(0.15)
        if engine == "mse":
            verify_servo_policies(job, hwnd, report)
        report["foreground_engine"] = window_image.name
        report["no_known_chromium_in_sampled_job"] = True
        if usage_title:
            check_usage_title(job, hwnd, report)

        if parent_job:
            verify_parent_job_close(job, hwnd, host)
        else:
            get_exit_code = runner.define(
                ctypes.WinDLL("kernel32", use_last_error=True), "GetExitCodeProcess",
                [w.HANDLE, ctypes.POINTER(w.DWORD)],
            )
            code = w.DWORD()
            if (not job.post_owned(hwnd, 0x0010) or not runner.wait_for(lambda: not job.pids(), 4)
                    or not get_exit_code(job.process.process, ctypes.byref(code)) or code.value != 0):
                raise RouteFailure("The standalone host and Astra did not exit cleanly")
    finally:
        watchdog.cancel()
        watchdog.join()
        report["provenance"] = provenance.report()
        report["watchdog_terminated_job"] = watchdog_fired.is_set()
    if watchdog_fired.is_set():
        raise RouteFailure("The test job watchdog ran before teardown could be verified")
    if parent_job:
        report["servo_exited_after_astra_termination"] = True
    else:
        report["graceful_exit"] = True


def run(exe, host, window_image, engine, url, reports, timeout, report, desktop, usage_title=False,
        parent_job=False):
    profile = runner.disposable_profile()
    try:
        env = environment(profile)
        (Path(env["LOCALAPPDATA"]) / "Temp").mkdir()
        env["HOMEDRIVE"] = profile.drive
        env["HOMEPATH"] = str(Path(env["USERPROFILE"])).removeprefix(profile.drive)
        argv = [str(exe), f"--webrust2-{engine}", url]
        with runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
            observe(job, exe, host, window_image, engine, reports, env, timeout, report,
                    usage_title=usage_title, parent_job=parent_job)
    finally:
        report["disposable_directory_removed"] = runner.remove_profile(profile)
    if not report["disposable_directory_removed"]:
        raise RouteFailure("The test could not remove its disposable directory")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True, help="absolute path to the candidate astra.exe")
    parser.add_argument("--engine", choices=("mse", "gecko"), required=True)
    parser.add_argument("--url", help="Gecko only. Supply a silent public YouTube or Twitch media URL.")
    parser.add_argument("--timeout", type=float, default=18, help="seconds for the window and local JavaScript")
    parser.add_argument("--usage-title", action="store_true", help="MSE only. Verify F8 usage readings and title restoration.")
    parser.add_argument("--playback", action="store_true", help="MSE only. Append and play synthetic AVC.")
    parser.add_argument("--parent-job", action="store_true",
                        help="MSE only. Verify Servo exits after abrupt termination of its isolated Astra parent.")
    parser.add_argument("--ffmpeg", type=Path, help="Local FFmpeg executable for --playback.")
    args = parser.parse_args()
    if sys.platform != "win32" or ctypes.sizeof(w.HANDLE) != 8:
        parser.error("use 64-bit Python on Windows")
    if not args.exe.is_absolute() or args.exe.name.lower() != "astra.exe" or not args.exe.is_file():
        parser.error("--exe must be an absolute path to an existing astra.exe")
    if not math.isfinite(args.timeout) or not 0 < args.timeout <= 45:
        parser.error("--timeout must be greater than zero and at most 45 seconds")
    if args.engine == "gecko" and (not args.url or MEDIA_URL.fullmatch(args.url) is None):
        parser.error("Gecko requires a direct public www.youtube.com watch or www.twitch.tv media URL")
    if args.engine == "mse" and args.url is not None:
        parser.error("MSE uses its own silent loopback fixture")
    if args.usage_title and args.engine != "mse":
        parser.error("--usage-title requires the MSE loopback fixture")
    if args.playback and args.engine != "mse":
        parser.error("--playback requires the MSE loopback fixture")
    if args.parent_job and args.engine != "mse":
        parser.error("--parent-job requires the MSE loopback fixture")
    if args.ffmpeg is not None and not args.playback:
        parser.error("--ffmpeg requires --playback")

    report = {"engine": args.engine, "desktop": "private_non_input", "status": "incomplete"}
    try:
        exe = args.exe.resolve(strict=True)
        report["astra_sha256"] = file_hash(exe)
        host = checked_host(exe, args.engine, report)
        window_image = checked_firefox(report) if args.engine == "gecko" else host
        clip = playback_clip(args.ffmpeg) if args.playback else None
        fixture = nullcontext((args.url, None)) if args.engine == "gecko" else loopback_fixture(clip)
        with fixture as (url, reports):
            run_on_desktop(lambda desktop: run(
                exe, host, window_image, args.engine, url, reports, args.timeout, report, desktop,
                usage_title=args.usage_title, parent_job=args.parent_job,
            ))
        report["status"] = "verified"
    except RouteFailure as error:
        report["error"] = str(error)
    except Exception as error:
        report["error_type"] = type(error).__name__
        if (winerror := getattr(error, "winerror", None)) is not None:
            report["winerror"] = winerror
    print(json.dumps(report, indent=2, sort_keys=True))
    return int(report["status"] != "verified")


if __name__ == "__main__":
    sys.exit(main())
