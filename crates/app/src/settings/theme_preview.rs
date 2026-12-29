//! The Appearance card’s native illustration of Astra’s browser chrome.

use super::visual::stroke;
use ui::theme::Theme;
use ui::vector;
use windows_sys::{
    w,
    Win32::{
        Foundation::{COLORREF, POINT, RECT},
        Graphics::Gdi::*,
        UI::Controls::DRAWITEMSTRUCT,
    },
};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn inset(bounds: RECT, amount: i32) -> RECT {
    rect(
        bounds.left + amount,
        bounds.top + amount,
        bounds.right - amount,
        bounds.bottom - amount,
    )
}

fn rgb(value: u32) -> COLORREF {
    value.swap_bytes() >> 8
}

fn mix(base: COLORREF, color: COLORREF, amount: u32) -> COLORREF {
    let channel = |shift: u32| {
        let a = (base >> shift) & 255u32;
        let b = (color >> shift) & 255u32;
        ((a * (100 - amount) + b * amount + 50) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

unsafe fn fill(dc: HDC, bounds: RECT, color: COLORREF) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &bounds, GetStockObject(DC_BRUSH));
}

unsafe fn rounded(dc: HDC, bounds: RECT, diameter: i32, color: COLORREF) {
    if !vector::rounded(dc, bounds, diameter as f32 / 2.0, color, None) {
        rounded_gdi(dc, bounds, diameter, color);
    }
}

unsafe fn rounded_gdi(dc: HDC, bounds: RECT, diameter: i32, color: COLORREF) {
    SetDCBrushColor(dc, color);
    RoundRect(
        dc,
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
        diameter,
        diameter,
    );
}

unsafe fn bordered(dc: HDC, bounds: RECT, diameter: i32, edge: COLORREF, color: COLORREF) {
    if !vector::rounded(dc, bounds, diameter as f32 / 2.0, color, Some((edge, 1.0))) {
        rounded_gdi(dc, bounds, diameter, edge);
        rounded_gdi(dc, inset(bounds, 1), (diameter - 2).max(1), color);
    }
}

unsafe fn gradient(dc: HDC, bounds: RECT, top: COLORREF, bottom: COLORREF) {
    if bounds.top >= bounds.bottom {
        return;
    }
    let vertex = |x, y, color: COLORREF| TRIVERTEX {
        x,
        y,
        Red: ((color & 0xff) << 8) as u16,
        Green: (color & 0xff00) as u16,
        Blue: ((color >> 8) & 0xff00) as u16,
        Alpha: 0,
    };
    let points = [
        vertex(bounds.left, bounds.top, top),
        vertex(bounds.right, bounds.bottom, bottom),
    ];
    let mesh = GRADIENT_RECT {
        UpperLeft: 0,
        LowerRight: 1,
    };
    if GdiGradientFill(
        dc,
        points.as_ptr(),
        points.len() as u32,
        (&mesh as *const GRADIENT_RECT).cast(),
        1,
        GRADIENT_FILL_RECT_V,
    ) == 0
    {
        fill(dc, bounds, bottom);
    }
}

struct Font(HFONT);

impl Font {
    unsafe fn new(height: i32, weight: i32, face: *const u16) -> Self {
        Self(CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            DEFAULT_PITCH as u32,
            face,
        ))
    }

    unsafe fn draw(&self, dc: HDC, mut bounds: RECT, content: &[u16], color: COLORREF, align: u32) {
        if self.0.is_null() || bounds.left >= bounds.right {
            return;
        }
        let previous = SelectObject(dc, self.0);
        if !previous.is_null() {
            SetTextColor(dc, color);
            DrawTextW(
                dc,
                content.as_ptr(),
                content.len() as i32,
                &mut bounds,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            SelectObject(dc, previous);
        }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteObject(self.0) };
        }
    }
}

struct Scene {
    dc: HDC,
    scale: f32,
    icons: Font,
    labels: Font,
    theme: Theme,
    accent: COLORREF,
}

impl Scene {
    fn px(&self, dip: i32) -> i32 {
        (self.scale * dip as f32).round() as i32
    }

    unsafe fn glyph(&self, at: i32, row: RECT, glyph: u16, color: COLORREF) {
        let half = self.px(10);
        self.icons.draw(
            self.dc,
            rect(at - half, row.top, at + half, row.bottom),
            &[glyph],
            color,
            DT_CENTER,
        );
    }

    unsafe fn label(&self, row: RECT, content: &str, color: COLORREF) {
        let mut buffer = [0; 32];
        let mut length = 0;
        for (slot, unit) in buffer.iter_mut().zip(content.encode_utf16()) {
            *slot = unit;
            length += 1;
        }
        self.labels
            .draw(self.dc, row, &buffer[..length], color, DT_LEFT);
    }

    unsafe fn tabs(&self, row: RECT, tray: COLORREF) {
        let p = |dip| self.px(dip);
        let dc = self.dc;
        let theme = self.theme;
        let x = row.left;
        let right = row.right;
        let room = right - x >= p(500);

        self.glyph(x + p(17), row, 0xe89f, theme.muted);
        let mut start = x + p(32);
        if room {
            self.glyph(x + p(46), row, 0xe81e, theme.muted);
            start += p(32);
        }
        let width = ((right - start) / 3).min(p(162));
        let end = start + width;
        let tab = rect(start, row.top + p(4), end, row.bottom - p(3));
        let tab_color = mix(theme.surface, self.accent, if theme.dark { 25 } else { 17 });
        let tab_edge = mix(theme.edge, self.accent, if theme.dark { 56 } else { 48 });
        let mark = mix(self.accent, theme.text, if theme.dark { 24 } else { 12 });
        bordered(dc, tab, p(13).max(2), tab_edge, tab_color);
        let marker_top = tab.top + p(1).max(1);
        fill(
            dc,
            rect(
                start + p(9),
                marker_top,
                start + p(27),
                marker_top + p(2).max(1),
            ),
            mark,
        );
        self.glyph(start + p(17), tab, 0xe7c3, theme.text);
        self.glyph(end - p(15), tab, 0xe711, theme.muted);
        self.label(
            rect(start + p(29), tab.top, end - p(26), tab.bottom),
            "New tab",
            theme.text,
        );

        let mut add = end + p(17);
        if room {
            let second = end + p(6);
            let second_end = second + p(102);
            self.glyph(second + p(16), row, 0xe713, theme.muted);
            self.label(
                rect(second + p(29), row.top, second_end, row.bottom),
                "Settings",
                theme.muted,
            );
            add = second_end + p(17);
        }
        self.glyph(add, row, 0xe710, theme.text);
        self.glyph(right - p(112), row, 0xe721, theme.muted);
        for (offset, glyph) in [(79, 0xe921), (49, 0xe922), (19, 0xe8bb)] {
            self.glyph(right - p(offset), row, glyph, mix(tray, theme.text, 79));
        }
    }

    unsafe fn toolbar(&self, row: RECT) {
        let p = |dip| self.px(dip);
        let dc = self.dc;
        let theme = self.theme;
        let surface = mix(theme.surface, self.accent, if theme.dark { 13 } else { 11 });
        let edge = mix(theme.edge, self.accent, 17);
        let field = mix(theme.field, self.accent, if theme.dark { 10 } else { 4 });
        let room = row.right - row.left >= p(500);

        fill(dc, row, surface);
        fill(
            dc,
            rect(row.left, row.bottom - 1, row.right, row.bottom),
            edge,
        );
        for (offset, glyph, color) in [
            (17, 0xe72b, theme.muted),
            (42, 0xe72a, mix(surface, theme.muted, 63)),
            (67, 0xe72c, theme.text),
        ] {
            self.glyph(row.left + p(offset), row, glyph, color);
        }
        if room {
            self.glyph(row.left + p(92), row, 0xe80f, theme.text);
            self.glyph(row.right - p(65), row, 0xe728, theme.text);
            self.glyph(row.right - p(41), row, 0xe896, theme.text);
        }
        self.glyph(row.right - p(17), row, 0xe712, theme.text);
        let address = rect(
            row.left + p(if room { 109 } else { 84 }),
            row.top + p(4),
            row.right - p(if room { 81 } else { 34 }),
            row.bottom - p(4),
        );
        bordered(dc, address, address.bottom - address.top, edge, field);
        self.glyph(address.left + p(13), address, 0xe721, theme.muted);
        self.label(
            rect(
                address.left + p(25),
                address.top,
                address.right - p(25),
                address.bottom,
            ),
            "Search or enter URL",
            theme.muted,
        );
        self.glyph(address.right - p(14), address, 0xe734, theme.muted);
    }

    unsafe fn home(&self, page: RECT, fade: i32, background: COLORREF) {
        let p = |dip| self.px(dip);
        let dc = self.dc;
        let theme = self.theme;
        let center = (page.left + page.right) / 2;
        let search_width = ((page.right - page.left) * 2 / 5).min(p(254));
        let logo_y = page.top + p(22);
        let search_top = logo_y + p(19);
        if search_top + p(23) > fade {
            return;
        }
        let wordmark = Font::new(p(19).max(9), FW_SEMIBOLD as i32, w!("Segoe UI"));
        let mark = mix(background, mix(self.accent, theme.text, 60), 73);
        self.compass(center - p(24), logo_y, mark, mix(background, mark, 65));
        wordmark.draw(
            dc,
            rect(
                center - p(6),
                logo_y - p(14),
                center + p(51),
                logo_y + p(14),
            ),
            &[65, 115, 116, 114, 97],
            mix(background, theme.text, 79),
            DT_LEFT,
        );

        let search = rect(
            center - search_width / 2,
            search_top,
            center + search_width / 2,
            search_top + p(23),
        );
        let field = mix(theme.field, self.accent, if theme.dark { 13 } else { 5 });
        let edge = mix(theme.edge, self.accent, 20);
        bordered(dc, search, search.bottom - search.top, edge, field);
        self.glyph(search.left + p(14), search, 0xe721, theme.muted);
        self.label(
            rect(
                search.left + p(27),
                search.top,
                search.right - p(22),
                search.bottom,
            ),
            "Search or enter an address",
            theme.muted,
        );
        self.glyph(search.right - p(14), search, 0xe72a, theme.muted);
    }

    unsafe fn compass(&self, center: i32, middle: i32, star: COLORREF, orbit: COLORREF) {
        let dc = self.dc;
        let point = |x: f32, y: f32| POINT {
            x: center + (x * self.scale).round() as i32,
            y: middle + (y * self.scale).round() as i32,
        };
        // The same tilt, satellite and four concave points as the home mark.
        let tilted = |x, y| point(x * 0.848 + y * 0.530, y * 0.848 - x * 0.530);
        let outline: [(i32, i32); 33] = std::array::from_fn(|index| {
            let angle = index as f32 * std::f32::consts::TAU / 32.0;
            let (sine, cosine) = angle.sin_cos();
            let point = tilted(cosine * 14.0, sine * 5.0);
            (point.x, point.y)
        });
        stroke(dc, &outline, orbit, 1);
        let satellite = tilted(13.7, -2.1);
        let radius = self.px(1).max(1);
        let satellite = rect(
            satellite.x - radius,
            satellite.y - radius,
            satellite.x + radius,
            satellite.y + radius,
        );
        if !vector::ellipse(dc, satellite, orbit, None) {
            SetDCBrushColor(dc, orbit);
            Ellipse(
                dc,
                satellite.left,
                satellite.top,
                satellite.right,
                satellite.bottom,
            );
        }

        let points = [
            (0.0, -11.0),
            (2.1, -5.0),
            (3.4, -3.2),
            (9.0, 0.0),
            (3.4, 3.2),
            (2.1, 5.0),
            (0.0, 11.0),
            (-2.1, 5.0),
            (-3.4, 3.2),
            (-9.0, 0.0),
            (-3.4, -3.2),
            (-2.1, -5.0),
            (0.0, -11.0),
        ]
        .map(|(x, y)| point(x, y));
        if BeginPath(dc) != 0 {
            PolyBezier(dc, points.as_ptr(), points.len() as u32);
            CloseFigure(dc);
            EndPath(dc);
            SetDCBrushColor(dc, star);
            FillPath(dc);
        }
    }
}

pub(super) unsafe fn draw(item: &DRAWITEMSTRUCT, theme: Theme, accent: u32, dpi: u32) {
    let dc = item.hDC;
    let bounds = item.rcItem;
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    IntersectClipRect(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
    fill(dc, bounds, theme.surface);
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let dpi_scale = dpi.max(96) as f32 / 96.0;
    if !theme.high && width as f32 >= 180.0 * dpi_scale && height as f32 >= 75.0 * dpi_scale {
        let horizontal = width * 8 / 100;
        let scale = dpi_scale
            .min((width - horizontal * 2) as f32 / 427.0)
            .min(height as f32 / 166.0);
        let px = |dip: i32| (dip as f32 * scale).round() as i32;
        let accent = rgb(accent);
        let scene = Scene {
            dc,
            scale,
            theme,
            accent,
            icons: Font::new(px(14).max(7), FW_NORMAL as i32, w!("Segoe MDL2 Assets")),
            labels: Font::new(px(12).max(8), FW_NORMAL as i32, w!("Segoe UI")),
        };
        SetBkMode(dc, TRANSPARENT as i32);
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(NULL_PEN));

        let frame = rect(
            bounds.left + horizontal,
            bounds.top + px(4),
            bounds.right - horizontal,
            bounds.bottom,
        );
        let border = mix(theme.edge, accent, if theme.dark { 22 } else { 24 });
        let tray = mix(theme.tray, accent, if theme.dark { 31 } else { 27 });
        let window = rect(
            frame.left + px(5),
            frame.top + px(5),
            frame.right - px(5),
            frame.bottom,
        );
        let tabs = rect(window.left, window.top, window.right, window.top + px(29));
        let toolbar = rect(window.left, tabs.bottom, window.right, tabs.bottom + px(29));
        let page = rect(window.left, toolbar.bottom, window.right, window.bottom);
        let page_color = if theme.dark {
            mix(rgb(0x191c24), accent, 9)
        } else {
            mix(rgb(0xf4f6fb), accent, 6)
        };
        let fade_start = page.top + (page.bottom - page.top) * 64 / 100;
        let fade_middle = (fade_start + page.bottom) / 2;

        rounded(dc, frame, px(14), border);
        rounded(dc, window, px(9), tray);
        gradient(
            dc,
            rect(page.left, page.top, page.right, fade_start),
            mix(page_color, accent, 6),
            page_color,
        );
        let soft_edge = mix(border, theme.surface, 50);
        let soft_page = mix(page_color, theme.surface, 50);
        gradient(
            dc,
            rect(frame.left, fade_start, frame.right, fade_middle),
            border,
            soft_edge,
        );
        gradient(
            dc,
            rect(frame.left, fade_middle, frame.right, frame.bottom),
            soft_edge,
            theme.surface,
        );
        gradient(
            dc,
            rect(page.left, fade_start, page.right, fade_middle),
            page_color,
            soft_page,
        );
        gradient(
            dc,
            rect(page.left, fade_middle, page.right, page.bottom),
            soft_page,
            theme.surface,
        );

        scene.tabs(tabs, tray);
        scene.toolbar(toolbar);
        scene.home(page, fade_start, page_color);
    }
    RestoreDC(dc, saved);
}
