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
// Its Clear Key branch uses a temporary session with a public test key.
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

    function wasSelected(access, system, initDataType, videoType, encryptionScheme, audioType) {
        const selected = access?.getConfiguration();
        return access?.keySystem === system
            && selected?.distinctiveIdentifier === restrictions.distinctiveIdentifier
            && selected.persistentState === restrictions.persistentState
            && selected.sessionTypes?.length === 1
            && selected.sessionTypes[0] === "temporary"
            && selected.initDataTypes?.length === 1
            && selected.initDataTypes[0] === initDataType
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

    async function baselineAccess(system, initDataType = "cenc") {
        const access = await navigator.requestMediaKeySystemAccess(system, [{
            ...restrictions,
            initDataTypes: [initDataType],
            videoCapabilities: [{contentType: baselineVideo}]
        }]);
        return wasSelected(access, system, initDataType, baselineVideo) ? access : null;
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
                wasSelected(info.keySystemAccess, system, "cenc", video.contentType, encryptionScheme, audio?.contentType)) {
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
    const withinDeadline = () => !expired && performance.now() < deadline;

    async function checkOutputPolicy(keys, report, activeMedia) {
        const policies = [["hdcp14", "1.4"], ["hdcp22", "2.2"]];
        let accessDenied = false;
        for (const [name] of policies) report[name] = "queued";
        for (const [name, minHdcpVersion] of policies) {
            if (!withinDeadline()) return;
            if (accessDenied) {
                report[name] = "skipped-after-denial";
                continue;
            }
            if (activeMedia()) {
                report[name] = "deferred";
                continue;
            }
            if (typeof keys.getStatusForPolicy !== "function") {
                report[name] = "absent";
                continue;
            }
            report[name] = "timeout";
            let outcome;
            try {
                const response = await keys.getStatusForPolicy({minHdcpVersion});
                outcome = ["usable", "output-restricted", "output-downscaled", "status-pending"]
                    .includes(response) ? response : "unknown";
            } catch (error) {
                outcome = status(error);
            }
            if (!withinDeadline()) return;
            report[name] = outcome;
            accessDenied = outcome === "denied";
        }
    }

    async function checkClearKeySession(keys) {
        // Public test data for this detached session. The request is answered
        // locally and only if it asks for this exact key ID.
        const kid = "AAECAwQFBgcICQoLDA0ODw";
        const key = "EBESExQVFhcYGRobHB0eHw";
        const keyId = Uint8Array.from(atob(kid), byte => byte.charCodeAt(0));
        const encoder = new TextEncoder();
        const encode = value => encoder.encode(JSON.stringify(value));
        const listeners = new AbortController();
        const session = keys.createSession("temporary");
        let opened = false;
        try {
            const message = new Promise(resolve => {
                session.addEventListener("message", resolve, {once: true, signal: listeners.signal});
            });
            await session.generateRequest("keyids", encode({kids: [kid]}));
            opened = true;
            const event = await Promise.race([message, timeout]);
            if (!event || !withinDeadline()) return "timeout";
            if (event.messageType !== "license-request" || event.message.byteLength > 4096) {
                return "unexpected-request";
            }
            let request;
            try {
                request = JSON.parse(new TextDecoder("utf-8", {fatal: true}).decode(event.message));
            } catch {
                return "unexpected-request";
            }
            if (request?.type !== "temporary" || !Array.isArray(request.kids) ||
                request.kids.length !== 1 || request.kids[0] !== kid) {
                return "unexpected-request";
            }
            if (!withinDeadline()) return "timeout";

            const statusChanged = new Promise(resolve => {
                session.addEventListener("keystatuseschange", resolve, {once: true, signal: listeners.signal});
            });
            const update = session.update(encode({keys: [{kty: "oct", kid, k: key}], type: "temporary"}));
            await Promise.race([update, timeout]);
            if (!withinDeadline()) return "timeout";
            if (session.keyStatuses.size === 0) await Promise.race([statusChanged, timeout]);
            if (!withinDeadline()) return "timeout";
            return session.keyStatuses.size === 1 && session.keyStatuses.get(keyId) === "usable"
                ? "usable" : "key-unusable";
        } finally {
            listeners.abort();
            // EME calls cannot be canceled. Request close at timeout for an
            // opened session, or after a pending generateRequest opens it.
            if (opened) {
                await session.close();
                await session.closed;
            }
        }
    }

    if (component !== null) {
        const clearKey = component === "clearkey";
        const componentResult = {state: "component", component, stage: "configuration", status: "timeout"};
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
                if (!withinDeadline()) return;
                const access = await baselineAccess(systems[component], clearKey ? "keyids" : "cenc");
                if (!withinDeadline()) return;
                if (!access) {
                    componentResult.status = "unknown";
                    return;
                }
                if (activeMedia()) {
                    componentResult.status = "deferred";
                    return;
                }
                if (!withinDeadline()) return;
                componentResult.stage = "initialization";
                const keys = await access.createMediaKeys();
                if (!withinDeadline()) return;
                if (!(keys instanceof MediaKeys)) {
                    componentResult.status = "unknown";
                    return;
                }
                if (!clearKey) {
                    componentResult.status = "initialized";
                    componentResult.outputPolicies = {};
                    await checkOutputPolicy(keys, componentResult.outputPolicies, activeMedia);
                    return;
                }
                if (activeMedia()) {
                    componentResult.status = "deferred";
                    return;
                }
                if (!withinDeadline()) return;
                componentResult.stage = "temporary-session";
                const outcome = await checkClearKeySession(keys);
                if (withinDeadline()) componentResult.status = outcome;
            } catch (error) {
                if (withinDeadline()) {
                    componentResult.status = componentResult.stage !== "configuration" &&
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

fn output_policy_status(value: &Value) -> &'static str {
    match value.as_str() {
        Some("usable") => "Policy satisfied",
        Some("output-restricted") => "Output restricted",
        Some("output-downscaled") => "Output downscaled",
        Some("status-pending") => "Status pending",
        Some("unsupported") => "Policy query unavailable",
        Some("denied") => "Access denied",
        Some("skipped-after-denial") => "Skipped after policy access was denied",
        Some("absent") => "Output policy API unavailable",
        Some("deferred") => "Deferred during playback",
        Some("queued") => "Time limit reached before check started",
        Some("timeout") => "Timed out",
        _ => "Unknown",
    }
}

fn component_report(reply: &Value) -> String {
    let result = match checked_result(reply) {
        Ok(result) if result["state"].as_str() == Some("component") => result,
        Ok(_) => return FAILED.into(),
        Err(message) => return message.into(),
    };
    let clear_key = result["component"].as_str() == Some("clearkey");
    if result["status"].as_str() == Some("deferred") {
        return "Pause playback on the selected page to check this component.".into();
    }
    let stage = match result["stage"].as_str() {
        Some("configuration") if clear_key => "Temporary Clear Key configuration",
        Some("configuration") => "Temporary H.264/MP4 configuration",
        Some("initialization") => "Component initialization",
        Some("temporary-session") if clear_key => "Temporary Clear Key session",
        _ => return FAILED.into(),
    };
    let status = match (result["stage"].as_str(), result["status"].as_str()) {
        (Some("initialization"), Some("initialized")) => "MediaKeys created",
        (Some("initialization" | "temporary-session"), Some("quota")) => "Resource limit reached",
        (Some("initialization"), Some("unsupported")) => "Initialization unavailable",
        (Some("temporary-session"), Some("usable")) => "Test key accepted and session closed",
        (Some("temporary-session"), Some("unexpected-request")) => "Unexpected test key request",
        (Some("temporary-session"), Some("key-unusable")) => "Test key unavailable for decoding",
        (Some("temporary-session"), Some("unsupported")) => "Temporary session unavailable",
        _ => configuration_status(&result["status"]),
    };
    let scope = if clear_key {
        "Clear Key uses a temporary session and a built-in test key. The license exchange is local, \
         with persistent state and distinctive identifiers disallowed. Protected playback requires \
         a separate test."
    } else {
        "This check allows only temporary sessions and disallows persistent state and distinctive \
         identifiers. It starts no sessions and requests no licenses. Protected playback requires \
         a separate test."
    };
    let output_policies = &result["outputPolicies"];
    if matches!(result["component"].as_str(), Some("widevine" | "playready"))
        && result["stage"].as_str() == Some("initialization")
        && result["status"].as_str() == Some("initialized")
        && output_policies.is_object()
    {
        return format!(
            "{stage}    {status}\n\nMinimum output protection · Component policy check\n\
             HDCP 1.4    {}\nHDCP 2.2    {}\n\n{scope}",
            output_policy_status(&output_policies["hdcp14"]),
            output_policy_status(&output_policies["hdcp22"]),
        );
    }
    format!("{stage}    {status}\n\n{scope}")
}

/// Test output policy on demand, or exercise a detached Clear Key session.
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

    #[test]
    fn clear_key_report_requires_a_completed_temporary_session() {
        let reply = |component, stage, status| {
            json!({"result": {"value": {
                "state": "component", "component": component, "stage": stage, "status": status
            }}})
        };
        let completed = component_report(&reply("clearkey", "temporary-session", "usable"));
        assert!(completed
            .contains("Temporary Clear Key session    Test key accepted and session closed"));
        assert!(completed.contains("The license exchange is local"));
        let timed_out = component_report(&reply("clearkey", "temporary-session", "timeout"));
        assert!(timed_out.contains("Temporary Clear Key session    Timed out"));
        assert!(!timed_out.contains("session closed"));
        assert_eq!(
            component_report(&reply("widevine", "temporary-session", "usable")),
            FAILED
        );
    }

    #[test]
    fn output_policy_report_keeps_each_outcome_and_redacts_unknown_values() {
        let reply = |component, status| {
            json!({"result": {"value": {
                "state": "component", "component": component, "stage": "initialization",
                "status": status, "outputPolicies": {
                    "hdcp14": "usable", "hdcp22": "driver details"
                }
            }}})
        };
        let text = component_report(&reply("playready", "initialized"));
        assert!(text.contains("HDCP 1.4    Policy satisfied"));
        assert!(text.contains("HDCP 2.2    Unknown"));
        assert!(text.contains("Protected playback requires a separate test"));
        assert!(!text.contains("driver details"));
        assert!(!component_report(&reply("widevine", "timeout")).contains("HDCP"));
        assert!(!component_report(&reply("clearkey", "initialized")).contains("HDCP"));
    }
}
