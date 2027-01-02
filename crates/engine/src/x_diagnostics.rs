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

    const nodeLimit = 50000;
    const videoLimit = 200;
    const imageLimit = 600;
    const sourceLimit = 4096;
    const rangeLimit = 32;
    const secondsPerVideoLimit = 86400;
    const offscreenDistance = 320;
    const htmlNamespace = 'http://www.w3.org/1999/xhtml';
    const svgNamespace = 'http://www.w3.org/2000/svg';
    const connected = {
        __proto__: null,
        nodes: 1, elements: 0, textNodes: 0, posts: 0,
        videos: 0, images: 0, audio: 0, pictures: 0, sources: 0, canvases: 0, svgs: 0,
        iframes: 0, limited: false,
    };
    const videos = [];
    const images = [];
    // TreeWalker stays in the top document's light DOM, including the document node.
    // Cap traversal independently of the number of media elements it encounters.
    const walker = document.createTreeWalker(document, NodeFilter.SHOW_ALL);
    let node;
    while ((node = walker.nextNode())) {
        if (connected.nodes === nodeLimit) {
            connected.limited = true;
            break;
        }
        connected.nodes++;
        if (node.nodeType === Node.TEXT_NODE) connected.textNodes++;
        if (node.nodeType !== Node.ELEMENT_NODE) continue;
        connected.elements++;
        if (node.matches('article, [role="article"], [data-testid="tweet"], [data-testid="post"]')) {
            connected.posts++;
        }
        if (node.namespaceURI === svgNamespace && node.localName === 'svg') connected.svgs++;
        if (node.namespaceURI !== htmlNamespace) continue;
        switch (node.localName) {
            case 'video':
                connected.videos++;
                if (videos.length < videoLimit) videos.push(node);
                break;
            case 'img':
                connected.images++;
                if (images.length < imageLimit) images.push(node);
                break;
            case 'audio': connected.audio++; break;
            case 'picture': connected.pictures++; break;
            case 'source': connected.sources++; break;
            case 'canvas': connected.canvases++; break;
            case 'iframe': connected.iframes++; break;
        }
    }
    const emptyAggregate = () => ({__proto__: null, count: 0, buffered: 0, seconds: 0});
    const blob = emptyAggregate();
    const direct = emptyAggregate();
    const other = emptyAggregate();
    const offscreen = emptyAggregate();
    const emptyPlayback = () => ({__proto__: null, media: emptyAggregate(), played: 0,
        quality: {__proto__: null, qualityVideos: 0, total: 0, dropped: 0}});
    const playingVideos = emptyPlayback();
    const pausedVideos = emptyPlayback();
    const frames = {__proto__: null, qualityVideos: 0, decodeVideos: 0, total: 0, dropped: 0, decoded: 0};
    const posterSources = new Set();
    function addVideo(aggregate, seconds) {
        aggregate.count++;
        if (seconds > 0) aggregate.buffered++;
        aggregate.seconds += seconds;
    }

    const lightweightX = document[Symbol.for('astra.lightweightX')];
    const lightweightXActive = typeof lightweightX === 'function';
    const validCounter = value => Number.isSafeInteger(value) && value >= 0;
    const counter = value => validCounter(value) ?
        Math.min(value, 0xffffffff) : 0;
    const frameStats = lightweightXActive ? lightweightX.frameStats : null;
    const videoIntervals = frameStats ? {
        __proto__: null,
        startFrames: counter(frameStats.startFrames),
        startDrops: counter(frameStats.startDrops),
        steadyFrames: counter(frameStats.steadyFrames),
        steadyDrops: counter(frameStats.steadyDrops),
        scrollFrames: counter(frameStats.scrollFrames),
        scrollDrops: counter(frameStats.scrollDrops),
        stalls: counter(frameStats.stalls),
    } : null;
    function addQuality(aggregate, total, dropped) {
        aggregate.qualityVideos++;
        aggregate.total += total;
        aggregate.dropped += dropped;
    }
    let mediaLimited = connected.limited || connected.videos > videoLimit;
    let playingAhead = 0, bufferedSeconds = 0, noPreload = 0, withFrames = 0;
    let withMediaKeys = 0, withRemotePlayback = 0;
    let width = 0;
    let height = 0;
    const viewportHeight = videos.length > 0 || images.length > 0 ? window.innerHeight : 0;
    const viewportWidth = images.length > 0 ? window.innerWidth : 0;
    for (const video of videos) {
        if (video.videoWidth * video.videoHeight > width * height) {
            width = video.videoWidth;
            height = video.videoHeight;
        }
        const playback = video.paused ? pausedVideos : playingVideos;
        if (video.preload === 'none') noPreload++;
        const quality = video.getVideoPlaybackQuality?.();
        if (validCounter(quality?.totalVideoFrames) && validCounter(quality?.droppedVideoFrames)) {
            const total = counter(quality.totalVideoFrames);
            const dropped = counter(quality.droppedVideoFrames);
            addQuality(frames, total, dropped);
            addQuality(playback.quality, total, dropped);
        }
        if (quality?.totalVideoFrames > 0) withFrames++;
        const decoded = video.webkitDecodedFrameCount;
        if (validCounter(decoded)) {
            frames.decodeVideos++;
            frames.decoded += counter(decoded);
        }
        if (video.played.length > 0) playback.played++;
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
            // Count only the uninterrupted range containing the playhead.
            // Old ranges retained for rewind do not protect against a stall.
            if (!video.paused && ranges.start(r) <= video.currentTime && video.currentTime < ranges.end(r)) {
                playingAhead += Math.min(secondsPerVideoLimit, ranges.end(r) - video.currentTime);
            }
            seconds += duration;
            if (seconds > secondsPerVideoLimit) {
                seconds = secondsPerVideoLimit;
                mediaLimited = true;
                break;
            }
        }
        bufferedSeconds += seconds;
        addVideo(playback.media, seconds);
        // Only the source category leaves the page. Never return a source identifier.
        const source = video.srcObject ? '' : (video.currentSrc || video.src);
        if (source.startsWith('blob:')) addVideo(blob, seconds);
        else if (/^https?:/i.test(source)) addVideo(direct, seconds);
        else addVideo(other, seconds);

        const poster = video.poster;
        if (poster && poster.length <= sourceLimit) posterSources.add(poster);

        const rect = video.getBoundingClientRect();
        if (rect.width > 0 && rect.height > 0 &&
            (rect.bottom < -offscreenDistance || rect.top > viewportHeight + offscreenDistance)) {
            addVideo(offscreen, seconds);
        }
    }

    const emptyImageArea = () => ({__proto__: null, count: 0, pixels: 0});
    const imageArea = {
        __proto__: null, limited: connected.limited || connected.images > imageLimit,
        total: emptyImageArea(), media: emptyImageArea(), avatars: emptyImageArea(),
        posters: emptyImageArea(), other: emptyImageArea(),
        visible: emptyImageArea(), near: emptyImageArea(), far: emptyImageArea(), noBox: emptyImageArea(),
    };
    const uniqueImages = new Map();
    for (const image of images) {
        const pixels = image.naturalWidth * image.naturalHeight;
        const source = image.currentSrc;
        if (!source || pixels === 0) continue;
        // Use only dimensions already known to the page. URLs stay in this invocation.
        if (source.length > sourceLimit || !validCounter(pixels) || pixels > 0xffffffff) {
            imageArea.limited = true;
            continue;
        }
        const rect = image.getBoundingClientRect();
        const distance = rect.width > 0 && rect.height > 0 ?
            Math.max(0, -rect.right, rect.left - viewportWidth, -rect.bottom, rect.top - viewportHeight) : Infinity;
        const existing = uniqueImages.get(source);
        if (existing) {
            // Count the source once, using its largest known dimensions and nearest copy.
            existing.pixels = Math.max(existing.pixels, pixels);
            existing.distance = Math.min(existing.distance, distance);
        } else {
            uniqueImages.set(source, {pixels, distance});
        }
    }
    function addImage(aggregate, pixels) {
        aggregate.count++;
        aggregate.pixels += pixels;
    }
    for (const [source, {pixels, distance}] of uniqueImages) {
        const family = /^https:\/\/pbs\.twimg\.com\/([^/?#]+)/i.exec(source)?.[1];
        let category = imageArea.other;
        if (posterSources.has(source) ||
            ['tweet_video_thumb', 'ext_tw_video_thumb', 'amplify_video_thumb'].includes(family)) {
            category = imageArea.posters;
        } else if (family === 'media') {
            category = imageArea.media;
        } else if (family === 'profile_images') {
            category = imageArea.avatars;
        }
        const position = distance === 0 ? imageArea.visible :
            distance <= offscreenDistance ? imageArea.near :
            Number.isFinite(distance) ? imageArea.far : imageArea.noBox;
        addImage(imageArea.total, pixels);
        addImage(category, pixels);
        addImage(position, pixels);
    }

    return {
        __proto__: null,
        connected,
        imageArea, frames, videoIntervals, playingVideos, pausedVideos,
        playingAhead, bufferedSeconds, noPreload, withFrames,
        width,
        height,
        mediaLimited,
        withMediaKeys, withRemotePlayback,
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
struct PlaybackQuality {
    quality_videos: u32,
    total: u64,
    dropped: u64,
}

impl PlaybackQuality {
    fn report(&self) -> String {
        if self.quality_videos == 0 {
            format!("playback quality {UNAVAILABLE}")
        } else {
            format!(
                "{} playback frames · {} dropped · {} reporting quality",
                self.total, self.dropped, self.quality_videos,
            )
        }
    }
}

#[derive(Deserialize)]
struct VideoPlayback {
    media: VideoAggregate,
    played: u32,
    quality: PlaybackQuality,
}

impl VideoPlayback {
    fn report(&self, label: &str) -> String {
        format!(
            "{} · {} with played ranges · {}",
            self.media.report(label),
            self.played,
            self.quality.report()
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VideoFrames {
    #[serde(flatten)]
    quality: PlaybackQuality,
    decode_videos: u32,
    decoded: u64,
}

impl VideoFrames {
    fn report(&self) -> String {
        let decoded = if self.decode_videos == 0 {
            format!("decoded frames {UNAVAILABLE}")
        } else {
            format!(
                "{} decoded frames · {} reporting decode",
                self.decoded, self.decode_videos
            )
        };
        let quality = self.quality.report();
        format!("Video frame counters    {decoded} · {quality}")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VideoIntervals {
    start_frames: u32,
    start_drops: u32,
    steady_frames: u32,
    steady_drops: u32,
    scroll_frames: u32,
    scroll_drops: u32,
    stalls: u32,
}

impl VideoIntervals {
    fn report(&self) -> String {
        format!(
            "Video intervals    startup {} frames / {} dropped · steady {} frames / {} dropped · scrolling {} frames / {} dropped · {} stalls",
            self.start_frames,
            self.start_drops,
            self.steady_frames,
            self.steady_drops,
            self.scroll_frames,
            self.scroll_drops,
            self.stalls,
        )
    }
}

#[derive(Deserialize)]
struct ImageAggregate {
    count: u32,
    pixels: u64,
}

impl ImageAggregate {
    fn report(&self, label: &str) -> String {
        let unit = if self.count == 1 { "source" } else { "sources" };
        format!(
            "Image {label}    {} unique {unit} · {} px²",
            self.count, self.pixels
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageArea {
    limited: bool,
    total: ImageAggregate,
    media: ImageAggregate,
    avatars: ImageAggregate,
    posters: ImageAggregate,
    other: ImageAggregate,
    visible: ImageAggregate,
    near: ImageAggregate,
    far: ImageAggregate,
    no_box: ImageAggregate,
}

impl ImageArea {
    fn report(&self, rows: &mut Vec<String>) {
        rows.extend([
            self.total.report(if self.limited {
                "natural pixel area (partial sample)"
            } else {
                "natural pixel area"
            }),
            self.media.report("media"),
            self.avatars.report("avatars"),
            self.posters.report("posters"),
            self.other.report("other"),
            self.visible.report("in viewport"),
            self.near.report("within 320 px of viewport"),
            self.far.report("more than 320 px from viewport"),
            self.no_box.report("without layout box"),
        ]);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectedDom {
    nodes: u32,
    elements: u32,
    text_nodes: u32,
    posts: u32,
    videos: u32,
    images: u32,
    audio: u32,
    pictures: u32,
    sources: u32,
    canvases: u32,
    svgs: u32,
    iframes: u32,
    limited: bool,
}

impl ConnectedDom {
    fn report(&self, dom: Option<&Dom>, rows: &mut Vec<String>) {
        let scope = if self.limited { " (partial walk)" } else { "" };
        rows.push(format!(
            "Connected DOM{scope}    {} nodes · {} elements · {} text nodes",
            self.nodes, self.elements, self.text_nodes,
        ));
        if let Some(dom) = dom {
            let difference = i128::from(dom.nodes) - i128::from(self.nodes);
            rows.push(format!(
                "Renderer nodes minus counted connected nodes    {difference:+}",
            ));
        }
        rows.push(format!(
            "Connected elements{scope}    {} X post elements · {} videos · {} images · {} audio · {} pictures · {} media sources · {} canvases · {} SVGs · {} iframes",
            self.posts,
            self.videos,
            self.images,
            self.audio,
            self.pictures,
            self.sources,
            self.canvases,
            self.svgs,
            self.iframes,
        ));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    connected: ConnectedDom,
    buffered_seconds: f64,
    playing_ahead: Option<f64>,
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
    with_media_keys: u32,
    with_remote_playback: u32,
    blob: VideoAggregate,
    direct: VideoAggregate,
    other: VideoAggregate,
    offscreen: VideoAggregate,
    frames: VideoFrames,
    playing_videos: VideoPlayback,
    paused_videos: VideoPlayback,
    video_intervals: Option<VideoIntervals>,
    image_area: ImageArea,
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
        let mut rows = Vec::with_capacity(33);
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
            page.connected.report(self.dom.as_ref(), &mut rows);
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
            if let Some(intervals) = &page.video_intervals {
                rows.push(intervals.report());
            }
            if page.connected.videos > 0 {
                rows.push(format!(
                    "Video states    {} paused · {} preload disabled · {} with frame history · {} with played ranges",
                    page.paused_videos.media.count, page.no_preload, page.with_frames,
                    u64::from(page.paused_videos.played) + u64::from(page.playing_videos.played),
                ));
                rows.push(page.frames.report());
                rows.push(page.playing_videos.report("unpaused at sample"));
                rows.push(page.paused_videos.report("paused at sample"));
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
                if let Some(ahead) = page.playing_ahead {
                    rows.push(format!(
                        "Video ahead{scope}    {}",
                        buffered_time(ahead, " ahead across unpaused players")
                    ));
                }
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
            page.image_area.report(&mut rows);
        } else {
            rows.push(format!("Connected DOM    {UNAVAILABLE}"));
        }
        rows.push(String::new());
        rows.push("One-time readings from separate browser calls. The heap can include other contexts in the same V8 isolate. The connected walk counts up to 50,000 nodes in the top document, including the document itself, and skips shadow trees, iframe documents and detached nodes. The renderer difference reflects the different scopes and sample times and cannot isolate detached nodes. Buffered time measures playback duration. Frames grouped by pause state reflect each video's history through the sample. Video intervals count frames observed by Lightweight X during this page visit. Image area uses intrinsic dimensions already available on image elements, including poster thumbnails, and assigns each source to its nearest occurrence. Browser RAM, decoded media memory, GPU memory, and memory leaks require separate measurements.".into());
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
            dom: parse(r#"{"documents":2,"nodes":1150,"jsEventListeners":42}"#),
            page: parse(
                r#"{
                    "connected":{"nodes":1000,"elements":579,"textNodes":400,"posts":5,
                        "videos":2,"images":7,"audio":1,"pictures":2,"sources":3,
                        "canvases":4,"svgs":15,"iframes":1,"limited":false},
                    "noPreload":1,
                    "withFrames":2,"withMediaKeys":1,"withRemotePlayback":0,
                    "bufferedSeconds":5.125,"width":640,"height":360,"mediaLimited":true,
                    "lightweightXActive":true,"smartAutoplay":true,"released":4,"deferred":8,"held":1,"resumed":6,"assignments":9,"holds":7,
                    "blob":{"count":1,"buffered":1,"seconds":3},
                    "direct":{"count":1,"buffered":1,"seconds":2.125},
                    "other":{"count":0,"buffered":0,"seconds":0},
                    "offscreen":{"count":1,"buffered":1,"seconds":3},
                    "frames":{"qualityVideos":2,"decodeVideos":1,"total":37,"dropped":2,"decoded":35},
                    "playingVideos":{"media":{"count":1,"buffered":1,"seconds":2.125},"played":1,"quality":{"qualityVideos":1,"total":27,"dropped":1}},
                    "pausedVideos":{"media":{"count":1,"buffered":1,"seconds":3},"played":1,"quality":{"qualityVideos":1,"total":10,"dropped":1}},
                    "videoIntervals":{"startFrames":10,"startDrops":1,"steadyFrames":20,"steadyDrops":2,"scrollFrames":30,"scrollDrops":3,"stalls":4,"extra":"https://example.org"},
                    "imageArea":{
                        "limited":true,"total":{"count":4,"pixels":128000},
                        "media":{"count":1,"pixels":96000},"avatars":{"count":1,"pixels":4000},
                        "posters":{"count":1,"pixels":8000},"other":{"count":1,"pixels":20000},
                        "visible":{"count":2,"pixels":100000},"near":{"count":0,"pixels":0},
                        "far":{"count":1,"pixels":8000},"noBox":{"count":1,"pixels":20000}
                    },
                    "source":"https://example.org"
                }"#,
            ),
        }
        .report();
        assert!(text.contains("1.0 MiB used · 2.0 MiB allocated"));
        assert!(text
            .contains("Renderer DOM    2 documents · 1150 nodes · 42 JavaScript event listeners"));
        assert!(text.contains("Connected DOM    1000 nodes · 579 elements · 400 text nodes"));
        assert!(text.contains("Renderer nodes minus counted connected nodes    +150"));
        assert!(text.contains("5 X post elements · 2 videos · 7 images"));
        assert!(text
            .contains("1 audio · 2 pictures · 3 media sources · 4 canvases · 15 SVGs · 1 iframes"));
        assert!(text.contains("Smart Autoplay    on"));
        assert!(text.contains("Lightweight X active    1"));
        assert!(text.contains(
            "Video source actions (Lightweight X)    4 buffers released · 8 preload hints · 1 blob videos currently held · 6 blob videos restored in total"
        ));
        assert!(text.contains("9 connected blob assignments · 7 deferrals in total"));
        assert!(text.contains("2 with frame history · 2 with played ranges"));
        assert!(text.contains("Video frame counters    35 decoded frames · 1 reporting decode · 37 playback frames · 2 dropped · 2 reporting quality"));
        assert!(text.contains("Video unpaused at sample    1 total · 1 with buffers · 2.1 s buffered · 1 with played ranges · 27 playback frames · 1 dropped · 1 reporting quality"));
        assert!(text.contains("Video paused at sample    1 total · 1 with buffers · 3.0 s buffered · 1 with played ranges · 10 playback frames · 1 dropped · 1 reporting quality"));
        assert!(text.contains("Video intervals    startup 10 frames / 1 dropped · steady 20 frames / 2 dropped · scrolling 30 frames / 3 dropped · 4 stalls"));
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
        assert!(text.contains(
            "Image natural pixel area (partial sample)    4 unique sources · 128000 px²"
        ));
        assert!(text.contains("Image media    1 unique source · 96000 px²"));
        assert!(text.contains("Image more than 320 px from viewport    1 unique source · 8000 px²"));
        assert!(!text.contains("https://example.org"));
    }

    #[test]
    fn reports_a_partial_walk_and_a_signed_difference_from_renderer_nodes() {
        let connected = parse::<ConnectedDom>(
            r#"{"nodes":50000,"elements":49999,"textNodes":0,"posts":0,"videos":0,"images":0,
                "audio":0,"pictures":0,"sources":0,"canvases":0,"svgs":0,"iframes":0,"limited":true}"#,
        )
        .unwrap();
        let mut rows = Vec::new();
        connected.report(None, &mut rows);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("Connected DOM (partial walk)    50000 nodes · 49999 elements"));
        assert!(rows[1].contains("Connected elements (partial walk)"));
        let dom = Dom {
            documents: 1,
            nodes: 49800,
            js_event_listeners: 0,
        };
        rows.clear();
        connected.report(Some(&dom), &mut rows);
        assert_eq!(
            rows[1],
            "Renderer nodes minus counted connected nodes    -200"
        );
    }

    #[test]
    fn page_script_sums_known_images_and_frame_counters_locally() {
        let fixture = r#"
            const assert = require('node:assert/strict');
            const vm = require('node:vm');
            const script = process.argv[1];
            const box = (left, top, width = 10, height = 10) =>
                ({left, top, width, height, right: left + width, bottom: top + height});
            const img = (currentSrc, naturalWidth, naturalHeight, rect) => ({
                currentSrc, naturalWidth, naturalHeight, getBoundingClientRect: () => rect,
                set src(value) { assert.fail('must not assign an image source'); },
                decode() { assert.fail('must not decode images'); },
            });
            const video = {
                poster: 'https://example.test/sensitive-poster',
                currentSrc: 'blob:sensitive-video', videoWidth: 640, videoHeight: 360,
                played: [], buffered: [], paused: true, preload: 'none',
                getBoundingClientRect: () => box(0, 0),
            };
            const images = [
                img('https://pbs.twimg.com/media/sensitive-photo', 100, 40, box(0, 1200)),
                img('https://pbs.twimg.com/media/sensitive-photo', 120, 50, box(900, 0)),
                img('https://pbs.twimg.com/profile_images/sensitive-avatar', 25, 40, box(20, 0)),
                img(video.poster, 30, 20, box(10, 10, 0, 0)),
                img('https://pbs.twimg.com/ext_tw_video_thumb/sensitive-thumbnail', 10, 20, box(0, 1200)),
                img('https://pbs.twimg.com.example.test/media/sensitive-other', 5, 10, box(0, 0)),
                img('https://example.test/sensitive-lazy', 0, 0, box(0, 0)),
            ];
            const videos = [{...video, webkitDecodedFrameCount: 11, paused: false,
                played: [{}], buffered: {length: 1, start: () => 2, end: () => 5},
                getVideoPlaybackQuality: () => ({totalVideoFrames: 10, droppedVideoFrames: 2}),
            }, {...video, buffered: {length: 1, start: () => 0, end: () => 4},
                getVideoPlaybackQuality: () => ({totalVideoFrames: 20, droppedVideoFrames: 1}),
            }, video];
            const element = (localName, properties = {}) => Object.defineProperties({
                nodeType: 1, localName, namespaceURI: 'http://www.w3.org/1999/xhtml',
                matches: () => false,
            }, Object.getOwnPropertyDescriptors(properties));
            function run(images, videos, frameStats, extra = []) {
                const window = {
                    get innerWidth() { assert.ok(images.length); return 800; },
                    get innerHeight() { assert.ok(images.length || videos.length); return 600; },
                };
                window.top = window;
                const location = {protocol: 'https:', port: '', hostname: 'x.com'};
                const NodeFilter = {SHOW_ALL: 0xffffffff};
                const Node = {ELEMENT_NODE: 1, TEXT_NODE: 3};
                const nodes = [
                    ...videos.map(video => element('video', video)),
                    ...images.map(image => Object.assign(Object.create(image), element('img'))),
                    ...extra,
                ];
                const document = {createTreeWalker(root, whatToShow) {
                    assert.equal(root, document);
                    assert.equal(whatToShow, NodeFilter.SHOW_ALL);
                    const iterator = nodes.values();
                    return {nextNode: () => iterator.next().value ?? null};
                }};
                if (frameStats) document[Symbol.for('astra.lightweightX')] = Object.assign(() => {}, {frameStats});
                const serialized = JSON.stringify(vm.runInNewContext(script,
                    {window, location, document, NodeFilter, Node}));
                assert.doesNotMatch(serialized, /sensitive|https:|blob:/);
                return JSON.parse(serialized);
            }
            const report = run(images, videos, {startFrames: 2, startDrops: 1,
                steadyFrames: 8, steadyDrops: 0, scrollFrames: 10, scrollDrops: -2,
                stalls: 2, source: 'https://example.test/sensitive-interval'}, [
                    element('article', {matches: () => true}),
                    element('audio'), element('picture'), element('source'), element('canvas'),
                    element('svg', {namespaceURI: 'http://www.w3.org/2000/svg'}),
                    element('iframe', {get contentDocument() { assert.fail('walked iframe document'); }}),
                    element('div', {get shadowRoot() { assert.fail('walked shadow tree'); }}),
                    {nodeType: 3}, {nodeType: 8},
                ]);
            assert.deepEqual(report.connected, {
                nodes: 21, elements: 18, textNodes: 1, posts: 1, videos: 3, images: 7,
                audio: 1, pictures: 1, sources: 1, canvases: 1, svgs: 1, iframes: 1, limited: false,
            });
            const aggregate = (count, pixels) => ({count, pixels});
            assert.deepEqual(report.frames, {qualityVideos: 2, decodeVideos: 1, total: 30, dropped: 3, decoded: 11});
            assert.deepEqual(report.playingVideos, {media: {count: 1, buffered: 1, seconds: 3},
                played: 1, quality: {qualityVideos: 1, total: 10, dropped: 2}});
            assert.deepEqual(report.pausedVideos, {media: {count: 2, buffered: 1, seconds: 4},
                played: 0, quality: {qualityVideos: 1, total: 20, dropped: 1}});
            assert.deepEqual(report.videoIntervals, {startFrames: 2, startDrops: 1, steadyFrames: 8,
                steadyDrops: 0, scrollFrames: 10, scrollDrops: 0, stalls: 2});
            assert.deepEqual(report.imageArea, {
                limited: false, total: aggregate(5, 7850),
                media: aggregate(1, 6000), avatars: aggregate(1, 1000),
                posters: aggregate(2, 800), other: aggregate(1, 50),
                visible: aggregate(2, 1050), near: aggregate(1, 6000),
                far: aggregate(1, 200), noBox: aggregate(1, 600),
            });
            const unused = {get currentSrc() { assert.fail('read past image limit'); }};
            const bounded = run([...Array(600).fill(images[0]), unused], []);
            assert.equal(bounded.connected.images, 601);
            assert.equal(bounded.imageArea.limited, true);
            assert.deepEqual(bounded.imageArea.total, aggregate(1, 4000));
            assert.equal(bounded.frames.decodeVideos, 0);
            assert.equal(bounded.videoIntervals, null);
            const exact = Array(49999).fill({nodeType: 3});
            assert.equal(run([], [], null, exact).connected.limited, false);
            const lookahead = {get nodeType() { assert.fail('counted past node cap'); }};
            const capped = run([], [], null, [...exact, lookahead]);
            assert.equal(capped.connected.nodes, 50000);
            assert.equal(capped.connected.textNodes, 49999);
            assert.equal(capped.connected.limited, true);
            assert.equal(capped.mediaLimited, true);
            assert.equal(capped.imageArea.limited, true);
        "#;
        let output = std::process::Command::new("node")
            .args(["-e", fixture, PAGE_STATS])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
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
