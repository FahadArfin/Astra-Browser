use std::cell::RefCell;

use windows::{
    core::{w, PCWSTR},
    Win32::Graphics::{
        Direct2D::{
            Common::D2D_RECT_F, ID2D1DeviceContext, ID2D1SolidColorBrush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        },
        DirectWrite::*,
    },
};
use windows_sys::Win32::Foundation::RECT;

use super::{px, Face};

const FORMAT_LIMIT: usize = 16;
type FormatKey = (usize, i32, bool);

struct Formats {
    factory: IDWriteFactory,
    entries: Vec<(FormatKey, IDWriteTextFormat)>,
}

thread_local! {
    static FORMATS: RefCell<Option<Formats>> = const { RefCell::new(None) };
}

impl Formats {
    unsafe fn new() -> Option<Self> {
        Some(Self {
            factory: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?,
            entries: Vec::new(),
        })
    }

    unsafe fn get(&mut self, face: Face, dpi: u32, center: bool) -> Option<IDWriteTextFormat> {
        let (size, weight, family) = face.font_spec();
        let size = px(size, dpi);
        let key = (face as usize, size, center);
        if let Some((_, format)) = self.entries.iter().find(|(candidate, _)| *candidate == key) {
            return Some(format.clone());
        }

        let format = self
            .factory
            .CreateTextFormat(
                PCWSTR(family),
                None,
                DWRITE_FONT_WEIGHT(weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size as f32,
                w!(""),
            )
            .ok()?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
        format
            .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
            .ok()?;
        if center {
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER).ok()?;
        } else {
            let ellipsis = self.factory.CreateEllipsisTrimmingSign(&format).ok()?;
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

        if self.entries.len() == FORMAT_LIMIT {
            self.entries.remove(0);
        }
        self.entries.push((key, format.clone()));
        Some(format)
    }
}

/// Draw in physical pixels on the active title-strip render target.
/// The context must be drawing at 96 DPI with the requested ink set on `brush`.
pub(super) unsafe fn label(
    ctx: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    r: RECT,
    text: &str,
    face: Face,
    dpi: u32,
    center: bool,
) -> bool {
    if text.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return true;
    }

    // Keep the same UTF-16 work bound as the native chrome painter.
    let mut units = [0; 512];
    let mut len = 0;
    for (slot, unit) in units.iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
        len += 1;
    }
    if len == units.len() && (0xd800..=0xdbff).contains(&units[len - 1]) {
        len -= 1;
    }

    let format = FORMATS.with(|cache| {
        let mut slot = cache.try_borrow_mut().ok()?;
        if slot.is_none() {
            *slot = Formats::new();
        }
        slot.as_mut()?.get(face, dpi, center)
    });
    let Some(format) = format else {
        return false;
    };
    let area = D2D_RECT_F {
        left: r.left as f32,
        top: r.top as f32,
        right: r.right as f32,
        bottom: r.bottom as f32,
    };
    ctx.DrawText(
        &units[..len],
        &format,
        &area,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
    true
}
