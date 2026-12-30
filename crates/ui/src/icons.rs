//! Native chrome glyphs and in-memory WebView2 favicons.
//! No network requests, disk cache, or long-lived GDI handles.
mod glyphs;

pub(crate) use glyphs::{glyph_bounds, release_glyph_cache, Glyph, GlyphPainter};
use png::{ColorType, Decoder, Limits, Transformations};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Cursor,
    mem::{size_of, size_of_val},
    ptr::null_mut,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};

const MAX_ENCODED: usize = 256 * 1024;
const MAX_SIDE: usize = 512;
const CACHE_SIDE: usize = 64;
const CAPACITY: usize = 256;
const DEFAULT_BUDGET: usize = 1024 * 1024;

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct Icon {
    width: usize,
    height: usize,
    opaque: bool,
    // Premultiplied BGRA. Opaque pixels are already in DIB byte order.
    pixels: Box<[[u8; 4]]>,
}

#[derive(PartialEq, Eq)]
enum Key {
    Tab(u64),
    Bookmark(String),
}

struct Cache {
    entries: VecDeque<(Key, Arc<Icon>)>,
    // The key owns the shared pixels. The value counts cached entries,
    // independent of any reference held by a paint in progress.
    references: HashMap<Arc<Icon>, usize>,
    unique_bytes: usize,
    max_bytes: usize,
}

impl Cache {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            references: HashMap::new(),
            unique_bytes: 0,
            max_bytes: DEFAULT_BUDGET,
        }
    }

    fn set(&mut self, id: u64, bytes: &[u8]) {
        if self.max_bytes == 0 {
            return;
        }

        let icon = decode(bytes).filter(|icon| icon.byte_len() <= self.max_bytes);
        let Some(icon) = icon else {
            self.clear(id);
            return;
        };
        let shared = if let Some((cached, _)) = self.references.get_key_value(&icon) {
            Arc::clone(cached)
        } else {
            Arc::new(icon)
        };

        self.replace(Key::Tab(id), shared);
    }

    fn replace(&mut self, key: Key, shared: Arc<Icon>) {
        // Count the new entry first so a replacement can reuse its own pixels.
        let references = self.references.entry(Arc::clone(&shared)).or_default();
        if *references == 0 {
            self.unique_bytes += shared.byte_len();
        }
        *references += 1;
        self.remove(&key);
        self.entries.push_back((key, shared));
        self.enforce_limits();
    }

    fn clear(&mut self, id: u64) {
        self.remove(&Key::Tab(id));
    }

    fn remove(&mut self, target: &Key) {
        if let Some(i) = self.entries.iter().position(|(key, _)| key == target) {
            let (_, icon) = self.entries.remove(i).unwrap();
            self.release(icon);
        }
    }

    fn get(&mut self, id: u64) -> Option<Arc<Icon>> {
        self.find(|key| *key == Key::Tab(id))
    }

    fn find(&mut self, matches: impl Fn(&Key) -> bool) -> Option<Arc<Icon>> {
        let i = self.entries.iter().rposition(|(key, _)| matches(key))?;
        let entry = self.entries.remove(i)?;
        let icon = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(icon)
    }

    fn release(&mut self, icon: Arc<Icon>) {
        let references = self.references.get_mut(&icon).unwrap();
        *references -= 1;
        if *references == 0 {
            self.unique_bytes -= icon.byte_len();
            self.references.remove(&icon);
        }
    }

    fn enforce_limits(&mut self) {
        while self.entries.len() > CAPACITY || self.unique_bytes > self.max_bytes {
            let (_, icon) = self.entries.pop_front().unwrap();
            self.release(icon);
        }
    }

    fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        if max_bytes == 0 {
            self.clear_all();
        } else {
            self.enforce_limits();
        }
    }

    fn clear_all(&mut self) {
        // Release high-water storage as well as pixels on memory reclamation.
        self.entries = VecDeque::new();
        self.references = HashMap::new();
        self.unique_bytes = 0;
    }

    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.unique_bytes)
    }
}

static ICONS: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::new()));

fn cache() -> MutexGuard<'static, Cache> {
    ICONS.lock().unwrap_or_else(|e| e.into_inner())
}

fn decode(bytes: &[u8]) -> Option<Icon> {
    if bytes.is_empty() || bytes.len() > MAX_ENCODED {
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
    let interlaced = info.interlaced;
    let (width, height) = (info.width as usize, info.height as usize);
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return None;
    }
    let mut reader = decoder.read_info().ok()?;
    let size = reader.output_buffer_size()?;
    if size > 4 * width * height || reader.info().animation_control.is_some() {
        return None;
    }
    let channels = match reader.output_color_type().0 {
        ColorType::Rgba => 4,
        ColorType::Rgb => 3,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Grayscale => 1,
        ColorType::Indexed => return None,
    };
    let pitch = width * channels;
    if pitch * height != size {
        return None;
    }
    // Adam7 requires reconstruction. Ordinary PNGs can be reduced directly
    // from scanlines, avoiding a full 512 x 512 x 4 transient allocation.
    let frame = if interlaced {
        let mut data = vec![0; size];
        let output = reader.next_frame(&mut data).ok()?;
        if output.width as usize != width || output.height as usize != height {
            return None;
        }
        Some(data)
    } else {
        None
    };

    // Reduce large source images before caching. Each source pixel is sampled
    // exactly once, with alpha-weighted averaging in each destination block.
    let scale = width.max(height).div_ceil(CACHE_SIDE);
    let (w, h) = (width.div_ceil(scale), height.div_ceil(scale));
    let mut pixels = Vec::with_capacity(w * h);
    let mut sums = [[0u32; 4]; CACHE_SIDE];
    let sums = &mut sums[..w];
    for y in 0..h {
        sums.fill([0; 4]);
        let rows = y * height / h..(y + 1) * height / h;
        let row_count = rows.len();
        for row in rows {
            let line = if let Some(data) = &frame {
                &data[row * pitch..(row + 1) * pitch]
            } else {
                reader.next_row().ok()??.data()
            };
            if line.len() != pitch {
                return None;
            }
            for (x, sum) in sums.iter_mut().enumerate() {
                let block = &line[(x * width / w) * channels..((x + 1) * width / w) * channels];
                for pixel in block.chunks_exact(channels) {
                    let (r, g, b, a) = match *pixel {
                        [r, g, b, a] => (r, g, b, a),
                        [r, g, b] => (r, g, b, 255),
                        [v, a] => (v, v, v, a),
                        [v] => (v, v, v, 255),
                        _ => return None,
                    };
                    let a = u32::from(a);
                    sum[0] += u32::from(b) * a;
                    sum[1] += u32::from(g) * a;
                    sum[2] += u32::from(r) * a;
                    sum[3] += 255 * a;
                }
            }
        }
        for (x, &sum) in sums.iter().enumerate() {
            let columns = (x + 1) * width / w - x * width / w;
            let count = (255 * row_count * columns) as u32;
            pixels.push(sum.map(|value| ((value + count / 2) / count) as u8));
        }
    }
    reader.finish().ok()?;
    if pixels.iter().all(|p| p[3] == 0) {
        return None;
    }
    Some(Icon {
        width: w,
        height: h,
        opaque: pixels.iter().all(|p| p[3] == 255),
        pixels: pixels.into_boxed_slice(),
    })
}

/// Replace a tab's favicon with a single bounded PNG from GetFavicon.
/// An empty or invalid payload also removes any icon from the previous page.
pub fn set(id: u64, bytes: Vec<u8>) {
    cache().set(id, &bytes);
}

/// Check for a cached favicon without changing its eviction order.
pub fn contains(id: u64) -> bool {
    cache().entries.iter().any(|(key, _)| *key == Key::Tab(id))
}

/// Remove a tab's cached image on navigation or close.
pub fn clear(id: u64) {
    cache().clear(id);
}

/// Set the unique decoded pixel budget and evict least recently used entries.
/// A zero budget disables caching.
pub fn set_budget(max_bytes: usize) {
    cache().set_budget(max_bytes);
}

/// Remove all cached favicons while keeping the current budget.
pub fn clear_all() {
    cache().clear_all();
}

/// Return the number of cache entries and the bytes used by their unique pixels.
pub fn stats() -> (usize, usize) {
    cache().stats()
}

pub(crate) fn get(id: u64) -> Option<Arc<Icon>> {
    cache().get(id)
}

/// Share the page's existing icon with a saved origin within the same cache budget.
pub fn remember_bookmark(id: u64, origin: String) {
    let mut cache = cache();
    if let Some(icon) = cache.get(id) {
        cache.replace(Key::Bookmark(origin), icon);
    }
}

/// Discard cached origin entries that no longer appear on the bookmarks bar.
pub fn retain_bookmark_origins(origins: &HashSet<String>) {
    let mut cache = cache();
    let removed: Vec<_> = cache
        .entries
        .iter()
        .filter_map(|(key, _)| match key {
            Key::Bookmark(origin) if !origins.contains(origin) => Some(origin.clone()),
            _ => None,
        })
        .collect();
    for origin in removed {
        cache.remove(&Key::Bookmark(origin));
    }
}

pub(crate) fn bookmark(origin: &str) -> Option<Arc<Icon>> {
    cache().find(|key| matches!(key, Key::Bookmark(value) if value == origin))
}

impl Icon {
    pub(crate) fn bgra(&self) -> (usize, usize, &[[u8; 4]]) {
        (self.width, self.height, &self.pixels)
    }

    pub(crate) fn destination(&self, bounds: RECT, side: i32) -> Option<RECT> {
        let (w, h) = (self.width as i32, self.height as i32);
        let side = side
            .min(bounds.right - bounds.left)
            .min(bounds.bottom - bounds.top);
        if side < 1 {
            return None;
        }
        let width = (side * w / w.max(h)).max(1);
        let height = (side * h / w.max(h)).max(1);
        let left = (bounds.left + bounds.right - width) / 2;
        let top = (bounds.top + bounds.bottom - height) / 2;
        Some(RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        })
    }

    fn byte_len(&self) -> usize {
        size_of_val(self.pixels.as_ref())
    }

    fn composite(&self, background: u32, output: &mut [u32]) {
        for (dest, &[b, g, r, a]) in output.iter_mut().zip(self.pixels.iter()) {
            let blend = |c: u8, shift: u32| {
                (u32::from(c) + (((background >> shift) & 255) * (255 - u32::from(a)) + 127) / 255)
                    << shift
            };
            *dest = blend(r, 16) | blend(g, 8) | blend(b, 0);
        }
    }
}

/// # Safety
/// The caller must hold a valid paint DC for the current thread.
pub unsafe fn draw(dc: HDC, id: u64, bounds: RECT, side: i32, background: u32) -> bool {
    let Some(icon) = get(id) else {
        return false;
    };
    draw_image(dc, &icon, bounds, side, background)
}

#[cfg(test)]
pub(crate) fn valid_site_icon(bytes: &[u8]) -> bool {
    decode(bytes).is_some()
}

pub(crate) unsafe fn site_icon(
    dc: HDC,
    index: usize,
    png: &[u8],
    bounds: RECT,
    side: i32,
    background: u32,
) -> bool {
    static SITES: [std::sync::OnceLock<Option<Icon>>; crate::home::COUNT] =
        [const { std::sync::OnceLock::new() }; crate::home::COUNT];
    SITES[index]
        .get_or_init(|| decode(png))
        .as_ref()
        .is_some_and(|i| draw_image(dc, i, bounds, side, background))
}

pub(crate) unsafe fn draw_image(
    dc: HDC,
    icon: &Icon,
    bounds: RECT,
    side: i32,
    background: u32,
) -> bool {
    let (w, h) = (icon.width as i32, icon.height as i32);
    let Some(destination) = icon.destination(bounds, side) else {
        return false;
    };
    let dw = destination.right - destination.left;
    let dh = destination.bottom - destination.top;
    // The scratch buffer lives for this paint only. No heap traffic on
    // hover, resize or redraw, and opaque icons require no compositing.
    let mut scratch;
    let pixels = if icon.opaque {
        icon.pixels.as_ptr().cast()
    } else {
        scratch = [0u32; CACHE_SIDE * CACHE_SIDE];
        icon.composite(background, &mut scratch);
        scratch.as_ptr().cast()
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let saved = SaveDC(dc);
    if saved == 0 {
        return false;
    }
    if w != dw || h != dh {
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, null_mut());
    }
    let lines = StretchDIBits(
        dc,
        destination.left,
        destination.top,
        dw,
        dh,
        0,
        0,
        w,
        h,
        pixels,
        &info,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    RestoreDC(dc, saved);
    lines > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, width, height);
            encoder.set_color(ColorType::Rgba);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&color.repeat((width * height) as usize))
                .unwrap();
        }
        png
    }

    #[test]
    fn rejects_bad_or_oversized_icons_before_caching() {
        assert!(decode(&vec![0; MAX_ENCODED + 1]).is_none());
        assert!(decode(&rgba(513, 1, [255; 4])).is_none());
        assert!(decode(&rgba(1, 1, [0; 4])).is_none());
        assert!(decode(&rgba(64, 64, [255; 4])[..38]).is_none());
        let icon = decode(&rgba(512, 256, [255; 4])).unwrap();
        assert_eq!((icon.width, icon.height), (64, 32));
    }

    #[test]
    fn streamed_odd_sized_icons_preserve_dib_channels_and_alpha() {
        let opaque = decode(&rgba(129, 83, [1, 12, 240, 255])).unwrap();
        assert_eq!((opaque.width, opaque.height), (43, 28));
        assert!(opaque.opaque);
        assert!(opaque.pixels.iter().all(|p| *p == [240, 12, 1, 255]));
        let translucent = decode(&rgba(129, 83, [255, 0, 0, 128])).unwrap();
        assert!(!translucent.opaque);
        let mut pixels = [0; 43 * 28];
        translucent.composite(0x0000ff, &mut pixels);
        assert!(pixels.iter().all(|p| *p == 0x80007f));
    }

    #[test]
    fn alpha_and_cache_replacement() {
        let id = u64::MAX;
        let png = rgba(1, 1, [255, 0, 0, 128]);
        set(id, png.clone());
        let mut output = [0];
        get(id).unwrap().composite(0x0000ff, &mut output);
        assert_eq!(output, [0x80007f]);
        set(id, vec![1, 2]);
        assert!(get(id).is_none());
        set(id, png);
        clear(id);
        assert!(get(id).is_none());
    }

    #[test]
    fn shares_identical_decoded_pixels_across_tab_entries() {
        let mut cache = Cache::new();
        let color = [10, 80, 170, 255];
        let native = rgba(64, 64, color);
        let larger = rgba(128, 128, color);
        cache.set(1, &native);
        cache.set(2, &larger);
        let first = cache.get(1).unwrap();
        let second = cache.get(2).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.stats(), (2, 64 * 64 * 4));

        cache.set(1, &[]);
        assert_eq!(cache.stats(), (1, 64 * 64 * 4));
        cache.set(2, &native);
        assert!(Arc::ptr_eq(&second, &cache.get(2).unwrap()));
        cache.clear(2);
        assert_eq!(cache.stats(), (0, 0));

        // Equal flattened pixels with different dimensions must paint differently.
        cache.set(3, &rgba(1, 2, color));
        cache.set(4, &rgba(2, 1, color));
        assert_eq!(cache.stats(), (2, 16));
    }

    #[test]
    fn lowering_the_budget_evicts_old_entries_and_zero_disables_caching() {
        let mut cache = Cache::new();
        assert_eq!(cache.max_bytes, 1024 * 1024);
        let red = rgba(1, 1, [255, 0, 0, 255]);
        let blue = rgba(1, 1, [0, 0, 255, 255]);
        cache.set(1, &red);
        cache.set(2, &blue);
        cache.get(1).unwrap();

        cache.set_budget(4);
        assert_eq!(cache.stats(), (1, 4));
        assert!(cache.get(2).is_none());
        cache.set(3, &rgba(2, 1, [255; 4]));
        assert!(cache.get(3).is_none());
        assert!(cache.get(1).is_some());
        cache.set(3, &blue);
        assert!(cache.get(1).is_none());
        assert_eq!(cache.stats(), (1, 4));

        cache.set_budget(0);
        cache.set(4, &red);
        assert_eq!(cache.stats(), (0, 0));
        cache.set_budget(4);
        cache.set(4, &red);
        assert_eq!(cache.stats(), (1, 4));
        cache.clear_all();
        assert_eq!(cache.stats(), (0, 0));
        assert_eq!(cache.max_bytes, 4);
    }

    #[test]
    fn tab_limit_also_applies_to_shared_icons() {
        let mut cache = Cache::new();
        let png = rgba(1, 1, [255; 4]);
        for id in 0..CAPACITY as u64 {
            cache.set(id, &png);
        }
        cache.get(0).unwrap();
        cache.set(CAPACITY as u64, &png);
        assert!(cache.get(0).is_some());
        assert!(cache.get(1).is_none());
        assert_eq!(cache.stats(), (CAPACITY, 4));
    }

    #[test]
    fn gdi_preserves_orientation_alpha_and_channels() {
        let id = u64::MAX - 1;
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 2);
            encoder.set_color(ColorType::Rgba);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 255, 0, 0, 128])
                .unwrap();
        }
        set(id, png);
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let bitmap = CreateBitmap(24, 24, 1, 32, null_mut());
            let old = SelectObject(dc, bitmap);
            let painted = draw(dc, id, crate::rect(0, 0, 24, 24), 2, 0x0000ff);
            let actual = [
                GetPixel(dc, 11, 11),
                GetPixel(dc, 12, 11),
                GetPixel(dc, 11, 12),
                GetPixel(dc, 12, 12),
            ];
            let scaled = draw(dc, id, crate::rect(0, 0, 24, 24), 16, 0x0000ff);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            clear(id);
            assert!(painted && scaled);
            assert_eq!(actual, [0x0000ff, 0x00ff00, 0xff0000, 0x7f0080]);
        }
    }
}
