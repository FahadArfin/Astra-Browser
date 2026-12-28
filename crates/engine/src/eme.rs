//! Explicit, per-tab Encrypted Media Extensions diagnostics. The selected
//! top-level document and WebView2 determine which configurations are allowed.

use crate::{
    gpu_capabilities::{inspect_isolated, Probe},
    DocumentStamp,
};
use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;

const FAILED: &str = "WebView2 could not check encrypted media on the selected page.";

// Keep the inputs fixed and the results in the on-demand browser dialog.
// Only the separate component check creates a detached MediaKeys object.
const PROBE: &str = r#"(async (component) => {
    if (!isSecureContext) return {state: "insecure"};
    const policy = document.permissionsPolicy ?? document.featurePolicy;
    if (policy?.allowsFeature?.("encrypted-media") === false) return {state: "policy"};
    if (typeof navigator.requestMediaKeySystemAccess !== "function") return {state: "absent"};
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
    const baselineVideo = 'video/mp4; codecs="avc1.42E01E"';
    const fourK60 = {width: 3840, height: 2160, framerate: 60, bitrate: 18000000};
    const av1Video = {...fourK60, contentType: 'video/mp4; codecs="av01.0.13M.08"'};
    const hevcVideo = {...fourK60, contentType: 'video/mp4; codecs="hvc1.2.4.L153.B0"'};
    const hdAvcVideo = {
        contentType: 'video/mp4; codecs="avc1.64002A"',
        width: 1920, height: 1080, framerate: 60, bitrate: 6000000
    };
    const stereoAac = {
        contentType: 'audio/mp4; codecs="mp4a.40.2"',
        channels: "2", samplerate: 48000, bitrate: 128000
    };
    const profiles = {
        widevine: [
            ["widevineAvcAac", hdAvcVideo, "cenc", stereoAac],
            ["widevineAv1", av1Video, "cenc"],
            ["widevineHevc", hevcVideo, "cenc"]
        ],
        playready: [
            ["playreadyAvcAac", hdAvcVideo, "cenc", stereoAac],
            ["playreadyHevc", hevcVideo, "cenc"],
            ["playreadyHevcCbcs", hevcVideo, "cbcs"]
        ],
        clearkey: []
    };
    const capabilities = navigator.mediaCapabilities;
    const canEstimate = typeof capabilities?.decodingInfo === "function";
    const mediaSourceTypeChecks = new Map();
    const results = {state: "checked"};
    const streaming = {};

    function rejectsMediaSourceType(contentType) {
        if (!mediaSourceTypeChecks.has(contentType)) {
            let rejected = false;
            // Only an explicit rejection rules out an MSE estimate.
            try {
                rejected = globalThis.MediaSource?.isTypeSupported?.(contentType) === false;
            } catch {}
            mediaSourceTypeChecks.set(contentType, rejected);
        }
        return mediaSourceTypeChecks.get(contentType);
    }

    function initialEstimateStatus(video, audio) {
        if (!canEstimate) return "absent";
        if (rejectsMediaSourceType(video.contentType)) return "mse-video-unavailable";
        if (audio && rejectsMediaSourceType(audio.contentType)) return "mse-audio-unavailable";
        return "queued";
    }

    function matchesTrack(capabilities, contentType, encryptionScheme) {
        if (contentType === undefined) return (capabilities?.length ?? 0) === 0;
        return capabilities?.length === 1
            && capabilities[0].contentType === contentType
            && (encryptionScheme === undefined || capabilities[0].encryptionScheme === encryptionScheme);
    }

    function wasSelected(access, system, videoType, encryptionScheme, audioType) {
        const selected = access?.getConfiguration();
        return access?.keySystem === system
            && selected?.distinctiveIdentifier === restrictions.distinctiveIdentifier
            && selected.persistentState === restrictions.persistentState
            && selected.sessionTypes?.length === 1
            && selected.sessionTypes[0] === "temporary"
            && selected.initDataTypes?.length === 1
            && selected.initDataTypes[0] === "cenc"
            && matchesTrack(selected.videoCapabilities, videoType, encryptionScheme)
            && matchesTrack(selected.audioCapabilities, audioType, encryptionScheme);
    }

    function status(error) {
        switch (error?.name) {
            case "NotSupportedError": return "unsupported";
            case "SecurityError":
            case "NotAllowedError": return "denied";
            default: return "unknown";
        }
    }

    async function baselineAccess(system) {
        const access = await navigator.requestMediaKeySystemAccess(system, [{
            ...restrictions,
            initDataTypes: ["cenc"],
            videoCapabilities: [{contentType: baselineVideo}]
        }]);
        return wasSelected(access, system, baselineVideo) ? access : null;
    }

    async function baseline(system) {
        try {
            return await baselineAccess(system) ? "accepted" : "unknown";
        } catch (error) {
            return status(error);
        }
    }

    async function estimate(system, video, encryptionScheme, audio) {
        try {
            const configuration = {
                type: "media-source",
                video,
                keySystemConfiguration: {
                    ...restrictions,
                    keySystem: system,
                    initDataType: "cenc",
                    video: {encryptionScheme}
                }
            };
            if (audio) {
                configuration.audio = audio;
                configuration.keySystemConfiguration.audio = {encryptionScheme};
            }
            const info = await capabilities.decodingInfo(configuration);
            if (info.supported === false) return {status: "unsupported"};
            if (info.supported === true &&
                wasSelected(info.keySystemAccess, system, video.contentType, encryptionScheme, audio?.contentType)) {
                return {
                    status: "accepted",
                    smooth: typeof info.smooth === "boolean" ? info.smooth : null,
                    powerEfficient: typeof info.powerEfficient === "boolean" ? info.powerEfficient : null
                };
            }
            return {status: "unknown"};
        } catch (error) {
            return {status: status(error)};
        }
    }

    const deadline = performance.now() + 3000;
    let expired = false;
    let timer;
    const timeout = new Promise(resolve => {
        timer = setTimeout(() => {
            expired = true;
            resolve();
        }, 3000);
    });

    if (component !== null) {
        const componentResult = {state: "component", stage: "configuration", status: "timeout"};
        const activeMedia = () => {
            for (const tag of ["video", "audio"]) {
                const elements = document.getElementsByTagName(tag);
                for (let i = 0; i < elements.length; i++) {
                    if (!elements[i].paused && !elements[i].ended) return true;
                }
            }
            return false;
        };
        const check = async () => {
            try {
                if (activeMedia()) {
                    componentResult.status = "deferred";
                    return;
                }
                if (performance.now() >= deadline) return;
                const access = await baselineAccess(systems[component]);
                if (expired || performance.now() >= deadline) return;
                if (!access) {
                    componentResult.status = "unknown";
                    return;
                }
                if (activeMedia()) {
                    componentResult.status = "deferred";
                    return;
                }
                if (performance.now() >= deadline) return;
                componentResult.stage = "initialization";
                // Drop the detached result immediately. Never attach it or create a session.
                const initialized = (await access.createMediaKeys()) instanceof MediaKeys;
                if (!expired && performance.now() < deadline) {
                    componentResult.status = initialized ? "initialized" : "unknown";
                }
            } catch (error) {
                if (!expired && performance.now() < deadline) {
                    componentResult.status = componentResult.stage === "initialization" &&
                        error?.name === "QuotaExceededError" ? "quota" : status(error);
                }
            }
        };
        await Promise.race([check(), timeout]);
        clearTimeout(timer);
        return componentResult;
    }

    // Allow one native capability request per key system. Stop scheduling
    // queued profiles at the deadline because the browser APIs cannot abort.
    const checks = Object.entries(systems).map(async ([name, system]) => {
        for (const [key, video, , audio] of profiles[name]) {
            streaming[key] = {status: initialEstimateStatus(video, audio)};
        }
        results[name] = "timeout";
        const baselineStatus = await baseline(system);
        if (expired) return;
        results[name] = baselineStatus;
        // Honor an explicit access denial without retrying the key system
        // with another profile. Unsupported codec configurations can differ.
        let accessDenied = baselineStatus === "denied";
        for (const [key, video, encryptionScheme, audio] of profiles[name]) {
            if (streaming[key].status !== "queued") continue;
            if (accessDenied) {
                streaming[key] = {status: "skipped-after-denial"};
                continue;
            }
            streaming[key] = {status: "timeout"};
            const outcome = await estimate(system, video, encryptionScheme, audio);
            if (expired) return;
            streaming[key] = outcome;
            accessDenied = outcome.status === "denied";
        }
    });
    await Promise.race([Promise.all(checks), timeout]);
    clearTimeout(timer);
    return {...results, streaming};
})"#;

#[derive(Clone, Copy)]
pub enum Component {
    Widevine,
    PlayReady,
    ClearKey,
}

fn configuration_status(value: &Value) -> &'static str {
    match value.as_str() {
        Some("accepted") => "Configuration accepted",
        Some("unsupported") => "Configuration unavailable",
        Some("denied") => "Access denied",
        Some("skipped-after-denial") => "Skipped after key system access was denied",
        Some("absent") => "Decoding estimates unavailable",
        Some("mse-video-unavailable") => "Video type unsupported in Media Source",
        Some("mse-audio-unavailable") => "Audio type unsupported in Media Source",
        Some("queued") => "Time limit reached before check started",
        Some("timeout") => "Timed out",
        _ => "Unknown",
    }
}

fn estimate_flag(value: &Value) -> &'static str {
    match value.as_bool() {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown",
    }
}

fn append_estimates(text: &mut String, streaming: &Value, rows: &[(&str, &str)]) {
    for &(key, name) in rows {
        let row = &streaming[key];
        let status = configuration_status(&row["status"]);
        text.push_str(&format!("\n{name}    {status}"));
        if row["status"].as_str() == Some("accepted") {
            text.push_str(&format!(
                "\n  Smooth {}    Power efficient {}",
                estimate_flag(&row["smooth"]),
                estimate_flag(&row["powerEfficient"]),
            ));
        }
    }
}

fn checked_result(reply: &Value) -> Result<&Value, &'static str> {
    if reply.get("exceptionDetails").is_some() {
        return Err(FAILED);
    }
    let result = &reply["result"]["value"];
    match result["state"].as_str() {
        Some("insecure") => Err("Encrypted media requires a secure page. Try HTTPS."),
        Some("policy") => Err("This page’s permissions policy blocks encrypted media."),
        Some("absent") => Err("WebView2 does not expose the EME API on this page."),
        _ => Ok(result),
    }
}

fn report(reply: &Value) -> String {
    let result = match checked_result(reply) {
        Ok(result) if result["state"].as_str() == Some("checked") => result,
        Ok(_) => return FAILED.into(),
        Err(message) => return message.into(),
    };
    let mut text = String::from(
        "Selected page · Temporary sessions only\n\
         Persistent state and distinctive identifiers are disallowed for all checks.\n\n\
         Baseline · H.264 in MP4 · CENC initialization data",
    );
    for (key, name) in [
        ("widevine", "Widevine"),
        ("playready", "PlayReady (recommendation)"),
        ("clearkey", "Clear Key"),
    ] {
        let status = configuration_status(&result[key]);
        text.push_str(&format!("\n{name}    {status}"));
    }
    let streaming = &result["streaming"];
    text.push_str(
        "\n\n1080p60 MP4 estimates · Media Source Extensions\n\
         H.264 High at 6 Mb/s · Stereo AAC-LC at 128 kb/s · cenc",
    );
    append_estimates(
        &mut text,
        streaming,
        &[
            ("widevineAvcAac", "Widevine"),
            ("playreadyAvcAac", "PlayReady"),
        ],
    );
    text.push_str("\n\n4K60 MP4 video estimates · Media Source Extensions · 18 Mb/s");
    append_estimates(
        &mut text,
        streaming,
        &[
            ("widevineAv1", "Widevine · AV1 · cenc"),
            ("widevineHevc", "Widevine · HEVC Main 10 · cenc"),
            ("playreadyHevc", "PlayReady · HEVC Main 10 · cenc"),
            ("playreadyHevcCbcs", "PlayReady · HEVC Main 10 · cbcs"),
        ],
    );
    text.push_str(
        "\n\nResults apply to these configurations on this page. A service may \
         require other profiles, permissions or output protection. The check opens no sessions, \
         requests no licenses and cannot confirm protected playback or hardware decoding.",
    );
    text
}

fn component_report(reply: &Value) -> String {
    let result = match checked_result(reply) {
        Ok(result) if result["state"].as_str() == Some("component") => result,
        Ok(_) => return FAILED.into(),
        Err(message) => return message.into(),
    };
    let stage = match result["stage"].as_str() {
        Some("configuration") => "Temporary H.264/MP4 configuration",
        Some("initialization") => "Component initialization",
        _ => return FAILED.into(),
    };
    let status = match (result["stage"].as_str(), result["status"].as_str()) {
        (Some("configuration"), Some("deferred")) => {
            return "Pause playback on the selected page to check this component.".into();
        }
        (Some("initialization"), Some("initialized")) => "MediaKeys created",
        (Some("initialization"), Some("quota")) => "Resource limit reached",
        (Some("initialization"), Some("unsupported")) => "Initialization unavailable",
        _ => configuration_status(&result["status"]),
    };
    format!(
        "{stage}    {status}\n\n\
         This check allows only temporary sessions and disallows persistent state and distinctive \
         identifiers. It starts no sessions and requests no licenses. Protected playback requires \
         a separate test."
    )
}

/// Test one component on demand without starting playback or opening a session.
pub fn inspect_component(
    core: &ICoreWebView2,
    document: DocumentStamp,
    component: Component,
    cb: impl FnOnce(String) + 'static,
) {
    let system = match component {
        Component::Widevine => "widevine",
        Component::PlayReady => "playready",
        Component::ClearKey => "clearkey",
    };
    inspect_isolated(
        core,
        Probe {
            world: "AstraEncryptedMediaCheck",
            expression: format!(r#"{PROBE}("{system}")"#).into(),
            document: Some(document),
            report: component_report,
            failed: FAILED,
            timeout: "The WebView2 encrypted media component check timed out.",
        },
        cb,
    );
}

/// Run only on demand on the tab's WebView2 STA.
pub fn inspect(core: &ICoreWebView2, cb: impl FnOnce(String) + 'static) {
    inspect_isolated(
        core,
        Probe {
            world: "AstraEncryptedMediaCheck",
            expression: format!("{PROBE}(null)").into(),
            document: None,
            report,
            failed: FAILED,
            timeout: "The WebView2 encrypted media check timed out.",
        },
        cb,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn partial_results_are_independent_and_unknown_values_are_redacted() {
        let text = report(&json!({"result": {"value": {
            "state": "checked", "widevine": "accepted", "playready": "timeout",
            "clearkey": "example.org"
        }}}));
        assert!(text.contains("Widevine    Configuration accepted"));
        assert!(text.contains("PlayReady (recommendation)    Timed out"));
        assert!(text.contains("Clear Key    Unknown"));
        assert!(!text.contains("example.org"));
        assert!(text.contains("cannot confirm protected playback"));
    }

    #[test]
    fn policy_and_protocol_failures_do_not_imply_missing_components() {
        let blocked = json!({"result": {"value": {"state": "policy"}}});
        assert!(report(&blocked).contains("permissions policy"));
        assert_eq!(report(&Value::Null), FAILED);
        assert_eq!(
            report(&json!({
                "exceptionDetails": {}, "result": {"value": {"state": "checked"}}
            })),
            FAILED
        );
    }

    #[test]
    fn component_report_distinguishes_initialization_from_configuration() {
        let reply = |stage, status| {
            json!({"result": {"value": {
                "state": "component", "stage": stage, "status": status
            }}})
        };
        let initialized = component_report(&reply("initialization", "initialized"));
        assert!(initialized.contains("Component initialization    MediaKeys created"));
        assert!(initialized.contains("Protected playback requires a separate test"));
        assert!(
            !component_report(&reply("configuration", "initialized")).contains("MediaKeys created")
        );
        assert!(
            component_report(&reply("initialization", "quota")).contains("Resource limit reached")
        );
        assert!(component_report(&reply("configuration", "deferred")).contains("Pause playback"));
        assert!(
            !component_report(&reply("initialization", "private error")).contains("private error")
        );
    }
}
