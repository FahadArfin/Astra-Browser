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
    const secondsPerVideoLimit = 86400;
    const offscreenDistance = 320;
    const viewportHeight = window.innerHeight;
    const emptyAggregate = () => ({__proto__: null, count: 0, buffered: 0, seconds: 0});
    const blob = emptyAggregate();
    const direct = emptyAggregate();
    const other = emptyAggregate();
    const offscreen = emptyAggregate();
    function addVideo(aggregate, seconds) {
        aggregate.count++;
        if (seconds > 0) aggregate.buffered++;
        aggregate.seconds += seconds;
    }

    const lightweightX = document[Symbol.for('astra.lightweightX')];
    const lightweightXActive = typeof lightweightX === 'function';
    const counter = value => Number.isSafeInteger(value) && value > 0 ?
        Math.min(value, 0xffffffff) : 0;
    let mediaLimited = videos.length > videoLimit;
    let bufferedSeconds = 0, paused = 0, noPreload = 0, withFrames = 0;
    let played = 0, withMediaKeys = 0, withRemotePlayback = 0;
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
        if (video.played.length > 0) played++;
        if (video.mediaKeys) withMediaKeys++;
        const remoteState = video.remote?.state;
        if (remoteState === 'connecting' || remoteState === 'connected') withRemotePlayback++;

        const ranges = video.buffered;
        mediaLimited ||= ranges.length > rangeLimit;
        let seconds = 0;
        for (let r = 0; r < Math.min(ranges.length, rangeLimit); r++) {
            const duration = ranges.end(r) - ranges.start(r);
            if (!Number.isFinite(duration) || duration < 0) {
                mediaLimited = true;
                continue;
            }
            seconds += duration;
            if (seconds > secondsPerVideoLimit) {
                seconds = secondsPerVideoLimit;
                mediaLimited = true;
                break;
            }
        }
        bufferedSeconds += seconds;
        // Only the source category leaves the page. Never return a source identifier.
        const source = video.srcObject ? '' : (video.currentSrc || video.src);
        if (source.startsWith('blob:')) addVideo(blob, seconds);
        else if (/^https?:/i.test(source)) addVideo(direct, seconds);
        else addVideo(other, seconds);

        const rect = video.getBoundingClientRect();
        if (rect.width > 0 && rect.height > 0 &&
            (rect.bottom < -offscreenDistance || rect.top > viewportHeight + offscreenDistance)) {
            addVideo(offscreen, seconds);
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
        played, withMediaKeys, withRemotePlayback,
        blob, direct, other, offscreen,
        lightweightXActive,
        smartAutoplay: lightweightXActive && !!lightweightX.smart,
        released: lightweightXActive ? counter(lightweightX.released) : 0,
        deferred: lightweightXActive ? counter(lightweightX.deferred) : 0,
        held: lightweightXActive ? counter(lightweightX.held) : 0,
        assignments: lightweightXActive ? counter(lightweightX.assignments) : 0,
        holds: lightweightXActive ? counter(lightweightX.holds) : 0,
        resumed: lightweightXActive ? counter(lightweightX.resumed) : 0,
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
struct VideoAggregate {
    count: u32,
    buffered: u32,
    seconds: f64,
}

impl VideoAggregate {
    fn report(&self, label: &str) -> String {
        format!(
            "Video {label}    {} total · {} with buffers · {}",
            self.count,
            self.buffered,
            buffered_time(self.seconds, "")
        )
    }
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
    smart_autoplay: bool,
    released: u32,
    deferred: u32,
    held: u32,
    resumed: u32,
    assignments: u32,
    holds: u32,
    played: u32,
    with_media_keys: u32,
    with_remote_playback: u32,
    blob: VideoAggregate,
    direct: VideoAggregate,
    other: VideoAggregate,
    offscreen: VideoAggregate,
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

fn buffered_time(seconds: f64, qualifier: &str) -> String {
    if seconds.is_finite() && seconds >= 0.0 {
        format!("{seconds:.1} s buffered{qualifier}")
    } else {
        format!("buffered time {UNAVAILABLE}")
    }
}

impl Snapshot {
    fn report(&self) -> String {
        let mut rows = Vec::with_capacity(16);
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
            if page.lightweight_x_active {
                rows.push(format!(
                    "Smart Autoplay    {}",
                    if page.smart_autoplay { "on" } else { "off" }
                ));
                rows.push(format!(
                    "Video source actions (Lightweight X)    {} buffers released · {} preload hints · {} blob videos currently held · {} blob videos restored in total",
                    page.released, page.deferred, page.held, page.resumed,
                ));
                rows.push(format!(
                    "Video attachment    {} connected blob assignments · {} deferrals in total",
                    page.assignments, page.holds,
                ));
            }
            if page.videos > 0 {
                rows.push(format!(
                    "Video states    {} paused · {} preload disabled · {} with frame history · {} with played ranges",
                    page.paused, page.no_preload, page.with_frames, page.played
                ));
                let buffered = buffered_time(page.buffered_seconds, " in total");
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
                rows.push(page.blob.report("with blob sources"));
                rows.push(page.direct.report("with HTTP(S) sources"));
                rows.push(page.other.report("with other or unassigned sources"));
                rows.push(
                    page.offscreen
                        .report("more than 320 px above or below the viewport"),
                );
                rows.push(format!(
                    "Video protected playback    {} with media keys · {} using or connecting to remote playback",
                    page.with_media_keys, page.with_remote_playback
                ));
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
            heap: parse(
                r#"{"usedSize":1048576,"totalSize":2097152,"extra":"https://example.org"}"#,
            ),
            dom: None,
            page: parse(
                r#"{
                    "posts":5,"videos":2,"images":7,"paused":2,"noPreload":1,
                    "withFrames":1,"played":1,"withMediaKeys":1,"withRemotePlayback":0,
                    "bufferedSeconds":5.125,"width":640,"height":360,"mediaLimited":true,
                    "lightweightXActive":true,"smartAutoplay":true,"released":4,"deferred":8,"held":1,"resumed":6,"assignments":9,"holds":7,
                    "blob":{"count":1,"buffered":1,"seconds":3},
                    "direct":{"count":1,"buffered":1,"seconds":2.125},
                    "other":{"count":0,"buffered":0,"seconds":0},
                    "offscreen":{"count":1,"buffered":1,"seconds":3},
                    "source":"https://example.org"
                }"#,
            ),
        }
        .report();
        assert!(text.contains("1.0 MiB used · 2.0 MiB allocated"));
        assert!(text.contains("Renderer DOM    unavailable"));
        assert!(text.contains("5 X post elements · 2 videos · 7 images"));
        assert!(text.contains("Smart Autoplay    on"));
        assert!(text.contains("Lightweight X active    1"));
        assert!(text.contains(
            "Video source actions (Lightweight X)    4 buffers released · 8 preload hints · 1 blob videos currently held · 6 blob videos restored in total"
        ));
        assert!(text.contains("9 connected blob assignments · 7 deferrals in total"));
        assert!(text.contains("1 with frame history · 1 with played ranges"));
        assert!(text.contains(
            "Video (partial sample)    5.1 s buffered in total · largest intrinsic frame 640 × 360"
        ));
        assert!(
            text.contains("Video with blob sources    1 total · 1 with buffers · 3.0 s buffered")
        );
        assert!(text
            .contains("Video with HTTP(S) sources    1 total · 1 with buffers · 2.1 s buffered"));
        assert!(text.contains(
            "Video more than 320 px above or below the viewport    1 total · 1 with buffers · 3.0 s buffered"
        ));
        assert!(text.contains("1 with media keys · 0 using or connecting to remote playback"));
        assert!(!text.contains("https://example.org"));
    }

    #[test]
    fn fails_closed_on_missing_oversize_or_non_numeric_replies() {
        assert!(parse::<Page>("null").is_none());
        assert!(parse::<Dom>(r#"{"documents":0,"nodes":"html","jsEventListeners":0}"#).is_none());
        assert!(
            parse::<VideoAggregate>(r#"{"count":1,"buffered":1,"seconds":"blob:x"}"#).is_none()
        );
        assert!(parse::<Heap>(&" ".repeat(REPLY_LIMIT + 1)).is_none());
    }
}
