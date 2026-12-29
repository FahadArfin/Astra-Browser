use std::{mem::size_of, ptr};
use windows_sys::{
    core::PCWSTR,
    w,
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT},
        Graphics::Gdi::*,
        UI::{Controls::*, HiDpi::*, WindowsAndMessaging::*},
    },
};

use super::{Icon, Item, Theme};

const LABEL_INSET: i32 = 42;
const ICON_CENTER: i32 = 23;
const SHORTCUT_GAP: i32 = 22;

struct Colors {
    surface: COLORREF,
    hover: COLORREF,
    line: COLORREF,
    text: COLORREF,
    secondary: COLORREF,
    disabled: COLORREF,
}

impl Colors {
    fn new(dark: bool) -> Self {
        // All menu colors are neutral, so RGB and COLORREF byte order agree.
        if dark {
            Self {
                surface: 0x222222,
                hover: 0x383838,
                line: 0x363636,
                text: 0xf5f5f5,
                secondary: 0xd0d0d0,
                disabled: 0x909090,
            }
        } else {
            Self {
                surface: 0xfbfbfb,
                hover: 0xebebeb,
                line: 0xe2e2e2,
                text: 0x222222,
                secondary: 0x505050,
                disabled: 0x686868,
            }
        }
    }
}

pub(super) struct Style {
    colors: Colors,
    dpi: i32,
    rtl: bool,
    font: HFONT,
    small_font: HFONT,
    symbol_font: HFONT,
    pub(super) background: HBRUSH,
    pub(super) max_height: u32,
    max_width: i32,
    row_height: i32,
}

// Limit only the root menu. USER32 scrolls overflow instead of shifting
// the menu upward over the toolbar. Submenus retain their full work area.
pub(super) unsafe fn fit_below_toolbar(hwnd: HWND, popup: HMENU, anchor: POINT) {
    let mut work = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut client = RECT::default();
    if GetMonitorInfoW(
        MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST),
        &mut work,
    ) == 0
        || GetClientRect(hwnd, &mut client) == 0
    {
        return;
    }
    let mut bottom = POINT {
        x: client.right,
        y: client.bottom,
    };
    if ClientToScreen(hwnd, &mut bottom) == 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let available = bottom.y.min(work.rcWork.bottom) - anchor.y - scale(dpi, 8);
    // Allow Windows to choose another position if even one scrollable row won't fit.
    if available >= scale(dpi, 96) {
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_MAXHEIGHT,
            cyMax: available as u32,
            ..Default::default()
        };
        SetMenuInfo(popup, &info);
    }
}

impl Style {
    pub(super) unsafe fn new(
        hwnd: HWND,
        dc: HDC,
        anchor: POINT,
        theme: Theme,
        rtl: bool,
    ) -> Option<Self> {
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            ptr::from_mut(&mut metrics).cast(),
            0,
            dpi as u32,
        );
        let font_height = scale(dpi, 14).max(metrics.lfMenuFont.lfHeight.saturating_abs());
        let variable = w!("Segoe UI Variable Text");
        let mut font = create_font(font_height, variable);
        if !font_is(dc, font, "Segoe UI Variable") {
            DeleteObject(font);
            font = create_font(font_height, w!("Segoe UI"));
        }
        let small_font = create_font(font_height * 13 / 14, w!("Segoe UI"));
        let symbol_size = scale(dpi, 16);
        let mut symbol_font = create_font(symbol_size, w!("Segoe Fluent Icons"));
        if !font_is(dc, symbol_font, "Segoe Fluent Icons") {
            DeleteObject(symbol_font);
            symbol_font = create_font(symbol_size, w!("Segoe MDL2 Assets"));
        }
        let colors = Colors::new(theme.dark);
        let background = CreateSolidBrush(colors.surface);
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (max_width, max_height) = if GetMonitorInfoW(monitor, &mut info) != 0 {
            (
                (info.rcWork.right - info.rcWork.left - scale(dpi, 24)).clamp(1, scale(dpi, 560)),
                // USER32 supplies scroll controls when the rows exceed the work area.
                (info.rcWork.bottom - info.rcWork.top - scale(dpi, 8)).max(0) as u32,
            )
        } else {
            (scale(dpi, 560), 0)
        };
        let mut style = Self {
            colors,
            dpi,
            rtl,
            font,
            small_font,
            symbol_font,
            background,
            max_height,
            max_width,
            row_height: scale(dpi, 32),
        };
        if font.is_null() || small_font.is_null() || background.is_null() {
            return None;
        }
        let previous = SelectObject(dc, font);
        let mut text_metrics = TEXTMETRICW::default();
        if GetTextMetricsW(dc, &mut text_metrics) != 0 {
            style.row_height = style.row_height.max(text_metrics.tmHeight + scale(dpi, 10));
        }
        SelectObject(dc, previous);
        Some(style)
    }

    fn px(&self, dip: i32) -> i32 {
        scale(self.dpi, dip)
    }

    fn trailing(&self, has_submenus: bool) -> i32 {
        self.px(if has_submenus { 36 } else { 18 })
    }

    pub(super) fn content_width(&self, label: i32, shortcut: i32) -> i32 {
        let gap = if shortcut == 0 {
            0
        } else {
            self.px(SHORTCUT_GAP)
        };
        label + gap + shortcut
    }

    pub(super) fn menu_width(&self, content: i32, has_submenus: bool) -> i32 {
        (self.px(LABEL_INSET) + content + self.trailing(has_submenus))
            .clamp(self.px(224).min(self.max_width), self.max_width)
    }

    pub(super) fn row_height(&self, item: &Item) -> i32 {
        if item.separator {
            self.px(9)
        } else {
            self.row_height
        }
    }

    pub(super) unsafe fn text_width(&self, dc: HDC, text: &[u16], shortcut: bool) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let font = if shortcut { self.small_font } else { self.font };
        let previous = SelectObject(dc, font);
        let mut bounds = RECT::default();
        let prefix = if shortcut { DT_NOPREFIX } else { DT_HIDEPREFIX };
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut bounds,
            DT_CALCRECT | DT_SINGLELINE | prefix,
        );
        SelectObject(dc, previous);
        bounds.right - bounds.left
    }

    pub(super) unsafe fn draw(&self, info: &DRAWITEMSTRUCT, item: &Item) {
        let dc = info.hDC;
        let bounds = info.rcItem;
        let saved = SaveDC(dc);
        if saved == 0 || bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            if saved != 0 {
                RestoreDC(dc, saved);
            }
            return;
        }
        IntersectClipRect(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        FillRect(dc, &bounds, self.background);
        let mirror = GetLayout(dc) & LAYOUT_RTL != 0;
        let axis = Row {
            bounds,
            reverse: self.rtl != mirror,
        };
        let middle = bounds.top + (bounds.bottom - bounds.top) / 2;
        if item.separator {
            let line = axis.inner(self.px(8), self.px(8));
            fill(
                dc,
                RECT {
                    top: middle,
                    bottom: middle + self.px(1),
                    ..line
                },
                self.colors.line,
            );
            RestoreDC(dc, saved);
            return;
        }

        let disabled = info.itemState & (ODS_DISABLED | ODS_GRAYED) != 0 || !item.enabled();
        let highlighted = info.itemState & (ODS_SELECTED | ODS_HOTLIGHT) != 0;
        if highlighted {
            let pill = axis.inner(self.px(8), self.px(8));
            let pill = RECT {
                top: pill.top + self.px(1),
                bottom: pill.bottom - self.px(1),
                ..pill
            };
            if pill.right > pill.left && pill.bottom > pill.top {
                round_fill(dc, pill, self.px(7), self.colors.hover);
            }
        }
        let foreground = if disabled {
            self.colors.disabled
        } else {
            self.colors.text
        };
        let subtle = if disabled {
            self.colors.disabled
        } else {
            self.colors.secondary
        };
        SetBkMode(dc, TRANSPARENT as i32);
        let general = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        let label_direction = if self.rtl { DT_RTLREADING } else { 0 };
        let label_align = if axis.reverse { DT_RIGHT } else { DT_LEFT };
        let shortcut_align = if axis.reverse { DT_LEFT } else { DT_RIGHT };
        let leading = self.px(LABEL_INSET);
        let trailing = self.trailing(item.has_submenus);
        let shortcut_width = item
            .key_width
            .min((axis.width() - leading - trailing) / 2)
            .max(0);
        let shortcut_gap = if shortcut_width > 0 {
            self.px(SHORTCUT_GAP)
        } else {
            0
        };
        let prefix = if info.itemState & ODS_NOACCEL != 0 {
            DT_HIDEPREFIX
        } else {
            0
        };
        let mut label = axis.inner(leading, trailing + shortcut_width + shortcut_gap);
        if label.right > label.left {
            SelectObject(dc, self.font);
            SetTextColor(dc, foreground);
            DrawTextW(
                dc,
                item.label().as_ptr(),
                item.label().len() as i32,
                &mut label,
                general | label_align | label_direction | prefix,
            );
        }

        if !item.shortcut().is_empty() && shortcut_width > 0 {
            let mut shortcut = axis.inner(axis.width() - trailing - shortcut_width, trailing);
            SelectObject(dc, self.small_font);
            SetTextColor(dc, subtle);
            DrawTextW(
                dc,
                item.shortcut().as_ptr(),
                item.shortcut().len() as i32,
                &mut shortcut,
                general | shortcut_align | DT_NOPREFIX,
            );
        }

        let checked = info.itemState & ODS_CHECKED != 0 || item.state & MFS_CHECKED != 0;
        let icon = axis.leading_x(self.px(ICON_CENTER));
        if checked {
            self.stroke(
                dc,
                POINT { x: icon, y: middle },
                &[(-5, 0), (-2, 3), (5, -4)],
                2,
                foreground,
            );
        } else if let Some(mark) = item.icon {
            match mark {
                Icon::Glyph(glyph) => self.draw_glyph(dc, glyph, icon, bounds, subtle),
                Icon::ColorDot(rgb) => self.draw_dot(dc, icon, middle, rgb, subtle),
                Icon::Site(tab) => {
                    let half = self.px(8);
                    let rect = RECT {
                        left: icon - half,
                        top: middle - half,
                        right: icon + half,
                        bottom: middle + half,
                    };
                    let bg = if highlighted {
                        self.colors.hover
                    } else {
                        self.colors.surface
                    };
                    if !crate::icons::draw(dc, tab, rect, self.px(16), bg.swap_bytes() >> 8) {
                        self.draw_glyph(dc, 0xe774, icon, bounds, subtle);
                    }
                }
            }
        }
        if item.submenu {
            let arrow = axis.trailing_x(self.px(17));
            let direction = if axis.reverse { -1 } else { 1 };
            self.stroke(
                dc,
                POINT {
                    x: arrow,
                    y: middle,
                },
                &[
                    (-2 * direction, -3),
                    (2 * direction, 0),
                    (-2 * direction, 3),
                ],
                1,
                subtle,
            );
        }
        RestoreDC(dc, saved);
        if item.submenu {
            // USER32 appends its submenu arrow after WM_DRAWITEM. Limit the
            // exclusion to that arrow's strip in this row so it cannot overlap
            // the themed chevron, without clipping any subsequent menu row.
            let arrow = axis.inner(axis.width() - self.px(24), 0);
            ExcludeClipRect(dc, arrow.left, arrow.top, arrow.right, arrow.bottom);
        }
    }

    unsafe fn draw_glyph(&self, dc: HDC, glyph: u16, x: i32, row: RECT, ink: u32) {
        if self.symbol_font.is_null() {
            return;
        }
        SelectObject(dc, self.symbol_font);
        let mut index = 0;
        if GetGlyphIndicesW(dc, &glyph, 1, &mut index, 1) == u32::MAX || index == u16::MAX {
            return;
        }
        let mut bounds = RECT {
            left: x - self.px(12),
            right: x + self.px(12),
            ..row
        };
        SetTextColor(dc, ink);
        DrawTextW(
            dc,
            &glyph,
            1,
            &mut bounds,
            DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
        );
    }

    unsafe fn draw_dot(&self, dc: HDC, x: i32, y: i32, rgb: Option<u32>, outline: u32) {
        let radius = self.px(5);
        // Stored colors are RRGGBB and Win32 uses BBGGRR.
        let fill = rgb.map_or(outline, |color| color.swap_bytes() >> 8);
        let bounds = RECT {
            left: x - radius,
            top: y - radius,
            right: x + radius,
            bottom: y + radius,
        };
        if crate::vector::ellipse(dc, bounds, fill, Some((outline, 1.0))) {
            return;
        }
        SetDCBrushColor(dc, fill);
        SetDCPenColor(dc, outline);
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(DC_PEN));
        Ellipse(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
    }

    unsafe fn stroke(
        &self,
        dc: HDC,
        center: POINT,
        points: &[(i32, i32); 3],
        width: i32,
        ink: u32,
    ) {
        let width = self.px(width);
        let points = points.map(|(x, y)| (center.x + self.px(x), center.y + self.px(y)));
        if crate::vector::line(dc, points[0], points[1], ink, width as f32)
            && crate::vector::line(dc, points[1], points[2], ink, width as f32)
        {
            return;
        }
        let pen = CreatePen(PS_SOLID, width, ink);
        if !pen.is_null() {
            let previous = SelectObject(dc, pen);
            let points = points.map(|(x, y)| POINT { x, y });
            Polyline(dc, points.as_ptr(), points.len() as i32);
            SelectObject(dc, previous);
            DeleteObject(pen);
        }
    }
}

impl Drop for Style {
    fn drop(&mut self) {
        for object in [
            self.font,
            self.small_font,
            self.symbol_font,
            self.background,
        ] {
            if !object.is_null() {
                unsafe { DeleteObject(object) };
            }
        }
    }
}

struct Row {
    bounds: RECT,
    reverse: bool,
}

impl Row {
    fn width(&self) -> i32 {
        self.bounds.right - self.bounds.left
    }

    fn inner(&self, leading: i32, trailing: i32) -> RECT {
        let (left, right) = if self.reverse {
            (trailing, leading)
        } else {
            (leading, trailing)
        };
        RECT {
            left: self.bounds.left + left,
            right: self.bounds.right - right,
            ..self.bounds
        }
    }

    fn leading_x(&self, distance: i32) -> i32 {
        if self.reverse {
            self.bounds.right - distance
        } else {
            self.bounds.left + distance
        }
    }

    fn trailing_x(&self, distance: i32) -> i32 {
        self.leading_x(self.width() - distance)
    }
}

fn scale(dpi: i32, dip: i32) -> i32 {
    (dip * dpi + 48 * dip.signum()) / 96
}

unsafe fn create_font(height: i32, face: PCWSTR) -> HFONT {
    CreateFontW(
        -height,
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        u32::from(DEFAULT_CHARSET),
        0,
        0,
        u32::from(ANTIALIASED_QUALITY),
        0,
        face,
    )
}

unsafe fn font_is(dc: HDC, font: HFONT, family: &str) -> bool {
    if font.is_null() {
        return false;
    }
    let previous = SelectObject(dc, font);
    let mut actual = [0; 64];
    let length = GetTextFaceW(dc, actual.len() as i32, actual.as_mut_ptr());
    SelectObject(dc, previous);
    length > 0
        && String::from_utf16_lossy(&actual[..(length as usize).min(actual.len())])
            .starts_with(family)
}

unsafe fn fill(dc: HDC, bounds: RECT, color: u32) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &bounds, GetStockObject(DC_BRUSH));
}

unsafe fn round_fill(dc: HDC, bounds: RECT, radius: i32, color: u32) {
    if crate::vector::rounded(dc, bounds, radius as f32, color, None) {
        return;
    }
    SetDCBrushColor(dc, color);
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(NULL_PEN));
    RoundRect(
        dc,
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
        radius * 2,
        radius * 2,
    );
}
