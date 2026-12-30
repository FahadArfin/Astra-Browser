//! Volatile, non-private WebView2 tab captures. A single worker streams PNG
//! scanlines into a thumbnail. No capture or decoded page is written to disk.
use png::{ColorType, Decoder, Limits, Transformations};
use std::{
    collections::VecDeque,
    io::Cursor,
    mem::size_of,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};

const MAX_INPUT: usize = 256 * 1024;
pub const MAX_RESTORE_ADDRESS: usize = 2048;
const WIDTH: usize = 320;
const HEIGHT: usize = 192;
// The engine's reduced 200 x 120 BGR image has a DWORD-aligned row stride.
const REDUCED_BITMAP_BYTES: usize = 200 * 3 * 120;
const LIMIT: usize = 20;
const REUSE_WINDOW: Duration = Duration::from_secs(2);
const UNSEEN_REUSE: Duration = Duration::from_secs(5);
const REDUCED_UNSEEN_REUSE: Duration = Duration::from_secs(15);
// A tab-switch burst should not keep moving controllers offscreen and
// issuing compositor readbacks even when each switch is to a different tab.
const CAPTURE_INTERVAL: Duration = Duration::from_millis(400);
const REDUCED_CAPTURE_INTERVAL: Duration = Duration::from_secs(1);
const UNSEEN_LIMIT: Duration = Duration::from_secs(90);
const REDUCED_UNSEEN_LIMIT: Duration = Duration::from_secs(30);
const IDLE_LIMIT: Duration = Duration::from_secs(10 * 60);
const REDUCED_IDLE_LIMIT: Duration = Duration::from_secs(2 * 60);
// Span the default 15-minute sleep delay, subject to the same eviction and
// byte budget as hover cards. Navigation and privacy can revoke it sooner.
const RESTORE_IDLE_LIMIT: Duration = Duration::from_secs(20 * 60);
const DECODER_IDLE_LIMIT: Duration = Duration::from_secs(2);
pub const DEFAULT_BUDGET: usize = 2 * 1024 * 1024;

struct Image {
    width: usize,
    height: usize,
    // Ready for StretchDIBits. Alpha has already been composited onto white.
    pixels: Box<[u8]>,
}

impl Image {
    fn bytes(&self) -> usize {
        self.pixels.len()
    }
}

// 24-bit BI_RGB stores BGR triples with each scanline padded to a DWORD.
fn stride(width: usize) -> usize {
    (width * 3).next_multiple_of(4)
}

struct Job {
    id: u64,
    restore_url: Option<Box<str>>,
    png: Vec<u8>,
    output_bytes: usize,
}

impl Job {
    fn bytes(&self) -> usize {
        self.png.capacity() + self.output_bytes + address_bytes(self.restore_url.as_deref())
    }
}

struct Running {
    id: u64,
    restore_url: Option<Box<str>>,
    bytes: usize,
    cancelled: Arc<AtomicBool>,
}

struct Cached {
    id: u64,
    restore_url: Option<Box<str>>,
    revision: u64,
    image: Image,
    cached_at: Instant,
    last_used: Instant,
}

impl Cached {
    fn bytes(&self) -> usize {
        self.image.bytes() + address_bytes(self.restore_url.as_deref())
    }

    fn unseen(&self) -> bool {
        self.last_used == self.cached_at
    }
}

fn address_bytes(address: Option<&str>) -> usize {
    address.map_or(0, str::len)
}

struct State {
    budget: usize,
    next_revision: u64,
    worker_active: bool,
    last_attempt: Option<Instant>,
    last_request: Option<Instant>,
    pending: Option<Job>,
    running: Option<Running>,
    recent: VecDeque<Cached>,
}

impl State {
    const fn new() -> Self {
        Self {
            budget: DEFAULT_BUDGET,
            next_revision: 0,
            worker_active: false,
            last_attempt: None,
            last_request: None,
            pending: None,
            running: None,
            recent: VecDeque::new(),
        }
    }

    fn capture_interval(&self) -> Duration {
        if self.budget < DEFAULT_BUDGET {
            REDUCED_CAPTURE_INTERVAL
        } else {
            CAPTURE_INTERVAL
        }
    }

    fn can_capture(&self) -> bool {
        self.budget != 0
            && self.pending.is_none()
            && self.running.is_none()
            && self
                .recent
                .back()
                .is_none_or(|entry| entry.cached_at.elapsed() >= self.capture_interval())
    }

    fn cached_bytes(&self) -> usize {
        self.recent.iter().map(Cached::bytes).sum()
    }

    fn bytes(&self) -> usize {
        self.cached_bytes()
            + self.pending.as_ref().map_or(0, Job::bytes)
            + self.running.as_ref().map_or(0, |job| job.bytes)
    }

    fn evict_one(&mut self) -> usize {
        // Preserve capture order for throttling while evicting unseen images
        // first, followed by images that were used least recently.
        let (index, _) = self
            .recent
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| (!entry.unseen(), entry.last_used))
            .expect("eviction requires a cached image");
        self.recent.remove(index).unwrap().bytes()
    }

    fn trim(&mut self, max_cached_bytes: usize) {
        let mut cached = self.cached_bytes();
        while cached > max_cached_bytes {
            cached -= self.evict_one();
        }
    }

    // Scanning tabs without opening any cards shouldn't populate the entire
    // cache. Keep a quarter of the payload budget available for unseen images,
    // allowing at least one standard thumbnail when the total budget permits.
    fn trim_unseen(&mut self) {
        let limit = (self.budget / 4).max(stride(WIDTH) * HEIGHT + MAX_RESTORE_ADDRESS);
        let mut unseen: usize = self
            .recent
            .iter()
            .filter(|entry| entry.unseen())
            .map(Cached::bytes)
            .sum();
        if unseen > limit {
            self.recent.retain(|entry| {
                if unseen > limit && entry.unseen() {
                    unseen -= entry.bytes();
                    return false;
                }
                true
            });
        }
    }

    fn expire_idle(&mut self, now: Instant) {
        let (unseen, viewed) = if self.budget < DEFAULT_BUDGET {
            (REDUCED_UNSEEN_LIMIT, REDUCED_IDLE_LIMIT)
        } else {
            (UNSEEN_LIMIT, IDLE_LIMIT)
        };
        // Most captures are never displayed. Reclaim those first during
        // long viewing sessions without shortening retention after a hover.
        self.recent.retain(|entry| {
            let limit = if entry.restore_url.is_some() {
                RESTORE_IDLE_LIMIT
            } else if entry.unseen() {
                unseen
            } else {
                viewed
            };
            now.duration_since(entry.last_used) < limit
        });
        if self.recent.is_empty() {
            self.recent = VecDeque::new();
        }
    }

    fn enqueue(&mut self, mut job: Job) -> bool {
        // A standard readback dispatched before pressure rose can still
        // arrive after set_budget revoked the worker. Reject it before the
        // worker starts, reserves pixels or evicts an existing card.
        if (self.budget < DEFAULT_BUDGET && job.output_bytes > REDUCED_BITMAP_BYTES)
            || self.pending.is_some()
            || self.running.as_ref().is_some_and(|running| {
                running.id == job.id && !running.cancelled.load(Ordering::Relaxed)
            })
        {
            return false;
        }
        let running = self.running.as_ref().map_or(0, |running| running.bytes);
        let reserved = running + job.output_bytes + address_bytes(job.restore_url.as_deref());
        let Some(available) = self.budget.checked_sub(reserved) else {
            return false;
        };
        let input_limit = available.min(MAX_INPUT);
        if job.png.len() > input_limit {
            return false;
        }
        // Base64 decoding may leave a couple of spare bytes. Keep the original
        // allocation and charge its full capacity unless it exceeds the cap.
        if job.png.capacity() > input_limit {
            job.png.shrink_to_fit();
            if job.png.capacity() > input_limit {
                return false;
            }
        }
        self.trim(available - job.png.capacity());
        self.pending = Some(job);
        true
    }

    fn start(&mut self) -> Option<(Job, Arc<AtomicBool>)> {
        let mut job = self.pending.take()?;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.running = Some(Running {
            id: job.id,
            bytes: job.bytes(),
            restore_url: job.restore_url.take(),
            cancelled: Arc::clone(&cancelled),
        });
        Some((job, cancelled))
    }

    fn clear(&mut self, id: u64) {
        self.recent.retain(|entry| entry.id != id);
        if self.pending.as_ref().is_some_and(|job| job.id == id) {
            self.pending = None;
        }
        if let Some(job) = self.running.as_ref().filter(|job| job.id == id) {
            job.cancelled.store(true, Ordering::Relaxed);
        }
    }

    fn cancel_work(&mut self) {
        self.pending = None;
        if let Some(job) = &self.running {
            job.cancelled.store(true, Ordering::Relaxed);
        }
    }

    fn set_budget(&mut self, max_bytes: usize) {
        let previous = self.budget;
        self.budget = max_bytes;
        if max_bytes < previous {
            self.cancel_work();
            if max_bytes == 0 {
                self.last_attempt = None;
                self.last_request = None;
                self.recent = VecDeque::new();
            } else {
                // A sudden drop in budget can leave several full-size
                // speculative bitmaps resident until the next idle sweep.
                // Discard those before evicting cards the user has opened.
                if max_bytes < DEFAULT_BUDGET {
                    // Prefer reduced cards under pressure. A navigation-
                    // matched image can share the trimmed budget until its
                    // tab is selected or the cache evicts it.
                    self.recent.retain(|entry| {
                        entry.restore_url.is_some()
                            || (max_bytes > DEFAULT_BUDGET / 4 && !entry.unseen())
                            || (entry.image.width <= 200 && entry.image.height <= 120)
                    });
                }
                self.trim_unseen();
                self.trim(max_bytes);
            }
        }
    }

    fn clear_all(&mut self) {
        self.cancel_work();
        self.last_attempt = None;
        self.last_request = None;
        self.recent = VecDeque::new();
    }

    fn finish(&mut self, image: Option<Image>) {
        let job = self.running.take().expect("worker started a preview job");
        let metadata = address_bytes(job.restore_url.as_deref());
        if let Some(image) = image.filter(|image| {
            !job.cancelled.load(Ordering::Relaxed) && image.bytes() + metadata <= job.bytes
        }) {
            self.recent.retain(|entry| entry.id != job.id);
            if self.recent.len() == LIMIT {
                self.evict_one();
            }
            let now = Instant::now();
            self.recent.push_back(Cached {
                id: job.id,
                restore_url: job.restore_url,
                revision: self.next_revision,
                image,
                cached_at: now,
                last_used: now,
            });
            self.next_revision = self.next_revision.wrapping_add(1);
            self.trim_unseen();
        }
    }

    fn get(&self, id: u64) -> Option<&Cached> {
        self.recent.iter().rev().find(|entry| entry.id == id)
    }

    fn can_restore(&self, id: u64, url: &str) -> bool {
        self.get(id)
            .is_some_and(|entry| entry.restore_url.as_deref() == Some(url))
    }

    fn is_fresh(&self, id: u64, now: Instant) -> bool {
        self.get(id)
            .is_some_and(|entry| now.duration_since(entry.cached_at) < REUSE_WINDOW)
    }

    fn should_capture(&self, id: u64) -> bool {
        // An early switch-back can revoke a capture after WebView2 has
        // already started reading the surface. Throttle attempts even if
        // no image made it to the cache. Completion must still be allowed.
        if !self.can_capture()
            || self
                .last_attempt
                .is_some_and(|at| at.elapsed() < self.capture_interval())
        {
            return false;
        }
        // Under elevated pressure start with text cards. In savings modes
        // allow one speculative image. A real hover or menu request, even
        // on a cache miss, enables subsequent captures for one idle window.
        if self.budget < DEFAULT_BUDGET
            && (self.budget <= DEFAULT_BUDGET / 4 || !self.recent.is_empty())
            && self
                .last_request
                .is_none_or(|at| at.elapsed() >= REDUCED_UNSEEN_LIMIT)
        {
            return false;
        }
        let Some(entry) = self.get(id) else {
            return true;
        };
        // Repeatedly switching between tabs rarely warrants a fresh readback
        // for a card nobody has opened. Navigation still clears it immediately.
        let reuse = if !entry.unseen() {
            REUSE_WINDOW
        } else if self.budget < DEFAULT_BUDGET {
            REDUCED_UNSEEN_REUSE
        } else {
            UNSEEN_REUSE
        };
        entry.cached_at.elapsed() >= reuse
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());
static WORK: Condvar = Condvar::new();

fn worker() {
    loop {
        let (job, cancelled) = {
            let mut state = STATE.lock().unwrap_or_else(|err| err.into_inner());
            let idle_since = Instant::now();
            loop {
                if let Some(job) = state.start() {
                    break job;
                }
                // Reuse the thread during a switch burst. The shell can keep
                // the decoded images without retaining the thread and stack.
                let wait = DECODER_IDLE_LIMIT.saturating_sub(idle_since.elapsed());
                if state.recent.is_empty() || wait.is_zero() {
                    // Serialize retirement with submission so new work can
                    // never be left waiting for an already retired worker.
                    state.worker_active = false;
                    return;
                }
                state = WORK
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|err| err.into_inner())
                    .0;
            }
        };
        let image = decode(&job.png, &cancelled);
        drop(job);
        STATE
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .finish(image);
        WORK.notify_all();
    }
}

/// Expire idle thumbnails on the shell's existing tick.
pub fn expire_idle() {
    if let Ok(mut state) = STATE.try_lock() {
        state.expire_idle(Instant::now());
    }
}

/// Whether the preview worker has capacity for a new capture.
pub fn can_capture() -> bool {
    STATE.try_lock().is_ok_and(|state| state.can_capture())
}

/// Check capacity and per-tab reuse together before dispatching a capture.
pub fn should_capture(id: u64) -> bool {
    STATE.try_lock().is_ok_and(|state| state.should_capture(id))
}

/// Record an actual dispatch and return whether to request a smaller surface.
/// Eligibility probes in the auto-float path must not consume this interval.
pub fn begin_capture() -> bool {
    let Ok(mut state) = STATE.try_lock() else {
        return true;
    };
    state.last_attempt = Some(Instant::now());
    state.budget < DEFAULT_BUDGET
}

/// Whether a successful capture is still cached and was stored within two seconds.
pub fn recent(id: u64) -> bool {
    STATE
        .try_lock()
        .is_ok_and(|state| state.is_fresh(id, Instant::now()))
}

/// Whether a device-local thumbnail still has its exact source in the cache.
/// On lock contention, defer pruning until the next tick or paint.
pub fn retains_revision(id: u64, revision: u64) -> bool {
    STATE.try_lock().map_or(true, |state| {
        state
            .get(id)
            .is_some_and(|entry| entry.revision == revision)
    })
}

/// Submit a non-private capture. Drop excess work instead of blocking the UI.
/// Private windows must never submit their bytes.
pub fn set(id: u64, bytes: Vec<u8>, restore_url: Option<Box<str>>) {
    if bytes.len() > MAX_INPUT {
        return;
    }
    let Ok(mut state) = STATE.try_lock() else {
        return;
    };
    // Read only the fixed IHDR prefix to reserve fitted pixels before the
    // worker allocates them. The PNG decoder validates the complete header.
    let Some(output_bytes) = png_output_bytes(&bytes) else {
        return;
    };
    if bytes.len() + output_bytes > state.budget {
        return;
    }
    if state.enqueue(Job {
        id,
        restore_url: restore_url.filter(|url| url.len() <= MAX_RESTORE_ADDRESS),
        png: bytes,
        output_bytes,
    }) {
        if state.worker_active {
            WORK.notify_all();
        } else {
            state.worker_active = thread::Builder::new()
                .name("astra-thumbnail".into())
                .spawn(worker)
                .is_ok();
            if !state.worker_active {
                // A transient thread creation failure must not strand the job.
                state.pending = None;
            }
        }
    }
}

/// Only a decoded entry captured for this exact address can be restored.
pub fn restore_available(id: u64, url: &str) -> bool {
    let Ok(mut state) = STATE.try_lock() else {
        return false;
    };
    state.expire_idle(Instant::now());
    state.can_restore(id, url)
}

/// Revoke cached, queued and in-flight previews on navigation or close.
pub fn clear(id: u64) {
    let mut state = STATE.lock().unwrap_or_else(|err| err.into_inner());
    state.clear(id);
    if state.worker_active && state.recent.is_empty() {
        WORK.notify_all();
    }
}

/// Set the byte budget for thumbnail payloads. Lowering it revokes queued and
/// in-flight captures and evicts the oldest cached images as needed.
pub fn set_budget(max_bytes: usize) {
    let mut state = STATE.lock().unwrap_or_else(|err| err.into_inner());
    if state.budget != max_bytes {
        state.set_budget(max_bytes);
        WORK.notify_all();
    }
    // A revoked job keeps its reservation until the worker drops its payload.
    while state.bytes() > state.budget {
        state = WORK.wait(state).unwrap_or_else(|err| err.into_inner());
    }
}

/// Revoke every preview and release cached and in-flight payloads.
pub fn clear_all() {
    let mut state = STATE.lock().unwrap_or_else(|err| err.into_inner());
    state.clear_all();
    WORK.notify_all();
    while state
        .running
        .as_ref()
        .is_some_and(|job| job.cancelled.load(Ordering::Relaxed))
    {
        state = WORK.wait(state).unwrap_or_else(|err| err.into_inner());
    }
}

/// Return the number of cached previews and bytes charged to the budget.
/// Bytes include reserved space for pending and in-flight captures. Temporary
/// PNG decoder workspace is separately bounded by the decoder's limits.
pub fn stats() -> (usize, usize) {
    let state = STATE.lock().unwrap_or_else(|err| err.into_inner());
    (state.recent.len(), state.bytes())
}

/// Record interest in a card, including misses, and check whether it can
/// currently use a thumbnail. A later paint still checks the cache again.
pub fn request(id: u64) -> bool {
    let Ok(mut state) = STATE.try_lock() else {
        return false;
    };
    let now = Instant::now();
    state.expire_idle(now);
    if state.budget != 0 {
        state.last_request = Some(now);
    }
    state.get(id).is_some()
}

/// Check for a decoded thumbnail without extending its life or enabling captures.
/// Predictive preparation is skipped under every reduced preview budget.
pub fn can_warm(id: u64) -> bool {
    let Ok(mut state) = STATE.try_lock() else {
        return false;
    };
    if state.budget < DEFAULT_BUDGET {
        return false;
    }
    state.expire_idle(Instant::now());
    state.get(id).is_some()
}

// Fit to the bounds without stretching.
fn fit(w: usize, h: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    if w * max_h >= h * max_w {
        (max_w, (h * max_w / w).max(1))
    } else {
        ((w * max_h / h).max(1), max_h)
    }
}

fn preview_size(w: usize, h: usize) -> Option<(usize, usize)> {
    if !(1..=4096).contains(&w) || !(1..=2304).contains(&h) {
        return None;
    }
    Some(fit(w, h, w.min(WIDTH), h.min(HEIGHT)))
}

fn png_output_bytes(bytes: &[u8]) -> Option<usize> {
    const PNG_IHDR: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    if !bytes.starts_with(PNG_IHDR) || bytes.get(28) != Some(&0) {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?) as usize;
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?) as usize;
    let (width, height) = preview_size(w, h)?;
    Some(stride(width) * height)
}

fn next_scanline<'a>(
    reader: &'a mut png::Reader<Cursor<&[u8]>>,
    row_bytes: usize,
    cancelled: &AtomicBool,
) -> Option<&'a [u8]> {
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let line = reader.next_row().ok()??.data();
    (line.len() == row_bytes).then_some(line)
}

fn pixel_color(pixel: &[u8]) -> ([u8; 3], u8) {
    match *pixel {
        [r, g, b, a] => ([r, g, b], a),
        [r, g, b] => ([r, g, b], 255),
        [v, a] => ([v; 3], a),
        [v] => ([v; 3], 255),
        _ => unreachable!("supported PNG pixels have one to four channels"),
    }
}

// Keep the numerator until the destination pixel is ready to round.
fn white_composite_numerators(rgb: [u8; 3], alpha: u8) -> [u32; 3] {
    let alpha = u32::from(alpha);
    let white = 255 * (255 - alpha);
    rgb.map(|channel| u32::from(channel) * alpha + white)
}

fn decode(bytes: &[u8], cancelled: &AtomicBool) -> Option<Image> {
    if cancelled.load(Ordering::Relaxed) || bytes.len() > MAX_INPUT {
        return None;
    }
    let mut decoder = Decoder::new_with_limits(
        Cursor::new(bytes),
        Limits {
            bytes: 2 * 1024 * 1024,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let info = decoder.read_header_info().ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    // Captures are static, non-interlaced frames. Reject other layouts so
    // scanlines can be consumed in order without a full page buffer.
    if info.interlaced || cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let (width, height) = preview_size(w, h)?;
    let mut reader = decoder.read_info().ok()?;
    if cancelled.load(Ordering::Relaxed)
        || reader.info().animation_control.is_some()
        || reader.output_buffer_size()? > 4 * w * h
    {
        return None;
    }
    let channels = match reader.output_color_type().0 {
        ColorType::Rgba => 4,
        ColorType::Rgb => 3,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Grayscale => 1,
        ColorType::Indexed => return None,
    };
    let pitch = stride(width);
    let padding = &[0u8; 3][..pitch - width * 3];
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(pitch * height).ok()?;
    let row_bytes = w * channels;
    if (width, height) == (w, h) {
        // Compositor captures already fit. Write directly into a single DIB
        // allocation, including zeroed row padding, with no full-frame RGBA
        // scratch space or per-pixel vector growth checks.
        pixels.resize(pitch * height, 0);
        for row in pixels.chunks_exact_mut(pitch) {
            let line = next_scanline(&mut reader, row_bytes, cancelled)?;
            let destinations = row[..width * 3].as_chunks_mut::<3>().0.iter_mut();
            if channels == 3 {
                for (dst, src) in destinations.zip(line.as_chunks::<3>().0) {
                    dst.copy_from_slice(&[src[2], src[1], src[0]]);
                }
                continue;
            }
            for (dst, pixel) in destinations.zip(line.chunks_exact(channels)) {
                let (rgb, alpha) = pixel_color(pixel);
                let [r, g, b] = if alpha == 255 {
                    rgb
                } else {
                    white_composite_numerators(rgb, alpha).map(|value| ((value + 127) / 255) as u8)
                };
                dst.copy_from_slice(&[b, g, r]);
            }
        }
    } else {
        let mut sums = [[0u32; 4]; WIDTH];
        let sums = &mut sums[..width];
        for y in 0..height {
            sums.fill([0; 4]);
            for _ in y * h / height..(y + 1) * h / height {
                let line = next_scanline(&mut reader, row_bytes, cancelled)?;
                for (x, sum) in sums.iter_mut().enumerate() {
                    let block = &line[(x * w / width) * channels..((x + 1) * w / width) * channels];
                    for pixel in block.chunks_exact(channels) {
                        let (rgb, alpha) = pixel_color(pixel);
                        let [r, g, b] = white_composite_numerators(rgb, alpha);
                        sum[0] += r;
                        sum[1] += g;
                        sum[2] += b;
                        sum[3] += 255;
                    }
                }
            }
            for &[r, g, b, n] in sums.iter() {
                let average = |v: u32| ((v + n / 2) / n) as u8;
                pixels.extend_from_slice(&[average(b), average(g), average(r)]);
            }
            pixels.extend_from_slice(padding);
        }
    }
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    reader.finish().ok()?;
    Some(Image {
        width,
        height,
        pixels: pixels.into_boxed_slice(),
    })
}

/// Read a cached preview with its capture revision and aspect-fitted destination.
/// The callback returns a value when it uses the bitmap successfully.
pub fn with_cached_bitmap<T>(
    id: u64,
    rect: RECT,
    use_bitmap: impl FnOnce(u64, usize, usize, &[u8], RECT) -> Option<T>,
) -> Option<T> {
    use_cached_bitmap(id, None, rect, use_bitmap)
}

fn use_cached_bitmap<T>(
    id: u64,
    restore_url: Option<&str>,
    rect: RECT,
    use_bitmap: impl FnOnce(u64, usize, usize, &[u8], RECT) -> Option<T>,
) -> Option<T> {
    // Borrow pixels only for the callback so revocation releases the allocation.
    let mut state = STATE.try_lock().ok()?;
    state.expire_idle(Instant::now());
    let entry = state.recent.iter_mut().rev().find(|entry| {
        entry.id == id && restore_url.is_none_or(|url| entry.restore_url.as_deref() == Some(url))
    })?;
    let image = &entry.image;
    let w = rect.right.saturating_sub(rect.left);
    let h = rect.bottom.saturating_sub(rect.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let (dw, dh) = fit(image.width, image.height, w as usize, h as usize);
    let (dw, dh) = (dw as i32, dh as i32);
    let left = rect.left + (w - dw) / 2;
    let top = rect.top + (h - dh) / 2;
    let bounds = RECT {
        left,
        top,
        right: left + dw,
        bottom: top + dh,
    };
    let result = use_bitmap(
        entry.revision,
        image.width,
        image.height,
        &image.pixels,
        bounds,
    )?;
    // A hover extends retention, never the capture reuse window.
    entry.last_used = Instant::now();
    Some(result)
}

/// Paint an aspect-fitted preview centered in rect, leaving margins untouched.
/// Returns false on a cache miss or GDI failure.
///
/// # Safety
/// The caller must hold a valid DC on its owning thread, and must only request
/// previews for non-private tabs.
pub unsafe fn draw(dc: HDC, id: u64, rect: RECT) -> bool {
    draw_bitmap(dc, id, None, rect)
}

/// Paint only a cached image for the requested address.
///
/// # Safety
/// The caller must hold a valid DC on its owning thread, and must only request
/// previews for non-private tabs.
pub unsafe fn draw_restore(dc: HDC, id: u64, url: &str, rect: RECT) -> bool {
    draw_bitmap(dc, id, Some(url), rect)
}

unsafe fn draw_bitmap(dc: HDC, id: u64, restore_url: Option<&str>, rect: RECT) -> bool {
    use_cached_bitmap(id, restore_url, rect, |_, width, height, pixels, bounds| {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 24,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let saved = SaveDC(dc);
        if saved == 0 {
            return None;
        }
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, null_mut());
        let lines = StretchDIBits(
            dc,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            0,
            0,
            width as i32,
            height as i32,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        RestoreDC(dc, saved);
        (lines > 0).then_some(())
    })
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        png_with_data(
            width,
            height,
            ColorType::Rgba,
            &color.repeat((width * height) as usize),
        )
    }

    fn png_with_data(width: u32, height: u32, color_type: ColorType, data: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, width, height);
            enc.set_color(color_type);
            enc.write_header().unwrap().write_image_data(data).unwrap();
        }
        png
    }

    fn image(width: usize) -> Image {
        Image {
            width,
            height: 1,
            pixels: vec![42; stride(width)].into_boxed_slice(),
        }
    }

    fn job(id: u64, png_bytes: usize, width: usize) -> Job {
        Job {
            id,
            restore_url: None,
            png: vec![0; png_bytes],
            output_bytes: stride(width),
        }
    }

    #[test]
    fn bounded_decode_and_aspect_fit() {
        let decode = |bytes: &[u8]| decode(bytes, &AtomicBool::new(false));
        let bytes = png(640, 360, [255, 0, 0, 128]);
        let img = decode(&bytes).unwrap();
        assert_eq!((img.width, img.height), (320, 180));
        assert_eq!(&img.pixels[..3], &[0x7f, 0x7f, 0xff]);
        assert_eq!(img.bytes(), 172_800);
        assert_eq!(png_output_bytes(&bytes), Some(img.bytes()));
        assert!(png_output_bytes(&bytes[..28]).is_none());
        assert!(decode(&bytes[..bytes.len() / 2]).is_none());
        assert!(decode(&png(4097, 1, [255; 4])).is_none());
        assert!(decode(&png(1, 2305, [255; 4])).is_none());
        assert!(decode(&vec![0; MAX_INPUT + 1]).is_none());
        assert_eq!(fit(4096, 2304, WIDTH, HEIGHT), (320, 180));
        assert_eq!(fit(600, 900, WIDTH, HEIGHT), (128, 192));
    }

    #[test]
    fn fitted_pngs_pack_opaque_and_transparent_pixels_into_padded_bgr() {
        let cases: [(ColorType, &[u8], [u8; 8]); 4] = [
            (
                ColorType::Rgb,
                &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc],
                [0x56, 0x34, 0x12, 0xbc, 0x9a, 0x78, 0, 0],
            ),
            (
                ColorType::Rgba,
                &[0x12, 0x34, 0x56, 255, 255, 0, 128, 128],
                [0x56, 0x34, 0x12, 0xbf, 0x7f, 0xff, 0, 0],
            ),
            (
                ColorType::Grayscale,
                &[0x12, 0x34],
                [0x12, 0x12, 0x12, 0x34, 0x34, 0x34, 0, 0],
            ),
            (
                ColorType::GrayscaleAlpha,
                &[0x20, 0, 0, 128],
                [0xff, 0xff, 0xff, 0x7f, 0x7f, 0x7f, 0, 0],
            ),
        ];
        for (color_type, row, expected) in cases {
            let png = png_with_data(2, 1, color_type, row);
            let image = decode(&png, &AtomicBool::new(false)).unwrap();
            assert_eq!((image.width, image.height), (2, 1));
            assert_eq!(&*image.pixels, &expected);
        }
    }

    #[test]
    fn odd_width_rows_include_padding_in_pixels_and_reservation() {
        for (width, height) in [(3, 192), (6, 384)] {
            let bytes = png(width, height, [1, 2, 3, 255]);
            let image = decode(&bytes, &AtomicBool::new(false)).unwrap();
            assert_eq!((image.width, image.height), (3, 192));
            assert_eq!(png_output_bytes(&bytes), Some(12 * 192));
            assert_eq!(image.bytes(), 12 * 192);
            for row in image.pixels.as_chunks::<12>().0 {
                assert_eq!(row, &[3, 2, 1, 3, 2, 1, 3, 2, 1, 0, 0, 0]);
            }
        }
    }

    #[test]
    fn queued_capture_keeps_and_charges_decoders_spare_capacity() {
        let mut state = State::new();
        let mut capture = job(1, 10, 4);
        capture.png.truncate(8);
        let original = capture.png.as_ptr();
        assert!(state.enqueue(capture));
        assert_eq!(state.bytes(), 10 + 12);
        let (running, _) = state.start().unwrap();
        assert_eq!(running.png.as_ptr(), original);
        assert_eq!(state.bytes(), 10 + 12);
        drop(running);
        state.finish(Some(image(4)));
        assert_eq!(state.bytes(), 12);
    }

    #[test]
    fn tight_budget_releases_excess_input_capacity_and_revokes_the_job() {
        let mut state = State::new();
        let mut bytes = png(4, 1, [255; 4]);
        bytes.reserve_exact(256);
        let budget = bytes.len() + 12;
        state.set_budget(budget);
        assert!(state.enqueue(Job {
            id: 1,
            restore_url: None,
            output_bytes: png_output_bytes(&bytes).unwrap(),
            png: bytes,
        }));
        assert_eq!(state.bytes(), budget);
        let (running, cancelled) = state.start().unwrap();
        state.set_budget(0);
        assert_eq!(state.bytes(), budget);
        assert!(decode(&running.png, &cancelled).is_none());
        drop(running);
        state.finish(None);
        assert_eq!(state.bytes(), 0);
        assert!(!state.can_capture());
    }

    #[test]
    fn pressure_releases_large_viewed_cards_and_rejects_late_readbacks() {
        let mut state = State::new();
        let full = stride(WIDTH) * HEIGHT;
        let capture = || Job {
            id: 1,
            restore_url: None,
            png: vec![0; 16],
            output_bytes: full,
        };
        assert!(state.enqueue(capture()));
        state.start().unwrap();
        state.finish(Some(Image {
            width: WIDTH,
            height: HEIGHT,
            pixels: vec![0; full].into_boxed_slice(),
        }));
        let entry = state.recent.front_mut().unwrap();
        entry.last_used = entry.cached_at + Duration::from_secs(1);
        state.set_budget(DEFAULT_BUDGET / 2);
        assert_eq!(state.bytes(), full);
        assert!(!state.enqueue(capture()));
        assert_eq!(state.bytes(), full);

        state.set_budget(DEFAULT_BUDGET / 4);
        assert_eq!(state.bytes(), 0);
        assert!(!state.should_capture(1));
        state.last_request = Some(Instant::now());
        assert!(state.should_capture(1));
        assert!(state.enqueue(Job {
            id: 1,
            restore_url: None,
            png: vec![0; 16],
            output_bytes: REDUCED_BITMAP_BYTES,
        }));
        assert_eq!(state.bytes(), 16 + REDUCED_BITMAP_BYTES);
    }

    #[test]
    fn attempted_capture_throttles_new_requests_but_allows_completion() {
        let mut state = State::new();
        assert!(state.should_capture(1));
        state.last_attempt = Some(Instant::now());
        state.clear(1);
        assert!(!state.should_capture(2));
        assert!(state.can_capture());
        state.clear_all();
        assert!(state.should_capture(2));
    }

    #[test]
    fn only_cached_images_younger_than_two_seconds_are_fresh() {
        let mut state = State::new();
        assert!(state.enqueue(job(1, 8, 1)));
        assert!(!state.is_fresh(1, Instant::now()));
        state.start().unwrap();
        state.finish(Some(image(1)));
        let cached_at = state.get(1).unwrap().cached_at;
        assert!(state.is_fresh(1, cached_at + Duration::from_millis(1999)));
        assert!(!state.is_fresh(1, cached_at + Duration::from_secs(2)));
        state.clear(1);
        assert!(!state.is_fresh(1, cached_at));
    }

    #[test]
    fn idle_expiry_spares_hovered_images_without_extending_capture_freshness() {
        let mut state = State::new();
        for id in 1..=2 {
            assert!(state.enqueue(job(id, 8, 1)));
            state.start().unwrap();
            state.finish(Some(image(1)));
        }
        let now = state.recent[1].cached_at + IDLE_LIMIT;
        state.recent[1].last_used = now;
        state.expire_idle(now);
        assert!(state.get(1).is_none());
        assert!(!state.is_fresh(2, now));
        assert_eq!(state.bytes(), 4);
        state.set_budget(DEFAULT_BUDGET / 2);
        state.expire_idle(now + REDUCED_IDLE_LIMIT);
        assert_eq!(state.recent.capacity(), 0);
        assert_eq!(state.bytes(), 0);
    }

    #[test]
    fn restore_matches_the_exact_address_and_expires_within_its_budget() {
        let mut state = State::new();
        let url = "https://example.org/article";
        let mut capture = job(1, 8, 1);
        capture.restore_url = Some(url.into());
        assert!(state.enqueue(capture));
        assert_eq!(state.bytes(), 8 + stride(1) + url.len());
        assert!(!state.can_restore(1, url));
        state.start().unwrap();
        state.finish(Some(image(1)));
        let cached_at = state.get(1).unwrap().cached_at;
        state.expire_idle(cached_at + UNSEEN_LIMIT);
        assert_eq!(state.bytes(), stride(1) + url.len());
        assert!(state.can_restore(1, url));
        assert!(!state.can_restore(2, url));
        assert!(!state.can_restore(1, "https://example.org/article#different"));
        state.expire_idle(cached_at + RESTORE_IDLE_LIMIT);
        assert!(!state.can_restore(1, url));
        assert_eq!(state.bytes(), 0);
    }

    #[test]
    fn clearing_revokes_pending_and_in_flight_even_if_id_reused() {
        let mut state = State::new();
        assert!(state.can_capture());
        assert!(state.enqueue(job(1, 8, 1)));
        assert!(!state.can_capture());
        let (_, cancelled) = state.start().unwrap();
        assert!(!state.can_capture());
        assert!(!state.enqueue(job(1, 8, 1)));
        assert!(state.enqueue(job(2, 8, 1)));
        assert!(!state.enqueue(job(3, 8, 1)));
        state.clear(2);
        state.clear(1);
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(state.pending.is_none());
        assert!(state.enqueue(job(1, 8, 1)));
        state.finish(Some(image(1)));
        assert!(state.get(1).is_none());
        state.start().unwrap();
        state.finish(Some(image(1)));
        assert_eq!(state.get(1).unwrap().image.pixels[0], 42);
        state.clear(1);
        assert!(state.get(1).is_none());
    }

    #[test]
    fn mixed_payloads_share_the_budget() {
        let mut state = State::new();
        state.set_budget(96);
        assert!(!state.enqueue(job(0, 9, 30)));
        assert!(state.enqueue(job(1, 8, 12)));
        assert_eq!(state.bytes(), 44);
        state.start().unwrap();
        assert_eq!(state.bytes(), 44);
        state.finish(Some(image(12)));
        assert_eq!(state.bytes(), 36);

        assert!(state.enqueue(job(2, 8, 8)));
        state.start().unwrap();
        assert!(state.enqueue(job(3, 8, 8)));
        assert!(state.get(1).is_none());
        assert_eq!(state.bytes(), 64);
        state.finish(Some(image(8)));
        assert_eq!(state.bytes(), 56);
        state.start().unwrap();
        state.finish(Some(image(8)));
        assert_eq!(state.bytes(), 48);
        assert_eq!(state.recent.len(), 2);
    }

    #[test]
    fn lowering_budget_revokes_work_and_evicts_oldest_images() {
        let mut state = State::new();
        for id in 1..4 {
            assert!(state.enqueue(job(id, 8, 12)));
            state.start().unwrap();
            state.finish(Some(image(12)));
        }
        assert!(state.enqueue(job(4, 8, 3)));
        let (_, cancelled) = state.start().unwrap();
        assert!(state.enqueue(job(5, 8, 3)));
        state.set_budget(100);
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(state.pending.is_none());
        assert!(state.get(1).is_none());
        assert!(state.get(2).is_some());
        assert!(state.get(3).is_some());
        state.finish(Some(image(3)));
        assert!(state.get(4).is_none());
        assert_eq!(state.bytes(), 72);

        state.set_budget(0);
        assert_eq!(state.bytes(), 0);
        assert!(!state.can_capture());
        assert!(!state.enqueue(job(6, 8, 1)));
        state.set_budget(DEFAULT_BUDGET);
        assert!(state.can_capture());
    }

    #[test]
    fn clearing_all_releases_cached_and_queued_data_and_revokes_running_work() {
        let mut state = State::new();
        assert!(state.enqueue(job(1, 8, 1)));
        state.start().unwrap();
        state.finish(Some(image(1)));
        assert!(state.enqueue(job(2, 8, 1)));
        let (_, cancelled) = state.start().unwrap();
        assert!(state.enqueue(job(3, 8, 1)));
        state.clear_all();
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(state.recent.is_empty());
        assert!(state.pending.is_none());
        state.finish(Some(image(1)));
        assert_eq!(state.bytes(), 0);
        assert!(state.can_capture());
    }

    #[test]
    fn retains_only_the_latest_twenty_distinct_captures() {
        let mut state = State::new();
        for id in (0..20).chain([0, 20]) {
            let previous = state.get(id).map(|entry| entry.revision);
            assert!(state.enqueue(job(id, 8, 1)));
            state.start().unwrap();
            state.finish(Some(image(1)));
            assert_ne!(Some(state.get(id).unwrap().revision), previous);
        }
        assert_eq!(state.recent.len(), 20);
        assert!(state.get(0).is_some());
        assert!(state.get(1).is_none());
        assert!(state.get(20).is_some());
    }

    #[test]
    fn worker_hands_pixels_to_gdi() {
        let id = u64::MAX;
        set(id, png(159, 90, [255, 0, 0, 255]), None);
        let start = Instant::now();
        while STATE.lock().unwrap().get(id).is_none() {
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(5));
        }
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bm = CreateBitmap(100, 100, 1, 32, null_mut());
            let old = SelectObject(dc, bm);
            let rect = RECT {
                left: 0,
                top: 0,
                right: 100,
                bottom: 100,
            };
            PatBlt(dc, 0, 0, 100, 100, BLACKNESS);
            let painted = draw(dc, id, rect);
            let pixels = [GetPixel(dc, 50, 50), GetPixel(dc, 50, 5)];
            clear(id);
            let absent = !draw(dc, id, rect);
            SelectObject(dc, old);
            DeleteObject(bm);
            DeleteDC(dc);
            assert!(painted && absent);
            assert_eq!(pixels, [0xff, 0]);
        }
    }
}
