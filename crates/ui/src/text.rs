//! Native labels use fractional DirectWrite advances, in physical pixels.
//! A thread-local DC target and a small format cache retain no page titles.
use std::cell::RefCell;
use windows::{
    core::w,
    Win32::{
        Foundation::RECT as Bounds,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC as Dc,
        },
    },
};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};

type CachedFormat = ((i32, i32, u32), IDWriteTextFormat);
struct Renderer {
    write: IDWriteFactory,
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    formats: Vec<CachedFormat>,
}
thread_local! {static RENDERER:RefCell<Option<Renderer>>=const{RefCell::new(None)};}

pub(crate) fn release() {
    RENDERER.with(|slot| {
        if let Ok(mut cache) = slot.try_borrow_mut() {
            cache.take();
        }
    });
}

impl Renderer {
    unsafe fn new() -> Option<Self> {
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let factory: ID2D1Factory =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
        let target = factory
            .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.,
                dpiY: 96.,
                ..Default::default()
            })
            .ok()?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = target
            .CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)
            .ok()?;
        Some(Self {
            write,
            target,
            brush,
            formats: Vec::new(),
        })
    }
    unsafe fn format(&mut self, size: i32, weight: i32, flags: u32) -> Option<IDWriteTextFormat> {
        let key = (size, weight, flags);
        if let Some((_, format)) = self.formats.iter().find(|(k, _)| *k == key) {
            return Some(format.clone());
        }
        let format = self
            .write
            .CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT(weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size as f32,
                w!(""),
            )
            .ok()?;
        if flags & DT_SINGLELINE != 0 {
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
        }
        if flags & DT_VCENTER != 0 {
            format
                .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
                .ok()?;
        }
        if flags & DT_CENTER != 0 {
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER).ok()?;
        } else if flags & DT_RIGHT != 0 {
            format
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)
                .ok()?;
        }
        if flags & (DT_END_ELLIPSIS | DT_WORD_ELLIPSIS) != 0 {
            let sign = self.write.CreateEllipsisTrimmingSign(&format).ok()?;
            format
                .SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &sign,
                )
                .ok()?;
        }
        if self.formats.len() >= 32 {
            self.formats.clear();
        }
        self.formats.push((key, format.clone()));
        Some(format)
    }
    unsafe fn draw(
        &mut self,
        dc: HDC,
        s: &[u16],
        r: RECT,
        flags: u32,
        face: LOGFONTW,
    ) -> Option<()> {
        let format = self.format(-face.lfHeight, face.lfWeight, flags)?;
        let bounds = Bounds {
            left: r.left,
            right: r.right,
            top: r.top,
            bottom: r.bottom,
        };
        self.target.BindDC(Dc(dc), &bounds).ok()?;
        let c = GetTextColor(dc);
        self.brush.SetColor(&D2D1_COLOR_F {
            r: (c & 255) as f32 / 255.,
            g: ((c >> 8) & 255) as f32 / 255.,
            b: ((c >> 16) & 255) as f32 / 255.,
            a: 1.,
        });
        let area = D2D_RECT_F {
            left: 0.,
            top: 0.,
            right: (r.right - r.left) as f32,
            bottom: (r.bottom - r.top) as f32,
        };
        self.target.BeginDraw();
        self.target.DrawText(
            s,
            &format,
            &area,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        self.target.EndDraw(None, None).ok()
    }
}

/// Only replace the unfocused native edit paint if the entire address fits.
/// # Safety
/// The calling thread owns the edit DC with its actual font selected.
pub unsafe fn resting_address(dc: HDC, url: &[u16], r: RECT, background: u32) {
    if url.is_empty()
        || !url.iter().all(|u| (32..127).contains(u))
        || r.right > 4096
        || r.bottom <= 0
        || r.right <= 0
    {
        return;
    }
    let mut face = LOGFONTW::default();
    if GetObjectW(
        GetCurrentObject(dc, OBJ_FONT as u32),
        std::mem::size_of::<LOGFONTW>() as i32,
        (&raw mut face).cast(),
    ) == 0
        || face.lfHeight >= 0
    {
        return;
    }
    let flags = DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER;
    RENDERER.with(|cache| {
        let mut slot = cache.try_borrow_mut().ok()?;
        if slot.is_none() {
            *slot = Renderer::new();
        }
        let renderer = slot.as_mut()?;
        let format = renderer.format(-face.lfHeight, face.lfWeight, flags)?;
        let layout = renderer
            .write
            .CreateTextLayout(url, &format, r.right as f32, r.bottom as f32)
            .ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics).ok()?;
        if metrics.lineCount == 1
            && metrics.widthIncludingTrailingWhitespace.ceil() + 2.0 <= r.right as f32
        {
            SetDCBrushColor(dc, background);
            FillRect(dc, &r, GetStockObject(DC_BRUSH));
            if renderer.draw(dc, url, r, flags, face).is_none() {
                let mut rect = r;
                DrawTextW(dc, url.as_ptr(), url.len() as i32, &mut rect, flags);
                *slot = None;
            }
        }
        Some(())
    });
}

/// Paint a label using the selected Segoe UI font and current text color.
/// # Safety
/// The calling thread must own a valid pixel-mapped DC for this paint.
pub unsafe fn label(dc: HDC, s: &[u16], r: &mut RECT, flags: u32) {
    if s.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return;
    }
    // Preserve a visible keyboard mnemonic through the native path. When
    // cues are hidden, remove only mnemonic markers, retaining escaped &&.
    if flags & (DT_HIDEPREFIX | DT_NOPREFIX) == DT_HIDEPREFIX && s.contains(&38) {
        let mut literal = Vec::with_capacity(s.len());
        let mut iter = s.iter().copied();
        while let Some(unit) = iter.next() {
            if unit == 38 {
                if let Some(next) = iter.next() {
                    literal.push(next);
                }
            } else {
                literal.push(unit);
            }
        }
        return label(dc, &literal, r, flags | DT_NOPREFIX);
    }
    let mut face = LOGFONTW::default();
    let compatible = flags & (DT_RTLREADING | DT_CALCRECT) == 0
        && (flags & DT_NOPREFIX != 0 || !s.contains(&38))
        && r.right - r.left <= 4096
        && r.bottom - r.top <= 512
        && GetObjectW(
            GetCurrentObject(dc, OBJ_FONT as u32),
            std::mem::size_of::<LOGFONTW>() as i32,
            (&raw mut face).cast(),
        ) != 0
        && face.lfHeight < 0
        && face
            .lfFaceName
            .iter()
            .copied()
            .take_while(|unit| *unit != 0)
            .eq("Segoe UI".encode_utf16());
    if compatible
        && RENDERER
            .with(|cache| {
                let mut slot = cache.try_borrow_mut().ok()?;
                if slot.is_none() {
                    *slot = Renderer::new();
                }
                let result = slot.as_mut()?.draw(dc, s, *r, flags, face);
                if result.is_none() {
                    *slot = None;
                }
                result
            })
            .is_some()
    {
        return;
    }
    DrawTextW(dc, s.as_ptr(), s.len() as i32, r, flags);
}
