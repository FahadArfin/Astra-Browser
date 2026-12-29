use crate::icons::{self, Glyph, Icon};
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{Arc, Weak},
};
use windows::Win32::Graphics::{
    Direct2D::{
        Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
        },
        ID2D1Bitmap1, ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED,
        D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR,
    },
    Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM},
};
use windows_sys::Win32::Foundation::RECT;

/// Device-local resources for chrome icons. Drop with the drawing context.
#[derive(Default)]
pub(super) struct Icons {
    glyphs: Bitmaps<(Glyph, usize), 96, { 64 * 1024 }>,
    favicons: Bitmaps<FaviconSource, 128, { 1024 * 1024 }>,
    ink: Option<ID2D1SolidColorBrush>,
}

impl Icons {
    /// Drop uploads whose decoded source has left the favicon cache.
    pub(super) fn prune_favicons(&mut self) {
        let bytes = &mut self.favicons.bytes;
        self.favicons.entries.retain(|entry| {
            if entry.key.0.strong_count() > 0 {
                return true;
            }
            *bytes -= entry.bytes;
            false
        });
    }

    pub(super) unsafe fn glyph(
        &mut self,
        ctx: &ID2D1DeviceContext,
        symbol: &str,
        bounds: RECT,
        side: i32,
        color: u32,
    ) -> bool {
        let (Some(glyph), Some(destination)) = (
            Glyph::from_symbol(symbol),
            icons::glyph_bounds(bounds, side),
        ) else {
            return false;
        };
        let side = (destination.right - destination.left) as usize;
        let Some(bitmap) = self.glyphs.get_or_upload((glyph, side), side * side, || {
            glyph.with_mask(side, |mask| {
                upload(
                    ctx,
                    side,
                    side,
                    DXGI_FORMAT_A8_UNORM,
                    side,
                    mask.as_ptr().cast(),
                )
            })
        }) else {
            return false;
        };

        let ink = D2D1_COLOR_F {
            r: (color & 255) as f32 / 255.0,
            g: ((color >> 8) & 255) as f32 / 255.0,
            b: ((color >> 16) & 255) as f32 / 255.0,
            a: 1.0,
        };
        if self.ink.is_none() {
            self.ink = ctx.CreateSolidColorBrush(&ink, None).ok();
        }
        let Some(brush) = &self.ink else {
            return false;
        };
        brush.SetColor(&ink);
        // The mask already contains antialiased coverage at the output size.
        // FillOpacityMask requires aliased geometry on the device context.
        let antialias = ctx.GetAntialiasMode();
        if antialias != D2D1_ANTIALIAS_MODE_ALIASED {
            ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }
        ctx.FillOpacityMask(bitmap, brush, Some(&d2d_rect(destination)), None);
        if antialias != D2D1_ANTIALIAS_MODE_ALIASED {
            ctx.SetAntialiasMode(antialias);
        }
        true
    }

    pub(super) unsafe fn favicon(
        &mut self,
        ctx: &ID2D1DeviceContext,
        id: u64,
        bounds: RECT,
        side: i32,
        _background: u32,
    ) -> bool {
        let Some(icon) = icons::get(id) else {
            return false;
        };
        let Some(destination) = icon.destination(bounds, side) else {
            return false;
        };
        let source = FaviconSource(Arc::downgrade(&icon));
        let (width, height, pixels) = icon.bgra();
        let pitch = width * 4;
        let Some(bitmap) = self.favicons.get_or_upload(source, pitch * height, || {
            upload(
                ctx,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                pitch,
                pixels.as_ptr().cast(),
            )
        }) else {
            return false;
        };
        ctx.DrawBitmap(
            bitmap,
            Some(&d2d_rect(destination)),
            1.0,
            D2D1_INTERPOLATION_MODE_LINEAR,
            None,
            None,
        );
        true
    }
}

// Identical cached favicons share a source Arc. Weak identity lets them share
// a GPU bitmap without keeping their decoded pixels alive after CPU eviction.
struct FaviconSource(Weak<Icon>);

impl PartialEq for FaviconSource {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}

struct Bitmap<K> {
    key: K,
    bytes: usize,
    image: ID2D1Bitmap1,
}

struct Bitmaps<K, const ENTRIES: usize, const BYTES: usize> {
    entries: VecDeque<Bitmap<K>>,
    bytes: usize,
}

impl<K, const ENTRIES: usize, const BYTES: usize> Default for Bitmaps<K, ENTRIES, BYTES> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
        }
    }
}

impl<K: PartialEq, const ENTRIES: usize, const BYTES: usize> Bitmaps<K, ENTRIES, BYTES> {
    fn get_or_upload(
        &mut self,
        key: K,
        bytes: usize,
        upload: impl FnOnce() -> Option<ID2D1Bitmap1>,
    ) -> Option<&ID2D1Bitmap1> {
        if bytes > BYTES {
            return None;
        }
        let entry = if let Some(index) = self.entries.iter().rposition(|entry| entry.key == key) {
            self.entries.remove(index)?
        } else {
            let image = upload()?;
            while self.entries.len() >= ENTRIES || self.bytes + bytes > BYTES {
                self.bytes -= self.entries.pop_front()?.bytes;
            }
            self.bytes += bytes;
            Bitmap { key, bytes, image }
        };
        self.entries.push_back(entry);
        self.entries.back().map(|entry| &entry.image)
    }
}

unsafe fn upload(
    ctx: &ID2D1DeviceContext,
    width: usize,
    height: usize,
    format: DXGI_FORMAT,
    pitch: usize,
    pixels: *const c_void,
) -> Option<ID2D1Bitmap1> {
    ctx.CreateBitmap(
        D2D_SIZE_U {
            width: width as u32,
            height: height as u32,
        },
        Some(pixels),
        pitch as u32,
        &D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        },
    )
    .ok()
}

fn d2d_rect(bounds: RECT) -> D2D_RECT_F {
    D2D_RECT_F {
        left: bounds.left as f32,
        top: bounds.top as f32,
        right: bounds.right as f32,
        bottom: bounds.bottom as f32,
    }
}
