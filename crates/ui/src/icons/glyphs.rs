use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    mem::size_of,
    ptr::{null_mut, NonNull},
};
use windows_sys::Win32::{
    Foundation::{COLORREF, RECT},
    Graphics::Gdi::*,
};

const MAX_SIDE: usize = 64;
const ATLAS_SIDE: i32 = 96;
const MAX_MASK_BYTES: usize = 64 * 1024;
const MAX_MASKS: usize = 96;
const ICON_SIDE: f32 = 16.0;
const STROKE: f32 = 1.55;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Glyph {
    Back,
    Forward,
    Home,
    Reload,
    Close,
    Download,
    More,
    Bookmark,
    Bookmarks,
    Folder,
    Page,
    Extension,
    Settings,
    Search,
    HorizontalTabs,
    Sidebar,
    Workspace,
    Profile,
    Lock,
    Shield,
    Add,
    Info,
    Warning,
    Globe,
    Pin,
    Volume,
    Mute,
    ChevronRight,
    ChevronDown,
    Minimize,
    Maximize,
    Restore,
    WindowClose,
}

impl Glyph {
    pub(crate) fn from_symbol(symbol: &str) -> Option<Self> {
        Some(match symbol {
            "\u{e72b}" => Self::Back,
            "\u{e72a}" => Self::Forward,
            "\u{e80f}" => Self::Home,
            "\u{e72c}" | "\u{e895}" => Self::Reload,
            "\u{e711}" => Self::Close,
            "\u{e896}" => Self::Download,
            "\u{e712}" => Self::More,
            "\u{e734}" => Self::Bookmark,
            "\u{e728}" => Self::Bookmarks,
            "\u{e8b7}" => Self::Folder,
            "\u{e7c3}" => Self::Page,
            "\u{ea86}" => Self::Extension,
            "\u{e713}" => Self::Settings,
            "\u{e721}" => Self::Search,
            "\u{e89f}" => Self::HorizontalTabs,
            "\u{e700}" => Self::Sidebar,
            "\u{e81e}" => Self::Workspace,
            "\u{e77b}" => Self::Profile,
            "\u{ea18}" => Self::Shield,
            "\u{e72e}" => Self::Lock,
            "\u{e710}" => Self::Add,
            "\u{e946}" => Self::Info,
            "\u{e7ba}" => Self::Warning,
            "\u{e774}" => Self::Globe,
            "\u{e718}" => Self::Pin,
            "\u{e767}" => Self::Volume,
            "\u{e74f}" => Self::Mute,
            "\u{e76c}" => Self::ChevronRight,
            "\u{e70d}" => Self::ChevronDown,
            "\u{e921}" => Self::Minimize,
            "\u{e922}" => Self::Maximize,
            "\u{e923}" => Self::Restore,
            "\u{e8bb}" => Self::WindowClose,
            _ => return None,
        })
    }

    pub(crate) fn with_mask<T>(self, side: usize, paint: impl FnOnce(&[u8]) -> T) -> T {
        MASKS.with(|cache| paint(cache.borrow_mut().get(self, side)))
    }
}

pub(crate) fn glyph_bounds(bounds: RECT, side: i32) -> Option<RECT> {
    let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    let side = side.min(width).min(height);
    if !(8..=MAX_SIDE as i32).contains(&side) {
        return None;
    }
    let left = bounds.left + (width - side) / 2;
    let top = bounds.top + (height - side) / 2;
    Some(RECT {
        left,
        top,
        right: left + side,
        bottom: top + side,
    })
}

struct Mask {
    glyph: Glyph,
    side: usize,
    pixels: Box<[u8]>,
}

#[derive(Default)]
struct Masks {
    entries: VecDeque<Mask>,
    bytes: usize,
}

impl Masks {
    fn get(&mut self, glyph: Glyph, side: usize) -> &[u8] {
        let mask = if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.glyph == glyph && entry.side == side)
        {
            self.entries.remove(index).unwrap()
        } else {
            let pixels = paths::rasterize(glyph, side);
            self.bytes += pixels.len();
            while self.entries.len() >= MAX_MASKS || self.bytes > MAX_MASK_BYTES {
                self.bytes -= self.entries.pop_front().unwrap().pixels.len();
            }
            Mask {
                glyph,
                side,
                pixels,
            }
        };
        self.entries.push_back(mask);
        &self.entries.back().unwrap().pixels
    }
}

thread_local! {
    static MASKS: RefCell<Masks> = const { RefCell::new(Masks { entries: VecDeque::new(), bytes: 0 }) };
}

pub(crate) fn release_glyph_cache() {
    MASKS.with(|cache| *cache.borrow_mut() = Masks::default());
}

/// A scratch atlas shared across the regions of one WM_PAINT.
#[derive(Default)]
pub(crate) struct GlyphPainter {
    atlas: OnceCell<Option<Atlas>>,
}

impl GlyphPainter {
    pub(crate) const fn new() -> Self {
        Self {
            atlas: OnceCell::new(),
        }
    }

    /// The caller holds a valid destination DC on this thread. Unknown symbols
    /// and GDI failures return false so the caller can use its text fallback.
    pub(crate) unsafe fn draw(
        &self,
        dc: HDC,
        symbol: &str,
        bounds: RECT,
        side: i32,
        color: COLORREF,
    ) -> bool {
        let Some(glyph) = Glyph::from_symbol(symbol) else {
            return false;
        };
        let Some(destination) = glyph_bounds(bounds, side) else {
            return false;
        };
        let side = destination.right - destination.left;
        glyph.with_mask(side as usize, |mask| {
            self.draw_mask(dc, destination, side, mask, color)
        })
    }

    /// Paint a square coverage mask through the same scratch atlas as chrome glyphs.
    pub(crate) unsafe fn draw_mask(
        &self,
        dc: HDC,
        bounds: RECT,
        side: i32,
        mask: &[u8],
        color: COLORREF,
    ) -> bool {
        let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        if !(8..=ATLAS_SIDE).contains(&side)
            || width != height
            || width < 8
            || mask.len() != side as usize * side as usize
        {
            return false;
        }
        let Some(atlas) = self.atlas.get_or_init(|| Atlas::new(dc)) else {
            return false;
        };
        let (x, y) = atlas.allocate(side);
        atlas.tint_mask(x, y, side, mask, color);
        AlphaBlend(
            dc,
            bounds.left,
            bounds.top,
            width,
            height,
            atlas.dc,
            x,
            y,
            side,
            side,
            BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            },
        ) != 0
    }
}

#[derive(Clone, Copy, Default)]
struct Shelf {
    x: i32,
    y: i32,
    height: i32,
}

struct Atlas {
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    bits: NonNull<u32>,
    shelf: Cell<Shelf>,
}

impl Atlas {
    unsafe fn new(dc: HDC) -> Option<Self> {
        let source = CreateCompatibleDC(dc);
        if source.is_null() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ATLAS_SIDE,
                biHeight: -ATLAS_SIDE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = null_mut();
        let bitmap = CreateDIBSection(source, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
        let Some(bits) = NonNull::new(pixels.cast()).filter(|_| !bitmap.is_null()) else {
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            DeleteDC(source);
            return None;
        };
        let original = SelectObject(source, bitmap);
        if original.is_null() || original == (-1isize) as HGDIOBJ {
            DeleteObject(bitmap);
            DeleteDC(source);
            return None;
        }
        Some(Self {
            dc: source,
            bitmap,
            original,
            bits,
            shelf: Cell::default(),
        })
    }

    unsafe fn allocate(&self, side: i32) -> (i32, i32) {
        let mut shelf = self.shelf.get();
        if shelf.x + side > ATLAS_SIDE {
            shelf = Shelf {
                y: shelf.y + shelf.height,
                ..Shelf::default()
            };
        }
        if shelf.y + side > ATLAS_SIDE {
            // A submitted blit may still read this DIB. Wait before
            // overwriting tiles and keep fresh tiles independent until then.
            GdiFlush();
            shelf = Shelf::default();
        }
        let origin = (shelf.x, shelf.y);
        shelf.x += side;
        shelf.height = shelf.height.max(side);
        self.shelf.set(shelf);
        origin
    }

    unsafe fn tint_mask(&self, x: i32, y: i32, side: i32, mask: &[u8], color: COLORREF) {
        let r = color & 255;
        let g = (color >> 8) & 255;
        let b = (color >> 16) & 255;
        for (j, row) in mask.chunks_exact(side as usize).enumerate() {
            let offset = (y as usize + j) * ATLAS_SIDE as usize + x as usize;
            let output = self.bits.as_ptr().add(offset);
            for (i, &alpha) in row.iter().enumerate() {
                let a = u32::from(alpha);
                let premultiply = |c| (c * a + 127) / 255;
                output.add(i).write(
                    (a << 24) | (premultiply(r) << 16) | (premultiply(g) << 8) | premultiply(b),
                );
            }
        }
    }
}

impl Drop for Atlas {
    fn drop(&mut self) {
        unsafe {
            GdiFlush();
            SelectObject(self.dc, self.original);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[path = "paths.rs"]
mod paths;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_masks_keep_the_same_alignment_at_each_dpi() {
        for side in [16, 20, 24, 32] {
            let back = paths::rasterize(Glyph::Back, side);
            let forward = paths::rasterize(Glyph::Forward, side);
            for (left, right) in back.chunks_exact(side).zip(forward.chunks_exact(side)) {
                assert!(left
                    .iter()
                    .zip(right.iter().rev())
                    .all(|(&a, &b)| a.abs_diff(b) <= 16));
            }
            let search = paths::rasterize(Glyph::Search, side);
            assert!(search.contains(&0));
            assert!(search.contains(&255));
            assert!(search.iter().any(|value| (1..255).contains(value)));
            assert!(search[..side].iter().all(|&alpha| alpha == 0));
            assert!(search[search.len() - side..]
                .iter()
                .all(|&alpha| alpha == 0));
        }
    }

    #[test]
    fn unusual_icon_sizes_cannot_grow_the_mask_cache() {
        let mut masks = Masks::default();
        for side in 8..=MAX_SIDE {
            masks.get(Glyph::Search, side);
            masks.get(Glyph::Home, side);
        }
        assert!(masks.entries.len() <= MAX_MASKS);
        assert!(masks.bytes <= MAX_MASK_BYTES);
        assert_eq!(
            masks.bytes,
            masks
                .entries
                .iter()
                .map(|entry| entry.pixels.len())
                .sum::<usize>()
        );
        assert_eq!(masks.get(Glyph::Home, MAX_SIDE).len(), MAX_SIDE * MAX_SIDE);
    }

    #[test]
    fn alpha_blending_keeps_the_background_and_colorref_channels() {
        let bounds = crate::rect(0, 0, 24, 24);
        let (red, blue) = (0x0000ff, 0xff0000);
        let (drawn, stroke, background) = unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let bitmap = CreateBitmap(24, 24, 1, 32, null_mut());
            let original = SelectObject(dc, bitmap);
            assert!(!original.is_null());
            let brush = CreateSolidBrush(blue);
            FillRect(dc, &bounds, brush);
            DeleteObject(brush);
            let painter = GlyphPainter::new();
            let drawn = painter.draw(dc, "\u{e710}", bounds, 20, red);
            let samples = (drawn, GetPixel(dc, 12, 12), GetPixel(dc, 2, 2));
            SelectObject(dc, original);
            DeleteObject(bitmap);
            DeleteDC(dc);
            samples
        };
        assert!(drawn);
        assert_eq!(stroke, red);
        assert_eq!(background, blue);
    }
}
