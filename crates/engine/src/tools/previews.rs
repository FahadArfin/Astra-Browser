//! Tab previews use a scaled compositor capture. Only explicit screenshots
//! use CapturePreview and its full-size PNG stream.
use super::{current_source, PNG_SIGNATURE};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    rc::Weak,
    sync::Mutex,
    time::{Duration, Instant},
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_13},
};
use windows::core::{w, Interface, Result, BOOL, HSTRING};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 192;
// Request fewer pixels from the compositor itself, before its PNG encode
// and the base64/COM transfer to the browser process.
const SMALL_WIDTH: u32 = 200;
const SMALL_HEIGHT: u32 = 120;
// Room for uncompressed RGBA scanlines and PNG overhead.
const MAX_BYTES: usize = 256 * 1024;
// Never start a new GPU readback once the shell's offscreen grace period
// has elapsed, even if the message pump has delayed its hide timer.
const DISPATCH_LIMIT: Duration = Duration::from_millis(180);
const REPLY_LIMIT: Duration = Duration::from_millis(2200);

// A switch-back revokes the shell's lease but cannot retract a dispatched
// Page.captureScreenshot. Keep its slot until WebView2 replies or releases
// the callback. A hung renderer must not block previews indefinitely.
static READBACK: Mutex<Option<Instant>> = Mutex::new(None);

struct Readback(Instant);

impl Readback {
    fn acquire() -> Option<Self> {
        let mut active = READBACK.try_lock().ok()?;
        if active.is_some_and(|start| start.elapsed() < REPLY_LIMIT) {
            return None;
        }
        let now = Instant::now();
        *active = Some(now);
        Some(Self(now))
    }
}

impl Drop for Readback {
    fn drop(&mut self) {
        let mut active = READBACK.lock().unwrap_or_else(|err| err.into_inner());
        if *active == Some(self.0) {
            *active = None;
        }
    }
}

// A rejected dispatch, invalid reply or released COM handler must also free
// the shell's single pending-capture slot.
struct Pending<F: FnOnce(Option<Vec<u8>>)>(Option<F>);

impl<F: FnOnce(Option<Vec<u8>>)> Pending<F> {
    fn finish(&mut self, bytes: Option<Vec<u8>>) {
        if let Some(cb) = self.0.take() {
            cb(bytes);
        }
    }
}

impl<F: FnOnce(Option<Vec<u8>>)> Drop for Pending<F> {
    fn drop(&mut self) {
        self.finish(None);
    }
}

fn private(core: &ICoreWebView2) -> Result<bool> {
    let mut enabled = BOOL::default();
    unsafe {
        core.cast::<ICoreWebView2_13>()?
            .Profile()?
            .IsInPrivateModeEnabled(&mut enabled)?
    };
    Ok(enabled.as_bool())
}

// Borrow the COM interface for this callback without holding the lease
// alive across Source(), which can pump work that cancels the capture.
fn capture_core(valid: &Weak<ICoreWebView2>) -> Option<ICoreWebView2> {
    valid.upgrade().as_deref().cloned()
}

fn still_current(core: &ICoreWebView2, source: &str, valid: &Weak<ICoreWebView2>) -> bool {
    if valid.strong_count() == 0 {
        return false;
    }
    current_source(core).ok().as_deref() == Some(source) && valid.strong_count() != 0
}

/// Fast preview policy for an already serialized browser URL. The shell can
/// skip moving the controller offscreen, allocating a lease and arming its
/// timer. Recheck WebView2's own source before probing the renderer as well.
/// This is a capture heuristic, never an origin or navigation check.
pub fn preview_player_route(source: &str) -> bool {
    let Some(rest) = source
        .strip_prefix("https://")
        .or_else(|| source.strip_prefix("http://"))
    else {
        return false;
    };
    // WebView2 already canonicalizes the scheme and domain. Borrow just
    // the authority and first path segment, even for long playlist URLs.
    let (authority, suffix) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let server = authority.rsplit_once('@').map_or(authority, |(_, s)| s);
    let host = server.split_once(':').map_or(server, |(h, _)| h);
    let host = host.trim_end_matches('.');
    match host {
        // Twitch and Kick also autoplay on the front page and serve channels
        // at arbitrary top-level paths. Use text cards throughout these sites.
        "twitch.tv" | "www.twitch.tv" | "m.twitch.tv" | "player.twitch.tv" | "clips.twitch.tv"
        | "kick.com" | "www.kick.com" | "player.kick.com" | "youtu.be" | "www.youtu.be"
        | "music.youtube.com" | "tv.youtube.com" | "player.vimeo.com" => true,
        "dailymotion.com" | "www.dailymotion.com" | "rumble.com" | "www.rumble.com" => {
            suffix.starts_with("/embed/")
        }
        "youtube.com"
        | "www.youtube.com"
        | "m.youtube.com"
        | "youtube-nocookie.com"
        | "www.youtube-nocookie.com" => {
            let path = suffix.strip_prefix('/').unwrap_or_default();
            // Home, search and channel feeds can start muted inline playback
            // even if there's no video attached at the instant of the switch.
            matches!(
                path.split(['/', '?', '#']).next(),
                Some(
                    "" | "results"
                        | "feed"
                        | "playlist"
                        | "gaming"
                        | "tv"
                        | "channel"
                        | "user"
                        | "c"
                        | "watch"
                        | "watch_popup"
                        | "live"
                        | "shorts"
                        | "embed"
                        | "clip"
                        | "v"
                )
            ) || path.starts_with('@')
        }
        _ => false,
    }
}

/// Request a volatile PNG of the current visual viewport.
pub fn thumbnail(valid: Weak<ICoreWebView2>, cb: impl FnOnce(Option<Vec<u8>>) + 'static) {
    tab_thumbnail(valid, false, cb);
}

/// Use a smaller capture when the thumbnail cache is under a reduced budget.
/// Dropping the shell's lease cancels work and releases its capture interface.
pub fn tab_thumbnail(
    valid: Weak<ICoreWebView2>,
    reduced: bool,
    cb: impl FnOnce(Option<Vec<u8>>) + 'static,
) {
    let pending = Pending(Some(cb));
    let started = Instant::now();
    let Some(core) = capture_core(&valid) else {
        return;
    };
    if private(&core).unwrap_or(true) {
        return;
    }
    let Ok(source) = current_source(&core) else {
        return;
    };
    // Bound the source retained across all three asynchronous callbacks and
    // recheck the lease after the synchronous WebView2 calls above.
    if valid.strong_count() == 0
        || source.len() > 16 * 1024
        || preview_player_route(&source)
        || started.elapsed() >= DISPATCH_LIMIT
    {
        return;
    }
    // A silently playing stream can have no audio indication. Never read a
    // live video frame back from the GPU just to show a short-lived card.
    // No listeners, player modifications or layout queries are needed.
    let observed = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
        if status.is_err() || value != "true" || started.elapsed() >= DISPATCH_LIMIT {
            return Ok(());
        }
        let Some(view) = capture_core(&valid) else {
            return Ok(());
        };
        if still_current(&view, &source, &valid) {
            capture(&view, valid, source, pending, started, reduced);
        }
        Ok(())
    }));
    let _ = unsafe {
        core.ExecuteScript(
            w!(r#"(() => {
            const videos = document.getElementsByTagName('video');
            if (videos.length > 32 || document.pictureInPictureElement) return false;
            for (const video of videos) {
                // A muted player may pause as its controller moves offscreen.
                // A decoded frame is still costly to copy back in this state.
                if (!video.paused || video.seeking || video.srcObject || video.mediaKeys ||
                    (video.autoplay && (video.currentSrc || video.hasAttribute('src'))) ||
                    video.currentSrc.startsWith('blob:') ||
                    (video.readyState >= 2 && video.videoWidth)) return false;
            }
            // A same-origin shell (including srcdoc) can itself contain a
            // provider frame. Bound the entire walk, never access another
            // origin's document, and avoid geometry or style queries.
            if (!document.getElementsByTagName('iframe').length) return true;
            const player = /^https?:\/\/(?:[\w-]+\.)*(?:youtube(?:-nocookie)?\.com\.?(?::\d+)?\/(?:embed|v|watch_popup)|(?:dailymotion|rumble)\.com\.?(?::\d+)?\/embed|(?:(?:player|clips)\.twitch\.tv|player\.(?:kick|vimeo)\.com)\.?(?::\d+)?)(?:[/?#]|$)/i;
            const documents = [document];
            let remaining = 32;
            for (let i = 0; i < documents.length; ++i) {
                const frames = documents[i].getElementsByTagName('iframe');
                if (frames.length > remaining) return false;
                remaining -= frames.length;
                for (const frame of frames) {
                    if (player.test(frame.src)) return false;
                    const child = frame.contentDocument;
                    if (!child) {
                        // Custom player hosts often delegate media permissions.
                        if (/(?:^|;)\s*(?:encrypted-media|picture-in-picture)(?:\s|;|$)/i.test(frame.allow)) return false;
                        continue;
                    }
                    if (child.getElementsByTagName('video').length || documents.length >= 8) return false;
                    documents.push(child);
                }
            }
            return true;
        })()"#),
            &observed,
        )
    };
}

fn capture<F: FnOnce(Option<Vec<u8>>) + 'static>(
    core: &ICoreWebView2,
    valid: Weak<ICoreWebView2>,
    source: String,
    mut pending: Pending<F>,
    started: Instant,
    reduced: bool,
) {
    let on_metrics = valid.clone();
    let metrics =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, data| {
            if on_metrics.strong_count() == 0 || started.elapsed() >= DISPATCH_LIMIT {
                return Ok(());
            }
            if status.is_err() {
                return Ok(());
            }
            let params = if reduced {
                capture_params_for(&data, SMALL_WIDTH, SMALL_HEIGHT)
            } else {
                capture_params(&data)
            };
            let Some(params) = params else {
                return Ok(());
            };
            let Some(view) = capture_core(&on_metrics) else {
                return Ok(());
            };
            if !still_current(&view, &source, &on_metrics) || started.elapsed() >= DISPATCH_LIMIT {
                return Ok(());
            }
            let Some(readback) = Readback::acquire() else {
                return Ok(());
            };
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                move |status, data| {
                    drop(readback);
                    if status.is_err() || started.elapsed() >= REPLY_LIMIT {
                        return Ok(());
                    }
                    let Some(view) = capture_core(&on_metrics) else {
                        return Ok(());
                    };
                    if still_current(&view, &source, &on_metrics) {
                        pending.finish(read_thumbnail(&data, reduced));
                    }
                    Ok(())
                },
            ));
            let _ = unsafe {
                view.CallDevToolsProtocolMethod(
                    w!("Page.captureScreenshot"),
                    &HSTRING::from(params.to_string()),
                    &done,
                )
            };
            Ok(())
        }));
    if valid.strong_count() != 0 && started.elapsed() < DISPATCH_LIMIT {
        let _ = unsafe {
            core.CallDevToolsProtocolMethod(w!("Page.getLayoutMetrics"), w!("{}"), &metrics)
        };
    }
}

fn capture_params(data: &str) -> Option<Value> {
    capture_params_for(data, WIDTH, HEIGHT)
}

fn capture_params_for(data: &str, max_width: u32, max_height: u32) -> Option<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Size {
        client_width: f64,
        client_height: f64,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Viewport {
        page_x: f64,
        page_y: f64,
        zoom: f64,
        client_width: f64,
        client_height: f64,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Metrics {
        css_visual_viewport: Viewport,
        visual_viewport: Size,
    }
    if data.len() > 16 * 1024 {
        return None;
    }
    let metrics: Metrics = serde_json::from_str(data).ok()?;
    let css = metrics.css_visual_viewport;
    let physical = metrics.visual_viewport;
    // CDP takes the page-relative clip in DIPs. Browser zoom converts CSS
    // pixels to DIPs. Chromium's physical viewport dimensions already account
    // for display density and the portion visible under pinch zoom.
    let zoom = css.zoom;
    let x = css.page_x * zoom;
    let y = css.page_y * zoom;
    let width = css.client_width * zoom;
    let height = css.client_height * zoom;
    let pixels_w = physical.client_width;
    let pixels_h = physical.client_height;
    if ![x, y]
        .iter()
        .all(|v| (0.0..=f64::from(i32::MAX)).contains(v))
        || ![width, height, pixels_w, pixels_h]
            .iter()
            .all(|v| (1.0..=65536.0).contains(v))
        || zoom <= 0.0
    {
        return None;
    }
    // Skip inconsistent metrics instead of issuing a large capture on the
    // strength of a small reported physical size.
    let density = pixels_w / width;
    if !(0.5..=8.0).contains(&density) || (height * density - pixels_h).abs() > 1.0 {
        return None;
    }
    let scale = (f64::from(max_width) / pixels_w)
        .min(f64::from(max_height) / pixels_h)
        .min(1.0);
    Some(json!({
        "format": "png",
        "fromSurface": true,
        "captureBeyondViewport": false,
        "clip": { "x": x, "y": y, "width": width, "height": height, "scale": scale }
    }))
}

fn read_thumbnail(data: &str, reduced: bool) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    struct Reply<'a> {
        data: &'a str,
    }
    // Enforce the requested bounds on the reply too. A larger surface can
    // still compress well, so check dimensions before decoding the body.
    let (width, height, bytes) = if reduced {
        (SMALL_WIDTH, SMALL_HEIGHT, 112 * 1024)
    } else {
        (WIDTH, HEIGHT, MAX_BYTES)
    };
    let encoded = bytes.div_ceil(3) * 4;
    if data.len() > encoded + 64 {
        return None;
    }
    let reply: Reply<'_> = serde_json::from_str(data).ok()?;
    if reply.data.len() > encoded {
        return None;
    }
    // Check IHDR on the stack before allocating the decoded payload. Even
    // a highly compressible full-page reply must not enter the worker queue.
    let mut header = [0u8; 24];
    let prefix = reply.data.get(..32)?;
    if STANDARD.decode_slice(prefix, &mut header).ok()? != header.len()
        || !header.starts_with(PNG_SIGNATURE)
        || &header[8..16] != b"\0\0\0\rIHDR"
    {
        return None;
    }
    let w = u32::from_be_bytes(header[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(header[20..24].try_into().ok()?);
    if !(1..=width).contains(&w) || !(1..=height).contains(&h) {
        return None;
    }
    let png = STANDARD.decode(reply.data).ok()?;
    ((33..=bytes).contains(&png.len()) && png[28] == 0).then_some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_embedded_players_without_matching_unrelated_hosts_or_queries() {
        for source in [
            "https://player.twitch.tv/?channel=example",
            "https://www.youtube-nocookie.com/embed/abc123",
            "https://player.vimeo.com:443/video/123",
            "https://www.dailymotion.com/embed/video/abc",
            "https://rumble.com/embed/abc/",
        ] {
            assert!(preview_player_route(source), "{source}");
        }
        for source in [
            "https://player.vimeo.com.example.org/video/123",
            "https://player.twitch.tv@example.org/",
            "https://www.dailymotion.com/embedded/article",
            "https://example.org/?src=https://rumble.com/embed/abc/",
        ] {
            assert!(!preview_player_route(source), "{source}");
        }
    }

    #[test]
    fn clip_uses_scrolled_viewport_and_accounts_for_zoom_and_display_density() {
        let mut metrics = json!({
            "cssVisualViewport": {
                "pageX": 16, "pageY": 800, "clientWidth": 1024, "clientHeight": 576, "zoom": 1.25
            },
            "visualViewport": {"clientWidth": 1920, "clientHeight": 1080},
            "cssContentSize": {"width": 9000, "height": 90000}
        });
        let params = capture_params(&metrics.to_string()).unwrap();
        assert_eq!(params["fromSurface"], true);
        assert_eq!(params["captureBeyondViewport"], false);
        assert_eq!(
            params["clip"],
            json!({
                "x": 20.0, "y": 1000.0, "width": 1280.0, "height": 720.0, "scale": 1.0/6.0
            })
        );
        for invalid_width in [0, 45000] {
            metrics["cssVisualViewport"]["clientWidth"] = json!(invalid_width);
            assert!(capture_params(&metrics.to_string()).is_none());
        }
        assert!(capture_params(r#"{"cssContentSize":{"width":100,"height":100}}"#).is_none());
    }

    #[test]
    fn portrait_is_height_limited_and_small_views_are_never_upscaled() {
        for (height, scale) in [(960, 0.2), (180, 1.0)] {
            let metrics = json!({
                "cssVisualViewport": {
                    "pageX": 0, "pageY": 0, "clientWidth": 120, "clientHeight": height, "zoom": 1
                },
                "visualViewport": {"clientWidth": 120, "clientHeight": height}
            });
            let params = capture_params(&metrics.to_string()).unwrap();
            assert_eq!(params["clip"]["scale"], scale);
        }
    }

    #[test]
    fn reject_invalid_or_oversized_replies_before_queueing() {
        let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
        let reply = |bytes: &[u8]| json!({"data": STANDARD.encode(bytes)}).to_string();
        assert_eq!(read_thumbnail(&reply(&png), false).as_ref(), Some(&png));
        assert_eq!(read_thumbnail(&reply(&png), true).as_ref(), Some(&png));
        for (offset, size) in [(16, SMALL_WIDTH + 1), (20, SMALL_HEIGHT + 1)] {
            let mut larger = png.clone();
            larger[offset..offset + 4].copy_from_slice(&size.to_be_bytes());
            assert!(read_thumbnail(&reply(&larger), true).is_none());
        }
        for (offset, size) in [(16, WIDTH + 1), (20, HEIGHT + 1), (16, 0)] {
            let mut invalid = png.clone();
            invalid[offset..offset + 4].copy_from_slice(&size.to_be_bytes());
            assert!(read_thumbnail(&reply(&invalid), false).is_none());
        }
        assert!(read_thumbnail(&reply(&png[..24]), false).is_none());
        assert!(read_thumbnail(r#"{"data":"!"}"#, false).is_none());
        assert!(read_thumbnail(&reply(&vec![0; MAX_BYTES + 3]), false).is_none());
    }

    #[test]
    fn dropped_or_completed_handlers_release_the_capture_slot_once() {
        let mut calls = Vec::new();
        {
            let _pending = Pending(Some(|bytes| calls.push(bytes)));
        }
        {
            let mut pending = Pending(Some(|bytes| calls.push(bytes)));
            pending.finish(Some(vec![1]));
        }
        assert_eq!(calls, vec![None, Some(vec![1])]);
    }
}
