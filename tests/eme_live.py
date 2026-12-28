"""Compare Astra's native EME report with capability negotiation on loopback.

    python -B tests/eme_live.py --exe target/release/astra.exe --out out/eme-live

Uses a disposable profile and an interactive Windows desktop. The loopback
fixture negotiates the baseline and all reported encrypted streaming profiles.
It also queries the output policy of available Widevine and PlayReady components.
A separate Clear Key fixture checks a detached temporary session with a built-in
test key and a local license response. These checks play no encrypted media.
"""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
from threading import Lock, Thread

from media_controls import DIALOG_TEXT, MediaBrowser
from performance_settings import START_FRESH
from smoke import SmokeFailure, WM_CLOSE
from wizard import disposable_workspace


REPORT_TITLE = "Encrypted media capabilities"
COMPONENT_TITLE = "Encrypted media component check"
COMPONENT_PICKER = "Check an encrypted media component"
BASELINES = {
    "widevine": "Widevine",
    "playready": "PlayReady (recommendation)",
    "clearkey": "Clear Key",
}
COMPONENT_DIALOGS = {
    "clearkey": "Clear Key component check",
    "widevine": "Widevine component check",
    "playready": "PlayReady component check",
}
POLICY_COMPONENTS = ("widevine", "playready")
OUTPUT_STATUS_TEXT = {
    "usable": "Policy satisfied",
    "output-restricted": "Output restricted",
    "output-downscaled": "Output downscaled",
    "status-pending": "Status pending",
    "unsupported": "Policy query unavailable",
    "denied": "Access denied",
    "skipped": "Skipped after policy access was denied",
    "absent": "Output policy API unavailable",
    "unknown": "Unknown",
}
STATUS_TEXT = {
    "accepted": "Configuration accepted",
    "unsupported": "Configuration unavailable",
    "denied": "Access denied",
}
ESTIMATE_STATUS_TEXT = {
    **STATUS_TEXT,
    "skipped-after-denial": "Skipped after key system access was denied",
    "absent": "Decoding estimates unavailable",
    "mse-video-unavailable": "Video type unsupported in Media Source",
    "mse-audio-unavailable": "Audio type unsupported in Media Source",
    "unknown": "Unknown",
}
ESTIMATE_SECTIONS = {
    "1080p60 MP4 estimates · Media Source Extensions\n"
    "H.264 High at 6 Mb/s · Stereo AAC-LC at 128 kb/s · cenc": {
        "widevine-avc-aac": "Widevine",
        "playready-avc-aac": "PlayReady",
    },
    "4K60 MP4 video estimates · Media Source Extensions · 18 Mb/s": {
        "widevine-av1": "Widevine · AV1 · cenc",
        "widevine-hevc": "Widevine · HEVC Main 10 · cenc",
        "playready-hevc": "PlayReady · HEVC Main 10 · cenc",
        "playready-hevc-cbcs": "PlayReady · HEVC Main 10 · cbcs",
    },
}
POLICY_TEXT = "This page’s permissions policy blocks encrypted media."

PAGE = b"""<!doctype html><meta charset="utf-8"><title>{title}</title>
<p>Local encrypted media capability fixture</p><script src="/eme.js" defer></script>"""
PROBE = b"""(async () => {
    const policy = document.permissionsPolicy ?? document.featurePolicy;
    const result = {
        secure: isSecureContext,
        allowed: policy?.allowsFeature?.("encrypted-media") ?? null,
        exposed: typeof navigator.requestMediaKeySystemAccess === "function"
    };
    if (result.secure && result.allowed !== false && result.exposed) {
        result.systems = {};
        result.estimates = {};
        const baselineType = 'video/mp4; codecs="avc1.42E01E"';
        const systems = {
            widevine: "com.widevine.alpha",
            playready: "com.microsoft.playready.recommendation",
            clearkey: "org.w3.clearkey"
        };

        const restrictions = {
            distinctiveIdentifier: "not-allowed",
            persistentState: "not-allowed",
            sessionTypes: ["temporary"]
        };
        const mp4Video = (codec, width, height, bitrate) => ({
            contentType: 'video/mp4; codecs="' + codec + '"', width, height, bitrate, framerate: 60
        });
        const avc = mp4Video("avc1.64002A", 1920, 1080, 6000000);
        const av1 = mp4Video("av01.0.13M.08", 3840, 2160, 18000000);
        const hevc = mp4Video("hvc1.2.4.L153.B0", 3840, 2160, 18000000);
        const aac = {
            contentType: 'audio/mp4; codecs="mp4a.40.2"',
            channels: "2", samplerate: 48000, bitrate: 128000
        };
        const profiles = {
            widevine: [
                ["widevine-avc-aac", avc, "cenc", aac],
                ["widevine-av1", av1, "cenc"],
                ["widevine-hevc", hevc, "cenc"]
            ],
            playready: [
                ["playready-avc-aac", avc, "cenc", aac],
                ["playready-hevc", hevc, "cenc"],
                ["playready-hevc-cbcs", hevc, "cbcs"]
            ],
            clearkey: []
        };

        function errorStatus(error) {
            if (error?.name === "NotSupportedError") return "unsupported";
            if (["SecurityError", "NotAllowedError"].includes(error?.name)) return "denied";
            return "unknown";
        }

        function matchesTracks(selected, expected, scheme) {
            if (!expected) return (selected?.length ?? 0) === 0;
            return selected?.length === 1 && selected[0].contentType === expected &&
                (scheme === undefined || selected[0].encryptionScheme === scheme);
        }

        function matchesAccess(access, system, videoType, audioType, scheme, initDataType = "cenc") {
            if (access?.keySystem !== system) return false;
            const selected = access.getConfiguration();
            return selected.distinctiveIdentifier === "not-allowed" &&
                selected.persistentState === "not-allowed" &&
                selected.sessionTypes?.length === 1 && selected.sessionTypes[0] === "temporary" &&
                selected.initDataTypes?.length === 1 && selected.initDataTypes[0] === initDataType &&
                matchesTracks(selected.videoCapabilities, videoType, scheme) &&
                matchesTracks(selected.audioCapabilities, audioType, scheme);
        }

        async function baseline(system, initDataType = "cenc") {
            try {
                const access = await navigator.requestMediaKeySystemAccess(system, [{
                    ...restrictions,
                    initDataTypes: [initDataType],
                    videoCapabilities: [{contentType: baselineType}]
                }]);
                return matchesAccess(access, system, baselineType, undefined, undefined, initDataType)
                    ? access : "unexpected-configuration";
            } catch (error) {
                return errorStatus(error);
            }
        }

        async function checkClearKey() {
            const access = await baseline(systems.clearkey, "keyids");
            if (typeof access === "string") return access;
            let keys;
            try {
                keys = await access.createMediaKeys();
                if (!(keys instanceof MediaKeys)) return "initialization-unknown";
            } catch (error) {
                return error?.name === "QuotaExceededError" ? "quota" : "initialization-" + errorStatus(error);
            }

            const kid = "ICEiIyQlJicoKSorLC0uLw";
            const key = "MDEyMzQ1Njc4OTo7PD0-Pw";
            const encode = value => new TextEncoder().encode(JSON.stringify(value));
            let session;
            let started = false;
            try {
                session = keys.createSession("temporary");
                const message = new Promise(resolve => session.addEventListener("message", resolve, {once: true}));
                await session.generateRequest("keyids", encode({kids: [kid]}));
                started = true;
                const event = await message;
                const request = JSON.parse(new TextDecoder().decode(event.message));
                if (event.messageType !== "license-request" || request?.type !== "temporary" ||
                    JSON.stringify(request.kids) !== JSON.stringify([kid])) return "unexpected-request";

                const statusChanged = new Promise(resolve => {
                    session.addEventListener("keystatuseschange", resolve, {once: true});
                });
                await session.update(encode({type: "temporary", keys: [{kid, kty: "oct", k: key}]}));
                if (session.keyStatuses.size === 0) await statusChanged;
                const entries = Array.from(session.keyStatuses, ([id, status]) => [
                    btoa(String.fromCharCode(...new Uint8Array(id))).replace(/=+$/, ""), status
                ]);
                if (JSON.stringify(entries) !== JSON.stringify([[kid, "usable"]])) return "key-unusable";
                return "session-usable";
            } catch (error) {
                if (error?.name === "QuotaExceededError") return "session-quota";
                return "session-" + errorStatus(error);
            } finally {
                if (started) {
                    await session.close();
                    await session.closed;
                }
            }
        }

        async function readOutputPolicy(system) {
            const access = await baseline(system);
            if (typeof access === "string") return {configuration: access};

            let keys;
            try {
                keys = await access.createMediaKeys();
                if (!(keys instanceof MediaKeys)) return {initialization: "unknown"};
            } catch (error) {
                return {initialization: error?.name === "QuotaExceededError" ? "quota" : errorStatus(error)};
            }

            const outcomes = {};
            for (const version of ["1.4", "2.2"]) {
                if (typeof keys.getStatusForPolicy !== "function") {
                    outcomes[version] = "absent";
                } else if (outcomes["1.4"] === "denied") {
                    outcomes[version] = "skipped";
                } else {
                    try {
                        const value = await keys.getStatusForPolicy({minHdcpVersion: version});
                        outcomes[version] = ["usable", "output-restricted", "output-downscaled", "status-pending"]
                            .includes(value) ? value : "unknown";
                    } catch (error) {
                        outcomes[version] = errorStatus(error);
                    }
                }
            }
            return {outcomes};
        }

        function rejectsTrack(track) {
            try {
                return globalThis.MediaSource?.isTypeSupported?.(track.contentType) === false;
            } catch {
                return false;
            }
        }

        async function estimate(system, video, scheme, audio, denied) {
            const capabilities = navigator.mediaCapabilities;
            if (typeof capabilities?.decodingInfo !== "function") return {status: "absent"};
            if (rejectsTrack(video)) return {status: "mse-video-unavailable"};
            if (audio && rejectsTrack(audio)) return {status: "mse-audio-unavailable"};
            if (denied) return {status: "skipped-after-denial"};

            const configuration = {
                type: "media-source", video,
                keySystemConfiguration: {
                    ...restrictions, keySystem: system, initDataType: "cenc",
                    video: {encryptionScheme: scheme}
                }
            };
            if (audio) {
                configuration.audio = audio;
                configuration.keySystemConfiguration.audio = {encryptionScheme: scheme};
            }
            try {
                const info = await capabilities.decodingInfo(configuration);
                if (info.supported === false) return {status: "unsupported"};
                if (info.supported !== true || !matchesAccess(
                    info.keySystemAccess, system, video.contentType, audio?.contentType, scheme
                )) return {status: "unknown"};
                return {
                    status: "accepted", smooth: info.smooth ?? null,
                    powerEfficient: info.powerEfficient ?? null
                };
            } catch (error) {
                return {status: errorStatus(error)};
            }
        }

        if (location.pathname === "/components") {
            result.component = await checkClearKey();
        } else if (location.pathname === "/output-policy") {
            result.outputPolicy = {};
            for (const name of ["widevine", "playready"]) {
                result.outputPolicy[name] = await readOutputPolicy(systems[name]);
            }
        } else {
            await Promise.all(Object.entries(systems).map(async ([name, system]) => {
                const access = await baseline(system);
                result.systems[name] = typeof access === "string" ? access : "accepted";
                let denied = result.systems[name] === "denied";
                for (const [profile, video, scheme, audio] of profiles[name]) {
                    const outcome = await estimate(system, video, scheme, audio, denied);
                    result.estimates[profile] = outcome;
                    denied ||= outcome.status === "denied";
                }
            }));
        }
    }
    await fetch(location.pathname, {
        method: "POST", headers: {"Content-Type": "application/json"}, body: JSON.stringify(result)
    });
})();"""

TITLES = {
    "/allowed": "Astra EME allowed fixture",
    "/blocked": "Astra EME blocked fixture",
    "/components": "Astra EME Clear Key fixture",
    "/output-policy": "Astra EME output policy fixture",
}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/eme.js":
            self.respond(PROBE, "text/javascript; charset=utf-8")
        elif self.path in TITLES:
            body = PAGE.replace(b"{title}", TITLES[self.path].encode("ascii"))
            self.respond(body, "text/html; charset=utf-8")
        else:
            self.send_error(404)

    def respond(self, body, content_type):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if self.path in TITLES:
            policy = "encrypted-media=()" if self.path == "/blocked" else "encrypted-media=(self)"
            self.send_header("Permissions-Policy", policy)
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'self'; connect-src 'self'")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if self.path not in TITLES:
            self.send_error(404)
            return
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 4096:
                raise ValueError("Unexpected report size")
            value = json.loads(self.rfile.read(size))
            if not isinstance(value, dict):
                raise ValueError("Expected an object")
        except (ValueError, UnicodeError):
            self.send_error(400)
            return
        with self.server.report_lock:
            self.server.reports[self.path] = value
        self.send_response(204)
        self.end_headers()

    def do_CONNECT(self):
        self.send_error(403)

    def log_message(self, *_):
        pass


@contextmanager
def fixture():
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.report_lock = Lock()
        server.reports = {}
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def observe(browser, frame, server, path, *, component=None):
    url = f"http://127.0.0.1:{server.server_port}{path}"
    title = TITLES[path]

    def read_page():
        with server.report_lock:
            return server.reports.get(path)

    browser.navigate(frame, url)
    page = browser.wait(f"capability response from {title}", read_page)
    browser.wait(f"native title for {title}", lambda: browser.state(frame) == (f"{title} — Astra", url))
    return page, read_report(browser, frame, title, component=component)


def read_report(browser, frame, page_title, *, component=None):
    menu_title = COMPONENT_TITLE if component else REPORT_TITLE
    browser.open_media_controls(frame)
    browser.choose("Control media on a tab", page_title, single=True)
    browser.choose("Media controls", f"{menu_title}…")
    if component:
        browser.choose(COMPONENT_PICKER, BASELINES[component])
    dialog = browser.dialog(COMPONENT_DIALOGS[component] if component else REPORT_TITLE)
    text = browser.edit_text(browser.control(dialog, DIALOG_TEXT)).strip()
    browser.post(dialog, WM_CLOSE)
    browser.wait("EME dialog to close", lambda: dialog not in browser.owned_windows())
    return text


def verify_allowed(page, text):
    if page.get("secure") is not True or page.get("allowed") is not True:
        raise SmokeFailure("The allowed fixture did not receive a secure context with EME permission")
    if page.get("exposed") is False:
        if text != "WebView2 does not expose the EME API on this page.":
            raise SmokeFailure("The native report disagreed with the unavailable EME API")
        return None
    systems = page.get("systems")
    if page.get("exposed") is not True or not isinstance(systems, dict) or systems.keys() != BASELINES.keys():
        raise SmokeFailure("The fixture did not return all three EME capability outcomes")
    if "Selected page · Temporary sessions only" not in text or "cannot confirm protected playback" not in text:
        raise SmokeFailure("The native report omitted the EME checks' scope")
    normalized = "\n".join(text.splitlines())
    _, _, after_heading = normalized.partition("Baseline · H.264 in MP4 · CENC initialization data\n")
    lines = after_heading.partition("\n\n")[0].splitlines()
    for name, label in BASELINES.items():
        outcome = STATUS_TEXT.get(systems[name])
        if outcome is None or f"{label}    {outcome}" not in lines:
            raise SmokeFailure(f"The native report and independent negotiation did not agree for {label}")
    return systems


def verify_estimates(estimates, text):
    profile_names = {name for rows in ESTIMATE_SECTIONS.values() for name in rows}
    if not isinstance(estimates, dict) or estimates.keys() != profile_names:
        raise SmokeFailure("The fixture did not return all six encrypted streaming estimates")

    normalized = "\n".join(text.splitlines())
    for heading, rows in ESTIMATE_SECTIONS.items():
        expected = []
        for name, label in rows.items():
            outcome = estimates[name]
            if not isinstance(outcome, dict) or not isinstance(outcome.get("status"), str):
                raise SmokeFailure(f"Invalid loopback estimate for {name}: {outcome!r}")
            status = ESTIMATE_STATUS_TEXT.get(outcome["status"])
            if status is None:
                raise SmokeFailure(f"Unexpected loopback estimate for {name}: {outcome!r}")
            expected.append(f"{label}    {status}")
            if outcome["status"] == "accepted":
                flags = []
                for field in ("smooth", "powerEfficient"):
                    value = outcome.get(field)
                    if field not in outcome or (value is not None and not isinstance(value, bool)):
                        raise SmokeFailure(f"Invalid {field} estimate for {name}: {outcome!r}")
                    flags.append({True: "Yes", False: "No", None: "Unknown"}[value])
                expected.append(f"  Smooth {flags[0]}    Power efficient {flags[1]}")

        _, separator, after_heading = normalized.partition(f"\n\n{heading}\n")
        actual = after_heading.partition("\n\n")[0].splitlines()
        if not separator or actual != expected:
            raise SmokeFailure(
                f"Encrypted streaming estimates disagreed for {heading.splitlines()[0]!r}. "
                f"Expected {expected!r}. Read {actual!r}"
            )


def verify_component(page, text):
    if page.get("secure") is not True or page.get("allowed") is not True:
        raise SmokeFailure("The Clear Key fixture did not have EME permission")
    if page.get("exposed") is False:
        if text != "WebView2 does not expose the EME API on this page.":
            raise SmokeFailure("The component report disagreed with the unavailable EME API")
        return
    outcome = page.get("component")
    expected = {
        "session-usable": "Temporary Clear Key session    Test key accepted and session closed",
        "session-quota": "Temporary Clear Key session    Resource limit reached",
        "session-unsupported": "Temporary Clear Key session    Temporary session unavailable",
        "session-denied": "Temporary Clear Key session    Access denied",
        "quota": "Component initialization    Resource limit reached",
        "initialization-unsupported": "Component initialization    Initialization unavailable",
        "initialization-denied": "Component initialization    Access denied",
        "initialization-unknown": "Component initialization    Unknown",
        "unsupported": "Temporary Clear Key configuration    Configuration unavailable",
        "denied": "Temporary Clear Key configuration    Access denied",
    }.get(outcome)
    if expected is None or expected != text.partition("\n")[0].rstrip("\r"):
        raise SmokeFailure(f"Clear Key component check disagreed with WebView2's {outcome!r}: {text!r}")
    if "The license exchange is local" not in text or "Protected playback requires a separate test" not in text:
        raise SmokeFailure("The component check omitted the scope of its result")


def verify_output_policy(page, component, text):
    if page.get("secure") is not True or page.get("allowed") is not True:
        raise SmokeFailure("The output policy fixture did not have EME permission")
    if page.get("exposed") is False:
        if text != "WebView2 does not expose the EME API on this page.":
            raise SmokeFailure("The output policy report disagreed with the unavailable EME API")
        return False

    report = page.get("outputPolicy", {}).get(component)
    if not isinstance(report, dict):
        raise SmokeFailure(f"The fixture omitted the {component} output policy result")
    lines = text.splitlines()
    outcomes = report.get("outcomes")
    if outcomes is None:
        if "configuration" in report:
            stage = "Temporary H.264/MP4 configuration"
            status = {
                "unsupported": "Configuration unavailable", "denied": "Access denied",
                "unknown": "Unknown", "unexpected-configuration": "Unknown",
            }.get(report["configuration"])
        else:
            stage = "Component initialization"
            status = {
                "unsupported": "Initialization unavailable", "denied": "Access denied",
                "unknown": "Unknown", "quota": "Resource limit reached",
            }.get(report.get("initialization"))
        if status is None or lines[:1] != [f"{stage}    {status}"] or "HDCP" in text:
            raise SmokeFailure(f"{component} initialization result disagreed with loopback: {report!r}, {text!r}")
        return False

    if not isinstance(outcomes, dict) or set(outcomes) != {"1.4", "2.2"}:
        raise SmokeFailure(f"Invalid {component} output policy outcomes: {outcomes!r}")
    expected = ["Component initialization    MediaKeys created", "",
                "Minimum output protection · Component policy check"]
    for version in ("1.4", "2.2"):
        status = OUTPUT_STATUS_TEXT.get(outcomes[version])
        if status is None:
            raise SmokeFailure(f"Unknown {component} HDCP {version} outcome: {outcomes[version]!r}")
        expected.append(f"HDCP {version}    {status}")
    if lines[:len(expected)] != expected or "Protected playback requires a separate test" not in text:
        raise SmokeFailure(f"{component} output policy report disagreed with loopback: {outcomes!r}, {text!r}")
    return any(value in {"usable", "output-restricted", "output-downscaled"} for value in outcomes.values())


def verify(args, report):
    with disposable_workspace() as workspace, fixture() as server:
        browser = MediaBrowser(args.exe, workspace / "data", args.out, server.server_port, args.timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.wait("Astra browser frame", lambda: next(iter(browser.frames()), None))
            page, text = observe(browser, frame, server, "/allowed")
            report["allowed_report"] = text
            report["baseline"] = verify_allowed(page, text)
            if report["baseline"] is not None:
                report["streaming_estimates"] = page.get("estimates")
                verify_estimates(report["streaming_estimates"], text)

            page, text = observe(browser, frame, server, "/blocked")
            report["blocked_report"] = text
            if page.get("secure") is not True or page.get("allowed") is not False or text != POLICY_TEXT:
                raise SmokeFailure("The native dialog did not report the loopback Permissions-Policy denial")
            report["blocked_component_report"] = read_report(browser, frame, TITLES["/blocked"], component="clearkey")
            if report["blocked_component_report"] != POLICY_TEXT:
                raise SmokeFailure("The component check did not honor the loopback Permissions-Policy denial")

            page, text = observe(browser, frame, server, "/components", component="clearkey")
            report["clearkey_component"] = page.get("component")
            report["clearkey_component_report"] = text
            verify_component(page, text)
            report["clearkey_temporary_session_verified"] = page.get("component") == "session-usable"

            page, widevine = observe(browser, frame, server, "/output-policy", component="widevine")
            playready = read_report(browser, frame, TITLES["/output-policy"], component="playready")
            report["output_policy_probe"] = page.get("outputPolicy")
            report["output_policy_reports"] = {"widevine": widevine, "playready": playready}
            report["output_policy_observed"] = [
                component for component in POLICY_COMPONENTS
                if verify_output_policy(page, component, report["output_policy_reports"][component])
            ]
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=25)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Provide an existing Windows Astra executable and a finite positive timeout")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {"executable": str(args.exe), "sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    try:
        verify(args, report)
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr)
    else:
        report["status"] = "passed"
        accepted = [name for name, result in (report["baseline"] or {}).items() if result == "accepted"]
        report["accepted_temporary_configurations"] = accepted
        print("PASS  Native EME capability and policy reports agreed with WebView2")
        print("Accepted temporary configurations: " + (", ".join(accepted) or "none observed"))
        if "streaming_estimates" in report:
            print("Compared six encrypted streaming estimates with WebView2")
        if report["clearkey_temporary_session_verified"]:
            print("Clear Key accepted a test key and closed a detached temporary session")
        print("Conclusive output policy responses: " + (", ".join(report["output_policy_observed"]) or "none observed"))
    (args.out / "eme-live-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
