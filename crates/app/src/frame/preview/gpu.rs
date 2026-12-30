//! Present the native preview straight to a hardware window target.
use super::{Label, Picture};
use model::{Settings, Window};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
use windows::{
    core::w,
    Win32::{
        Foundation::HWND as WindowHandle,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::GetClientRect,
};

// Bound the BGRA surface to 2 MiB of pixels. Direct2D and DWM may buffer it.
const MAX_PIXELS: i64 = 512 * 1024;
const MAX_THUMBNAIL_BYTES: usize = 240 * 1024;

pub(super) fn eligible(settings: &Settings, window: &Window) -> bool {
    settings.mode.eq_ignore_ascii_case("Performance")
        && !settings.lean_streaming
        && !window
            .active_tab()
            .is_some_and(|tab| tab.url.starts_with(model::player::ROOT))
}

fn pixel_size(width: i32, height: i32) -> Option<D2D_SIZE_U> {
    (width > 0 && height > 0 && i64::from(width) * i64::from(height) <= MAX_PIXELS).then_some(
        D2D_SIZE_U {
            width: width as u32,
            height: height as u32,
        },
    )
}

pub(super) enum PaintResult {
    Submitted(bool),
    Fallback { repaint: bool },
    Gdi,
}

#[derive(Default)]
pub(super) struct Painter(RefCell<SurfaceState>);

#[derive(Default)]
enum SurfaceState {
    #[default]
    Cold,
    Ready(Surface),
    Failed,
}

impl Painter {
    pub(super) fn reset(&self) {
        if let Ok(mut slot) = self.0.try_borrow_mut() {
            *slot = SurfaceState::Cold;
        }
    }

    pub(super) fn prune_thumbnail(&self) -> bool {
        let Ok(mut slot) = self.0.try_borrow_mut() else {
            return false;
        };
        let SurfaceState::Ready(surface) = &mut *slot else {
            return false;
        };
        if surface
            .thumbnail
            .as_ref()
            .is_some_and(|image| !ui::previews::retains_revision(image.tab, image.revision))
        {
            surface.thumbnail = None;
            return true;
        }
        false
    }

    pub(super) unsafe fn paint(&self, hwnd: HWND, picture: &Rc<Picture>) -> PaintResult {
        let Ok(mut slot) = self.0.try_borrow_mut() else {
            return PaintResult::Gdi;
        };
        if matches!(*slot, SurfaceState::Failed) {
            return PaintResult::Gdi;
        }
        let mut client = RECT::default();
        let size = (GetClientRect(hwnd, &mut client) != 0)
            .then(|| pixel_size(client.right, client.bottom))
            .flatten();
        let drawn = size.and_then(|size| {
            if matches!(*slot, SurfaceState::Cold) {
                *slot = SurfaceState::Ready(Surface::new(hwnd, size, picture)?);
            }
            let SurfaceState::Ready(surface) = &mut *slot else {
                return None;
            };
            surface.paint(size, picture)
        });
        if let Some(thumbnail) = drawn {
            PaintResult::Submitted(thumbnail)
        } else {
            // Drop the hardware target before GDI touches the same window.
            // The next card can try again after a display or device change.
            let repaint = matches!(*slot, SurfaceState::Ready(_));
            *slot = SurfaceState::Failed;
            PaintResult::Fallback { repaint }
        }
    }
}

struct Text {
    text: Vec<u16>,
    format: IDWriteTextFormat,
    bounds: D2D_RECT_F,
}

impl Text {
    unsafe fn new(write: &IDWriteFactory, label: &Label) -> Option<Self> {
        let text: Vec<u16> = label.text.encode_utf16().collect();
        let format = write
            .CreateTextFormat(
                w!("Segoe UI"),
                None::<&IDWriteFontCollection>,
                DWRITE_FONT_WEIGHT(label.weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                label.size as f32,
                w!(""),
            )
            .ok()?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
        format
            .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
            .ok()?;
        let bounds = rect(label.bounds);
        if label.is_origin {
            // Wrapping is measured in GDI. Verify the entire origin line fits
            // with the DirectWrite font before using the hardware renderer.
            let width = bounds.right - bounds.left;
            let height = bounds.bottom - bounds.top;
            let layout = write
                .CreateGdiCompatibleTextLayout(&text, &format, width, height, 1.0, None, true)
                .ok()?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics).ok()?;
            let overhang = layout.GetOverhangMetrics().ok()?;
            if metrics.lineCount != 1
                || metrics.widthIncludingTrailingWhitespace > width
                || overhang.right > 0.0
                || overhang.bottom > 0.0
            {
                return None;
            }
        } else {
            let ellipsis = write.CreateEllipsisTrimmingSign(&format).ok()?;
            format
                .SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &ellipsis,
                )
                .ok()?;
        }
        Some(Self {
            text,
            format,
            bounds,
        })
    }
}

struct Surface {
    brush: ID2D1SolidColorBrush,
    thumbnail: Option<Thumbnail>,
    target: ID2D1HwndRenderTarget,
    picture: Weak<Picture>,
    labels: Vec<Text>,
}

struct Thumbnail {
    tab: u64,
    revision: u64,
    bitmap: ID2D1Bitmap,
}

const PIXEL_FORMAT: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_IGNORE,
};

impl Surface {
    unsafe fn labels(picture: &Picture) -> Option<Vec<Text>> {
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        picture
            .labels
            .iter()
            .map(|label| Text::new(&write, label))
            .collect()
    }

    unsafe fn new(hwnd: HWND, size: D2D_SIZE_U, picture: &Rc<Picture>) -> Option<Self> {
        let labels = Self::labels(picture)?;
        let factory: ID2D1Factory = ui::vector::factory()?;
        let target = factory
            .CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_HARDWARE,
                    pixelFormat: PIXEL_FORMAT,
                    // The shared GDI layout uses physical pixels already.
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd: WindowHandle(hwnd),
                    pixelSize: size,
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                },
            )
            .ok()?;
        let brush = target
            .CreateSolidColorBrush(&color(picture.ink), None)
            .ok()?;
        Some(Self {
            brush,
            thumbnail: None,
            target,
            picture: Rc::downgrade(picture),
            labels,
        })
    }

    unsafe fn paint(&mut self, size: D2D_SIZE_U, picture: &Rc<Picture>) -> Option<bool> {
        if !std::ptr::eq(self.picture.as_ptr(), Rc::as_ptr(picture)) {
            self.labels = Self::labels(picture)?;
            self.brush.SetColor(&color(picture.ink));
            self.picture = Rc::downgrade(picture);
        }
        if self.target.GetPixelSize() != size {
            self.target.Resize(&size).ok()?;
        }
        let mut upload_failed = false;
        let destination = picture.thumbnail.and_then(|(tab, bounds)| {
            ui::previews::with_cached_bitmap(
                tab,
                bounds,
                |revision, width, height, source, destination| {
                    if self
                        .thumbnail
                        .as_ref()
                        .is_none_or(|image| image.tab != tab || image.revision != revision)
                    {
                        // One texture per popup. Keep the sole CPU source in
                        // the shared GDI cache and release the upload on change.
                        self.thumbnail = None;
                        self.thumbnail =
                            self.upload(width, height, source).map(|bitmap| Thumbnail {
                                tab,
                                revision,
                                bitmap,
                            });
                    }
                    upload_failed = self.thumbnail.is_none();
                    (!upload_failed).then(|| rect(destination))
                },
            )
        });
        if upload_failed {
            return None;
        }
        if destination.is_none() {
            self.thumbnail = None;
        }
        let target = &self.target;
        // EndDraw presents the entire bounded HWND target. Render the whole
        // card so resize and expose messages cannot leave stale back buffers.
        target.BeginDraw();
        target.Clear(Some(&color(picture.paper)));
        for label in &self.labels {
            target.DrawText(
                &label.text,
                &label.format,
                &label.bounds,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_GDI_NATURAL,
            );
        }
        if let Some((image, destination)) = self.thumbnail.as_ref().zip(destination.as_ref()) {
            target.DrawBitmap(
                &image.bitmap,
                Some(destination),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        target.EndDraw(None, None).ok()?;
        Some(destination.is_some())
    }

    unsafe fn upload(&self, width: usize, height: usize, source: &[u8]) -> Option<ID2D1Bitmap> {
        let pixels = expand_bgr(width, height, source)?;
        self.target
            .CreateBitmap(
                D2D_SIZE_U {
                    width: width as u32,
                    height: height as u32,
                },
                Some(pixels.as_ptr().cast()),
                (4 * width) as u32,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: PIXEL_FORMAT,
                    dpiX: 96.0,
                    dpiY: 96.0,
                },
            )
            .ok()
    }
}

fn expand_bgr(width: usize, height: usize, source: &[u8]) -> Option<Vec<u8>> {
    let bytes = width.checked_mul(height)?.checked_mul(4)?;
    if bytes == 0 || bytes > MAX_THUMBNAIL_BYTES {
        return None;
    }
    let pitch = (width * 3).next_multiple_of(4);
    if source.len() != pitch * height {
        return None;
    }
    let mut result = Vec::new();
    result.try_reserve_exact(bytes).ok()?;
    for row in source.chunks_exact(pitch) {
        for bgr in row[..width * 3].as_chunks::<3>().0 {
            result.extend_from_slice(&[bgr[0], bgr[1], bgr[2], 255]);
        }
    }
    Some(result)
}

fn rect(rect: RECT) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.left as f32,
        top: rect.top as f32,
        right: rect.right as f32,
        bottom: rect.bottom as f32,
    }
}

fn color(bgr: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: (bgr & 255) as f32 / 255.0,
        g: ((bgr >> 8) & 255) as f32 / 255.0,
        b: ((bgr >> 16) & 255) as f32 / 255.0,
        a: 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_window_surface_has_a_pixel_budget() {
        assert!(pixel_size(608, 460).is_some());
        assert!(pixel_size(1024, 512).is_some());
        assert!(pixel_size(1024, 513).is_none());
        assert!(pixel_size(i32::MAX, i32::MAX).is_none());
        assert!(pixel_size(0, 200).is_none());
    }

    #[test]
    fn upload_ignores_dib_padding_and_preserves_row_and_channel_order() {
        let bgr = [1, 2, 3, 4, 5, 6, 111, 112, 7, 8, 9, 10, 11, 12, 113, 114];
        assert_eq!(
            expand_bgr(2, 2, &bgr).as_deref(),
            Some([1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255].as_slice())
        );
        assert!(expand_bgr(2, 2, &bgr[..15]).is_none());
        assert!(expand_bgr(320, 193, &vec![0; 320 * 193 * 3]).is_none());
    }
}
