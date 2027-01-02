//! On-demand memory counters for the selected X page.

use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{w, HSTRING, PCWSTR};

const UNAVAILABLE: &str = "unavailable";
const REPLY_LIMIT: usize = 4096;
const PAGE_STATS: &str = r#"(() => {
    if (window !== window.top || location.protocol !== 'https:' || location.port ||
        !['x.com', 'www.x.com', 'twitter.com', 'www.twitter.com'].includes(location.hostname)) {
        return null;
    }

    const videos = document.querySelectorAll('video');
    const videoLimit = 200;
    const rangeLimit = 32;
    let mediaLimited = videos.length > videoLimit;
    let bufferedSeconds = 0, paused = 0, noPreload = 0, withFrames = 0;
    let width = 0;
    let height = 0;
    for (let i = 0; i < Math.min(videos.length, videoLimit); i++) {
        const video = videos[i];
        if (video.videoWidth * video.videoHeight > width * height) {
            width = video.videoWidth;
            height = video.videoHeight;
        }
        if (video.paused) paused++;
        if (video.preload === 'none') noPreload++;
        if (video.getVideoPlaybackQuality?.().totalVideoFrames > 0) withFrames++;
        const ranges = video.buffered;
        mediaLimited ||= ranges.length > rangeLimit;
        for (let r = 0; r < Math.min(ranges.length, rangeLimit); r++) {
            bufferedSeconds += ranges.end(r) - ranges.start(r);
        }
    }

    return {
        __proto__: null,
        posts: document.querySelectorAll('article, [role="article"], [data-testid="tweet"], [data-testid="post"]').length,
        videos: videos.length,
        images: document.images.length,
        bufferedSeconds, paused, noPreload, withFrames,
        width,
        height,
        mediaLimited,
        lightweightXActive: typeof document[Symbol.for('astra.lightweightX')] === 'function',
    };
})()"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Heap {
    used_size: f64,
    total_size: f64,
    embedder_heap_used_size: Option<f64>,
    backing_storage_size: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dom {
    documents: u64,
    nodes: u64,
    js_event_listeners: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    posts: u32,
    videos: u32,
    images: u32,
    buffered_seconds: f64,
    paused: u32,
    no_preload: u32,
    with_frames: u32,
    width: u32,
    height: u32,
    media_limited: bool,
    lightweight_x_active: bool,
}

#[derive(Default)]
struct Snapshot {
    heap: Option<Heap>,
    dom: Option<Dom>,
    page: Option<Page>,
}

#[derive(Clone, Copy)]
enum Probe {
    Heap = 1,
    Dom = 2,
    Page = 4,
}

type Done = Box<dyn FnOnce(String)>;

struct Pending {
    outstanding: Cell<u8>,
    snapshot: RefCell<Snapshot>,
    done: Cell<Option<Done>>,
}

impl Pending {
    fn receive(&self, probe: Probe, body: Option<&str>) {
        let outstanding = self.outstanding.get();
        if outstanding & probe as u8 == 0 {
            return;
        }
        let remaining = outstanding & !(probe as u8);
        self.outstanding.set(remaining);
        {
            let mut snapshot = self.snapshot.borrow_mut();
            match probe {
                Probe::Heap => snapshot.heap = body.and_then(parse),
                Probe::Dom => snapshot.dom = body.and_then(parse),
                Probe::Page => snapshot.page = body.and_then(parse),
            }
        }
        if remaining == 0 {
            let report = self.snapshot.borrow().report();
            if let Some(done) = self.done.take() {
                done(report);
            }
        }
    }

    fn request(self: &Rc<Self>, core: &ICoreWebView2, probe: Probe, method: PCWSTR) {
        let pending = self.clone();
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
                pending.receive(probe, status.is_ok().then_some(json.as_str()));
                Ok(())
            }));
        if unsafe { core.CallDevToolsProtocolMethod(method, w!("{}"), &handler) }.is_err() {
            self.receive(probe, None);
        }
    }
}

/// Sample once on the WebView2 STA. The callback can run synchronously if
/// sampling cannot start. Callers own the timeout and verify document identity.
pub fn sample(core: &ICoreWebView2, done: impl FnOnce(String) + 'static) {
    let source = unsafe { crate::read_page_text(|out| core.Source(out), String::from_utf16_lossy) };
    if !source.as_deref().is_ok_and(supported_page) {
        return done("Open an X page to sample its memory counters.".into());
    }

    let pending = Rc::new(Pending {
        outstanding: Cell::new(Probe::Heap as u8 | Probe::Dom as u8 | Probe::Page as u8),
        snapshot: RefCell::default(),
        done: Cell::new(Some(Box::new(done))),
    });
    pending.request(core, Probe::Heap, w!("Runtime.getHeapUsage"));
    pending.request(core, Probe::Dom, w!("Memory.getDOMCounters"));

    let reply = pending.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        reply.receive(Probe::Page, status.is_ok().then_some(json.as_str()));
        Ok(())
    }));
    if unsafe { core.ExecuteScript(&HSTRING::from(PAGE_STATS), &handler) }.is_err() {
        pending.receive(Probe::Page, None);
    }
}

fn supported_page(source: &str) -> bool {
    model::navigation::web_url(source).is_some_and(|url| {
        url.scheme() == "https"
            && url.port().is_none()
            && matches!(
                url.host_str(),
                Some("x.com" | "www.x.com" | "twitter.com" | "www.twitter.com")
            )
    })
}

fn parse<T: DeserializeOwned>(body: &str) -> Option<T> {
    if body.len() > REPLY_LIMIT {
        return None;
    }
    serde_json::from_str(body).ok()
}

fn mib(bytes: f64) -> String {
    if bytes.is_finite() && bytes >= 0.0 {
        format!("{:.1} MiB", bytes / (1024.0 * 1024.0))
    } else {
        UNAVAILABLE.into()
    }
}

impl Snapshot {
    fn report(&self) -> String {
        let mut rows = Vec::with_capacity(7);
        if let Some(heap) = &self.heap {
            rows.push(format!(
                "JavaScript heap (V8 isolate)    {} used · {} allocated",
                mib(heap.used_size),
                mib(heap.total_size),
            ));
            if let Some(bytes) = heap.embedder_heap_used_size {
                rows.push(format!("Embedder heap used    {}", mib(bytes)));
            }
            if let Some(bytes) = heap.backing_storage_size {
                rows.push(format!(
                    "Array buffer and external string backing    {}",
                    mib(bytes)
                ));
            }
        } else {
            rows.push(format!("JavaScript heap    {UNAVAILABLE}"));
        }
        if let Some(dom) = &self.dom {
            rows.push(format!(
                "Renderer DOM    {} documents · {} nodes · {} JavaScript event listeners",
                dom.documents, dom.nodes, dom.js_event_listeners,
            ));
        } else {
            rows.push(format!("Renderer DOM    {UNAVAILABLE}"));
        }
        if let Some(page) = &self.page {
            rows.push(format!(
                "Connected elements    {} X post elements · {} videos · {} images",
                page.posts, page.videos, page.images,
            ));
            rows.push(format!(
                "Lightweight X active    {}",
                u8::from(page.lightweight_x_active),
            ));
            if page.videos > 0 {
                rows.push(format!(
                    "Video states    {} paused · {} preload disabled · {} with frame history",
                    page.paused, page.no_preload, page.with_frames
                ));
                let buffered = if page.buffered_seconds.is_finite() && page.buffered_seconds >= 0.0
                {
                    format!("{:.1} s buffered in total", page.buffered_seconds)
                } else {
                    format!("buffered time {UNAVAILABLE}")
                };
                let dimensions = if page.width > 0 && page.height > 0 {
                    format!("largest intrinsic frame {} × {}", page.width, page.height)
                } else {
                    format!("intrinsic dimensions {UNAVAILABLE}")
                };
                let scope = if page.media_limited {
                    " (partial sample)"
                } else {
                    ""
                };
                rows.push(format!("Video{scope}    {buffered} · {dimensions}"));
            }
        } else {
            rows.push(format!("Connected elements    {UNAVAILABLE}"));
        }
        rows.push(String::new());
        rows.push("One-time readings from separate browser calls. The heap can include other contexts in the same V8 isolate. Element counts cover the top-level document. Buffered time measures playback duration. Browser RAM, decoded media, GPU memory, and memory leaks require separate measurements.".into());
        rows.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_x_and_twitter_https_origins() {
        assert!(supported_page("https://x.com/home"));
        assert!(supported_page("https://www.twitter.com/user/status/1"));
        assert!(!supported_page("http://x.com/home"));
        assert!(!supported_page("https://x.com:444/home"));
        assert!(!supported_page("https://x.com.example.org/home"));
        assert!(!supported_page("https://x.com@example.org/home"));
    }

    #[test]
    fn formats_only_known_aggregate_fields_and_independent_results() {
        let text = Snapshot {
            heap: parse(r#"{"usedSize":1048576,"totalSize":2097152,"extra":"https://example.org"}"#),
            dom: None,
            page: parse(r#"{"posts":5,"videos":2,"images":7,"paused":2,"noPreload":1,"withFrames":1,"bufferedSeconds":5.125,"width":640,"height":360,"mediaLimited":true,"lightweightXActive":true}"#),
        }
        .report();
        assert!(text.contains("1.0 MiB used · 2.0 MiB allocated"));
        assert!(text.contains("Renderer DOM    unavailable"));
        assert!(text.contains("5 X post elements · 2 videos · 7 images"));
        assert!(text.contains("Lightweight X active    1"));
        assert!(text.contains(
            "Video (partial sample)    5.1 s buffered in total · largest intrinsic frame 640 × 360"
        ));
        assert!(!text.contains("https://example.org"));
    }

    #[test]
    fn fails_closed_on_missing_oversize_or_non_numeric_replies() {
        assert!(parse::<Page>("null").is_none());
        assert!(parse::<Dom>(r#"{"documents":0,"nodes":"html","jsEventListeners":0}"#).is_none());
        assert!(parse::<Heap>(&" ".repeat(REPLY_LIMIT + 1)).is_none());
    }
}
