//! On-demand WebView2 rendering and decoding diagnostics. No media is loaded or played.

use crate::DocumentStamp;
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    ptr::null_mut,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, SetTimer},
};

const DEADLINE: Duration = Duration::from_secs(5);
const FAILED: &str = "WebView2 could not check decoding capabilities.";
const TIMEOUT: &str = "The WebView2 decoding check timed out.";

// Keep successful results even when another configuration rejects or never settles.
const PROBE: &str = r#"(async () => {
    function advancedGraphicsProbe(gl, result) {
        const shaders = [];
        const pixels = new Uint8Array(8);
        const expected = [255, 0, 0, 255, 0, 255, 255, 255];
        let program;
        let texture;
        let framebuffer;
        let phase = "instancedRender";
        function attach(kind, source) {
            const shader = gl.createShader(kind);
            if (!shader) return false;
            shaders.push(shader);
            gl.shaderSource(shader, source);
            gl.compileShader(shader);
            if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) return false;
            gl.attachShader(program, shader);
            return true;
        }
        function readMatches() {
            gl.readPixels(0, 0, 2, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
            return gl.isContextLost() ? null : gl.getError() === gl.NO_ERROR &&
                pixels.every((value, index) => value === expected[index]);
        }
        try {
            result[phase] = false;
            program = gl.createProgram();
            if (!program || !attach(gl.VERTEX_SHADER, `#version 300 es
                flat out highp int instance;
                void main() {
                    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
                    instance = gl_InstanceID;
                    gl_Position = vec4(corner.x + float(instance) - 1.0,
                                       2.0 * corner.y - 1.0, 0.0, 1.0);
                }`) || !attach(gl.FRAGMENT_SHADER, `#version 300 es
                precision mediump float;
                flat in highp int instance;
                out vec4 color;
                void main() {
                    color = instance == 0 ? vec4(1.0, 0.0, 0.0, 1.0)
                                          : vec4(0.0, 1.0, 1.0, 1.0);
                }`)) return;
            gl.linkProgram(program);
            if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return;
            for (const shader of shaders) {
                gl.detachShader(program, shader);
                gl.deleteShader(shader);
            }
            shaders.length = 0;
            gl.useProgram(program);
            gl.viewport(0, 0, 2, 1);
            gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, 2);
            result[phase] = readMatches();
            if (result[phase] !== true) return;

            phase = "textureRenderTarget";
            result[phase] = false;
            texture = gl.createTexture();
            framebuffer = gl.createFramebuffer();
            if (!texture || !framebuffer) return;
            gl.bindTexture(gl.TEXTURE_2D, texture);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
            gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, 2, 1);
            gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer);
            gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
            if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) return;
            gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, 2);
            gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, null);
            // Remove the first pass so it cannot satisfy this readback.
            gl.clear(gl.COLOR_BUFFER_BIT);
            gl.blitFramebuffer(0, 0, 2, 1, 0, 0, 2, 1, gl.COLOR_BUFFER_BIT, gl.NEAREST);
            gl.bindFramebuffer(gl.READ_FRAMEBUFFER, null);
            pixels.fill(0);
            result[phase] = readMatches();
        } catch {
            result[phase] = false;
        } finally {
            if (gl.isContextLost()) result[phase] = null;
            if (framebuffer) gl.deleteFramebuffer(framebuffer);
            if (texture) gl.deleteTexture(texture);
            if (program) {
                gl.useProgram(null);
                gl.deleteProgram(program);
            }
            for (const shader of shaders) gl.deleteShader(shader);
        }
    }
    const caps = navigator.mediaCapabilities;
    // Only the visible tab's explicit GPU report creates a context. Never
    // touch a site's canvases, change GPU selection or retain the context.
    function rendererProbe() {
        let gl;
        let release;
        const result = {};
        try {
            // Avoid competing for graphics resources on a playing or buffering page.
            const videos = document.getElementsByTagName("video");
            for (let i = 0; i < Math.min(videos.length, 16); i++) {
                if (!videos[i].paused && !videos[i].ended) return {deferredForVideo: true};
            }
            const canvas = document.createElement("canvas");
            canvas.width = 2;
            canvas.height = 1;
            const options = {antialias: false, depth: false, stencil: false};
            gl = canvas.getContext("webgl2", options);
            const version = gl ? 2 : 1;
            gl ??= canvas.getContext("webgl", options);
            if (!gl || gl.isContextLost()) return null;
            try { release = gl.getExtension("WEBGL_lose_context"); } catch {}
            result.version = version;
            try {
                const info = gl.getExtension("WEBGL_debug_renderer_info");
                const renderer = gl.getParameter(info?.UNMASKED_RENDERER_WEBGL ?? gl.RENDERER);
                if (typeof renderer === "string") result.name = renderer.slice(0, 256);
            } catch {}
            if (version === 2) advancedGraphicsProbe(gl, result);
        } catch {
            // A blocked context or extension must not suppress codec results.
        } finally {
            try { release?.loseContext(); } catch {}
        }
        return result;
    }
    const formats = {
        avc: 'video/mp4; codecs="avc1.640034"',
        vp9: 'video/webm; codecs="vp09.00.51.08"',
        av1: 'video/mp4; codecs="av01.0.13M.08"'
    };
    const hevcProfiles = {
        hvc1Main: "hvc1.1.6",
        hev1Main: "hev1.1.6",
        hvc1Main10: "hvc1.2.4",
        hev1Main10: "hev1.2.4"
    };
    const fourK60 = {width: 3840, height: 2160, framerate: 60, bitrate: 18000000};
    const fullHd30 = {width: 1920, height: 1080, framerate: 30, bitrate: 3000000};
    const results = {renderer: rendererProbe()};
    const playbackActive = results.renderer?.deferredForVideo === true;
    const canEstimate = typeof caps?.decodingInfo === "function";
    let acceptFallbacks = canEstimate && !playbackActive;
    function queueFallback(queue, row, key, contentType, type) {
        const fallbackKey = `${key}30`;
        row[fallbackKey] = null;
        queue.push([row, fallbackKey, contentType, type, fullHd30]);
    }
    async function estimate(row, key, contentType, type, video = fourK60, fallbackType) {
        try {
            const {supported, smooth, powerEfficient} = await caps.decodingInfo({
                type,
                video: {contentType, ...video}
            });
            row[key] = {supported, smooth, powerEfficient};
            if (acceptFallbacks && fallbackType &&
                (supported === false || (supported === true && smooth === false)) &&
                performance.now() < deadline) {
                queueFallback(checks, row, key, fallbackType, type);
            }
        } catch {}
    }
    const checks = Object.entries(formats).map(([key, contentType]) =>
        [results, key, contentType, "file"]);
    const hevcConfigurations = [
        ["hevc1080p60", 123, {width: 1920, height: 1080, framerate: 60, bitrate: 6000000}],
        ["hevc720p60", 120, {width: 1280, height: 720, framerate: 60, bitrate: 3000000}],
        ["hevc", 153, fourK60]
    ];
    let fileTypeProbe = document.createElement("video");
    const typeSupport = new Map();
    function probeType(contentType) {
        const cached = typeSupport.get(contentType);
        if (cached) return cached;
        // A failure to query either API leaves that delivery mode eligible.
        const support = {};
        try {
            support.mseTypeSupported = globalThis.MediaSource?.isTypeSupported?.(contentType);
        } catch {}
        try {
            support.fileTypeRejected = fileTypeProbe.canPlayType?.(contentType) === "";
        } catch {}
        typeSupport.set(contentType, support);
        return support;
    }
    const typeRejectionFallbacks = [];
    for (const [resolution, level, video] of hevcConfigurations) {
        const profiles = {};
        const fileChecks = [];
        results[resolution] = profiles;
        for (const [key, profile] of Object.entries(hevcProfiles)) {
            const contentType = `video/mp4; codecs="${profile}.L${level}.B0"`;
            const fallbackType = resolution === "hevc1080p60" && acceptFallbacks
                ? `video/mp4; codecs="${profile}.L120.B0"` : undefined;
            const row = {...probeType(contentType)};
            const fallbackSupport = fallbackType && probeType(fallbackType);
            const mseFallback = fallbackSupport?.mseTypeSupported === false ? undefined : fallbackType;
            const fileFallback = fallbackSupport?.fileTypeRejected ? undefined : fallbackType;
            profiles[key] = row;
            if (row.mseTypeSupported !== false) {
                checks.push([row, "mse", contentType, "media-source", video, mseFallback]);
            } else if (mseFallback) {
                queueFallback(typeRejectionFallbacks, row, "mse", mseFallback, "media-source");
            }
            if (!row.fileTypeRejected) {
                fileChecks.push([row, "file", contentType, "file", video, fileFallback]);
            } else if (fileFallback) {
                queueFallback(typeRejectionFallbacks, row, "file", fileFallback, "file");
            }
        }
        checks.push(...fileChecks);
    }
    fileTypeProbe = null;
    // 1080p30 and 720p60 share the exact level 4.0 MIME type check. Decode
    // estimates stay independent because the coded dimensions and rate differ.
    typeSupport.clear();
    if (!canEstimate) return results;
    checks.push(...typeRejectionFallbacks);
    typeRejectionFallbacks.length = 0;
    // Bound outstanding driver/runtime queries. Keep configurations that have
    // settled if a query stalls, and stop dispatching when the budget expires.
    const deadline = performance.now() + 3000;
    let next = 0;
    async function worker() {
        while (next < checks.length && performance.now() < deadline) {
            await estimate(...checks[next++]);
        }
    }
    let timer;
    const timeout = new Promise(resolve => { timer = setTimeout(resolve, 3000); });
    const concurrency = playbackActive ? 1 : 4;
    const workers = Array.from({length: Math.min(concurrency, checks.length)}, () => worker());
    await Promise.race([Promise.all(workers), timeout]);
    clearTimeout(timer);
    acceptFallbacks = false;
    checks.length = 0;
    return results;
})()"#;

fn append_advanced_graphics(text: &mut String, label: &str, value: &Value) {
    let outcome = match value.as_bool() {
        Some(true) => "Passed",
        Some(false) => "Failed",
        None => "Unavailable",
    };
    text.push_str(&format!("\nWebGL 2 {label}    {outcome}"));
}

fn flag(value: &Value) -> &'static str {
    match value.as_bool() {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown",
    }
}

// The ANGLE device describes this WebGL context. Chromium can select a
// different path for compositing, video decoding and hardware overlays.
fn append_renderer(text: &mut String, renderer_row: &Value) {
    text.push_str("\n\nPage graphics · WebView2\n");
    if renderer_row["deferredForVideo"].as_bool() == Some(true) {
        text.push_str(
            "WebGL check deferred during video playback. Pause the video and reopen GPU and memory to check it.",
        );
        return;
    }
    let Some(version @ (1 | 2)) = renderer_row["version"].as_u64() else {
        text.push_str("WebGL renderer unavailable. GPU compositing status unknown.");
        return;
    };
    let name: String = renderer_row["name"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(256)
        .collect();
    let name = name.trim();
    let lower = name.to_ascii_lowercase();
    let backend = if [
        "swiftshader",
        "llvmpipe",
        "softpipe",
        "software rasterizer",
        "microsoft basic render driver",
        "microsoft warp",
    ]
    .iter()
    .any(|marker| lower.contains(*marker))
    {
        "software renderer"
    } else if ["nvidia", "radeon", "intel", "adreno"]
        .iter()
        .any(|vendor| lower.contains(*vendor))
        && ["direct3d", "vulkan", "opengl"]
            .iter()
            .any(|api| lower.contains(*api))
    {
        "likely hardware accelerated"
    } else {
        "acceleration unknown"
    };
    let label = if name.is_empty() { "Unavailable" } else { name };
    text.push_str(&format!(
        "WebGL {version} · {backend}\n{label}\nWebGL cannot confirm GPU compositing or video decoding."
    ));
    if version == 2 {
        append_advanced_graphics(
            text,
            "instanced draw and pixel readback",
            &renderer_row["instancedRender"],
        );
        append_advanced_graphics(
            text,
            "texture render target and framebuffer blit",
            &renderer_row["textureRenderTarget"],
        );
    }
}

fn report(reply: &Value) -> String {
    let rows = &reply["result"]["value"];
    if reply.get("exceptionDetails").is_some() || !rows.is_object() {
        return FAILED.into();
    }
    let mut text = String::from(
        "WebView2 file decoding estimates\n4K60 (3840 × 2160 at 60 fps), 18 Mb/s, 8-bit\n",
    );
    for (key, label) in [("avc", "H.264 (AVC)"), ("vp9", "VP9"), ("av1", "AV1")] {
        append_estimate(&mut text, label, &rows[key]);
    }
    text.push_str(concat!(
        "\n\nHEVC (H.265) MP4 decoding estimates\n",
        "HEVC availability depends on WebView2 and licensed system codecs.",
    ));
    for (resolution, heading) in [
        ("hevc", "4K60, 18 Mb/s, level 5.1"),
        ("hevc1080p60", "1080p60, 6 Mb/s, level 4.1"),
        ("hevc720p60", "720p60, 3 Mb/s, level 4.0"),
    ] {
        text.push_str("\n\n");
        text.push_str(heading);
        for (key, label) in [
            ("hvc1Main", "hvc1 Main (8-bit)"),
            ("hev1Main", "hev1 Main (8-bit)"),
            ("hvc1Main10", "hvc1 Main 10 (10-bit)"),
            ("hev1Main10", "hev1 Main 10 (10-bit)"),
        ] {
            let row = &rows[resolution][key];
            text.push('\n');
            text.push_str(label);
            if row["fileTypeRejected"].as_bool() == Some(true) {
                text.push_str("\n  File    MP4 codec type unsupported");
            } else {
                append_estimate(&mut text, "  File", &row["file"]);
            }
            if row["mseTypeSupported"].as_bool() == Some(false) {
                text.push_str("\n  Media Source (MSE)    MP4 codec type unsupported");
            } else {
                append_estimate(&mut text, "  Media Source (MSE)", &row["mse"]);
            }
            for (key, label) in [
                ("file30", "  File · 1080p30, 3 Mb/s, level 4.0"),
                ("mse30", "  Media Source (MSE) · 1080p30, 3 Mb/s, level 4.0"),
            ] {
                if let Some(fallback) = row.get(key) {
                    append_estimate(&mut text, label, fallback);
                }
            }
        }
    }
    text.push_str("\n\nThese estimates cannot confirm hardware decoding. Playback and power use were not measured.");
    append_renderer(&mut text, &rows["renderer"]);
    text
}

fn append_estimate(text: &mut String, label: &str, row: &Value) {
    text.push_str(&format!(
        "\n{label}    Supported {}    Smooth {}    Power efficient {}",
        flag(&row["supported"]),
        flag(&row["smooth"]),
        flag(&row["powerEfficient"]),
    ));
}

type Callback = Box<dyn FnOnce(String)>;

/// Only shell-owned checks run in isolated top-level contexts. Share
/// the STA budget and watchdog across all on-demand media capability checks.
pub(crate) struct Probe {
    pub world: &'static str,
    pub expression: Cow<'static, str>,
    pub document: Option<DocumentStamp>,
    pub report: fn(&Value) -> String,
    pub failed: &'static str,
    pub timeout: &'static str,
}

struct Check {
    probe: Probe,
    core: ICoreWebView2,
    timer: usize,
    started: Instant,
    callback: Cell<Option<Callback>>,
}

// A suspended renderer can stall even the frame lookup. The STA owns
// pending work. DevTools holds only weak references, including on timeout.
thread_local! {
    static ACTIVE: RefCell<Vec<Rc<Check>>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn expired(_: HWND, _: u32, id: usize, _: u32) {
    let check = ACTIVE.with(|active| active.borrow().iter().find(|c| c.timer == id).cloned());
    // A queued WM_TIMER may outlive KillTimer and its ID may be reused.
    if let Some(check) = check {
        if check.started.elapsed() >= DEADLINE {
            check.finish(check.probe.timeout.into());
        }
    }
}

/// Call on the WebView2 STA. The callback runs once on that STA and can
/// run synchronously if the check cannot start.
pub fn inspect(core: &ICoreWebView2, cb: impl FnOnce(String) + 'static) {
    inspect_isolated(
        core,
        Probe {
            world: "AstraDecodingCheck",
            expression: PROBE.into(),
            document: None,
            report,
            failed: FAILED,
            timeout: TIMEOUT,
        },
        cb,
    );
}

pub(crate) fn inspect_isolated(
    core: &ICoreWebView2,
    probe: Probe,
    cb: impl FnOnce(String) + 'static,
) {
    let busy = ACTIVE.with(|active| {
        let active = active.borrow();
        active.len() >= 4 || active.iter().any(|check| &check.core == core)
    });
    if busy {
        return cb("A media capability check is already in progress. Try again shortly.".into());
    }
    let started = Instant::now();
    let timer = unsafe { SetTimer(null_mut(), 0, 250, Some(expired)) };
    if timer == 0 {
        return cb(probe.failed.into());
    }
    let check = Rc::new(Check {
        probe,
        core: core.clone(),
        timer,
        started,
        callback: Cell::new(Some(Box::new(cb))),
    });
    ACTIVE.with(|active| active.borrow_mut().push(check.clone()));
    check.call(w!("Page.getFrameTree"), json!({}), Check::isolate);
}

impl Check {
    fn finish(&self, message: String) {
        if let Some(cb) = self.callback.take() {
            unsafe { KillTimer(null_mut(), self.timer) };
            ACTIVE.with(|active| active.borrow_mut().retain(|c| c.timer != self.timer));
            cb(message);
        }
    }

    fn call(self: &Rc<Self>, method: PCWSTR, parameters: Value, next: fn(&Rc<Self>, Value)) {
        if self
            .probe
            .document
            .as_ref()
            .is_some_and(|document| !document.is_current())
        {
            return self.finish("The selected page changed. Open media controls again.".into());
        }
        let weak = Rc::downgrade(self);
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
                let Some(check) = weak.upgrade() else {
                    return Ok(());
                };
                if check.started.elapsed() >= DEADLINE {
                    check.finish(check.probe.timeout.into());
                } else if status.is_err() || body.len() > 1024 * 1024 {
                    check.finish(check.probe.failed.into());
                } else if let Ok(reply) = serde_json::from_str(&body) {
                    next(&check, reply);
                } else {
                    check.finish(check.probe.failed.into());
                }
                Ok(())
            }));
        let args = HSTRING::from(parameters.to_string());
        if unsafe {
            self.core
                .CallDevToolsProtocolMethod(method, &args, &completed)
        }
        .is_err()
        {
            self.finish(self.probe.failed.into());
        }
    }

    fn isolate(self: &Rc<Self>, tree: Value) {
        // Discard all frame metadata except the opaque top-level frame ID.
        let Some(frame) = tree["frameTree"]["frame"]["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
        else {
            return self.finish(self.probe.failed.into());
        };
        self.call(
            w!("Page.createIsolatedWorld"),
            json!({"frameId": frame, "worldName": self.probe.world}),
            Self::evaluate,
        );
    }

    fn evaluate(self: &Rc<Self>, world: Value) {
        let Some(context) = world["executionContextId"].as_u64().filter(|&id| id > 0) else {
            return self.finish(self.probe.failed.into());
        };
        self.call(
            w!("Runtime.evaluate"),
            json!({
                "contextId": context, "expression": self.probe.expression.as_ref(),
                "awaitPromise": true, "returnByValue": true, "silent": true,
                "userGesture": false, "timeout": 4000
            }),
            |check, reply| check.finish((check.probe.report)(&reply)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_independent_flags_and_ignores_non_boolean_values() {
        let text = report(&json!({"result": {"value": {
            "avc": {"supported": true, "smooth": false, "powerEfficient": "true"},
            "vp9": {"supported": false, "smooth": false, "powerEfficient": false},
            "av1": {"powerEfficient": true},
            "unknown": "https://example.org/"
        }}}));
        assert!(
            text.contains("H.264 (AVC)    Supported Yes    Smooth No    Power efficient Unknown")
        );
        assert!(text.contains("VP9    Supported No    Smooth No    Power efficient No"));
        assert!(text.contains("AV1    Supported Unknown    Smooth Unknown    Power efficient Yes"));
        assert!(text.contains(concat!(
            "hev1 Main 10 (10-bit)\n",
            "  File    Supported Unknown    Smooth Unknown    Power efficient Unknown\n",
            "  Media Source (MSE)    Supported Unknown    Smooth Unknown    Power efficient Unknown",
        )));
        assert!(!text.contains("example.org"));
        assert!(text.contains("cannot confirm hardware decoding"));
    }

    #[test]
    fn hevc_estimates_keep_sample_entries_profiles_and_delivery_modes_distinct() {
        let text = report(&json!({"result": {"value": {"hevc": {
            "hvc1Main": {
                "file": {"supported": true, "smooth": true, "powerEfficient": false},
                "mse": {"supported": false, "smooth": false, "powerEfficient": false}
            },
            "hev1Main10": {
                "mse": {"supported": true, "smooth": true, "powerEfficient": true}
            }
        }}}}));
        assert!(text.contains(concat!(
            "hvc1 Main (8-bit)\n",
            "  File    Supported Yes    Smooth Yes    Power efficient No\n",
            "  Media Source (MSE)    Supported No    Smooth No    Power efficient No",
        )));
        assert!(text.contains(concat!(
            "hev1 Main 10 (10-bit)\n",
            "  File    Supported Unknown    Smooth Unknown    Power efficient Unknown\n",
            "  Media Source (MSE)    Supported Yes    Smooth Yes    Power efficient Yes",
        )));
    }

    #[test]
    fn protocol_failures_never_imply_unsupported_decoding() {
        for reply in [
            Value::Null,
            json!({"result": {"value": null}}),
            json!({"exceptionDetails": {}, "result": {"value": {}}}),
            json!({"result": {"value": "unexpected"}}),
        ] {
            assert_eq!(report(&reply), FAILED);
        }
    }
}
