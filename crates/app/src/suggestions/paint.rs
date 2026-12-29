use super::{px, Popup, TEXT_LEADING, TEXT_TRAILING};
use std::time::Instant;
use ui::vector;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{COLORREF, RECT},
        Graphics::Gdi::*,
    },
};

#[derive(Default)]
pub(super) struct Fonts {
    title: HFONT,
    detail: HFONT,
}

impl Fonts {
    pub(super) unsafe fn for_dpi(dpi: u32) -> Self {
        Self {
            title: font(px(14, dpi), FW_NORMAL),
            detail: font(px(12, dpi), FW_NORMAL),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for handle in [self.title, self.detail] {
            if !handle.is_null() {
                unsafe { DeleteObject(handle) };
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Icon {
    Search,
    History,
    Bookmark,
    Tab,
    Address,
}

struct DisplayRow<'a> {
    title: &'a str,
    source: &'a str,
    address: &'a str,
    icon: Icon,
}

impl<'a> DisplayRow<'a> {
    fn new(label: &'a str, url: &'a str) -> Self {
        let (source, title) = label.split_once(" · ").unwrap_or(("", label));
        let (icon, address) = match source {
            "Recent search" => (Icon::History, search_host(url)),
            "History" => (Icon::History, url),
            "Open tab" => (Icon::Tab, url),
            "Bookmark" => (Icon::Bookmark, url),
            name if name.starts_with("Tab to search ") => (Icon::Address, ""),
            "Go to" => (Icon::Address, ""),
            name if name.starts_with("Search ") => (Icon::Search, search_host(url)),
            _ => {
                return Self {
                    title: label,
                    source: "",
                    address: url,
                    icon: Icon::Address,
                };
            }
        };
        Self {
            title,
            source,
            address,
            icon,
        }
    }
}

fn search_host(url: &str) -> &str {
    if let Some((_, address)) = url.split_once("://") {
        address.split(['/', '?', '#']).next().unwrap_or(address)
    } else {
        url
    }
}

pub(super) unsafe fn draw(dc: HDC, mut bounds: RECT, popup: &Popup) {
    let Some(theme) = popup.theme else {
        return;
    };
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let d = |value| px(value, popup.dpi);
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, theme.edge);
    FillRect(dc, &bounds, brush);
    bounds.left += d(1);
    bounds.top += d(1);
    bounds.right -= d(1);
    bounds.bottom -= d(1);
    SetDCBrushColor(dc, theme.surface);
    FillRect(dc, &bounds, brush);

    SelectObject(dc, GetStockObject(NULL_PEN));
    SelectObject(dc, brush);
    SetBkMode(dc, TRANSPARENT as i32);
    let (left, right, icon_x) = if popup.rtl {
        (
            d(TEXT_TRAILING),
            popup.width - d(TEXT_LEADING),
            popup.width - d(32),
        )
    } else {
        (d(TEXT_LEADING), popup.width - d(TEXT_TRAILING), d(16))
    };
    let mut utf16 = [0; 4096];
    let selection = popup
        .animation
        .selection_levels(popup.selected, Instant::now());
    for (row, (label, url)) in popup.items.iter().enumerate() {
        let row_bounds = popup.row_bounds(row);
        if RectVisible(dc, &row_bounds) == 0 {
            continue;
        }
        let hovered = popup.hovered == Some(row);
        let pressed = popup.pressed == Some(row) && hovered;
        let (base, text, muted) = if hovered {
            let detail = if theme.high {
                theme.hover_text
            } else {
                theme.muted
            };
            (theme.hover, theme.hover_text, detail)
        } else {
            (theme.surface, theme.text, theme.muted)
        };
        let level = if pressed { 255 } else { selection[row] };
        let background = blend(base, theme.selected, level);
        if hovered || level != 0 {
            fill_row(
                dc,
                row_bounds,
                if theme.high { 0 } else { d(12) },
                background,
            );
        }
        let text = blend(text, theme.selected_text, level);
        let muted = blend(muted, theme.selected_text, level);
        let top = row_bounds.top;
        if selection[row] != 0 {
            let rail_x = if popup.rtl {
                row_bounds.right - d(6)
            } else {
                row_bounds.left + d(4)
            };
            fill_row(
                dc,
                RECT {
                    left: rail_x,
                    right: rail_x + d(2),
                    top: top + d(8),
                    bottom: top + d(28),
                },
                if theme.high { 0 } else { d(2) },
                blend(
                    background,
                    if theme.high {
                        theme.selected_text
                    } else {
                        theme.accent
                    },
                    selection[row],
                ),
            );
        }

        let display = DisplayRow::new(label, url);
        draw_icon(dc, display.icon, icon_x, top + d(10), popup.dpi, muted);

        let alignment = if popup.rtl { DT_RIGHT } else { DT_LEFT };
        let title_direction = if popup.rtl { DT_RTLREADING } else { 0 };
        select_font(dc, popup.fonts.title);
        SetTextColor(dc, text);
        draw_line(
            dc,
            &[display.title],
            &mut utf16,
            RECT {
                left,
                right,
                top: top + d(2),
                bottom: top + d(20),
            },
            alignment | title_direction,
        );
        select_font(dc, popup.fonts.detail);
        SetTextColor(dc, muted);
        let separator = if display.source.is_empty() || display.address.is_empty() {
            ""
        } else {
            " · "
        };
        draw_line(
            dc,
            &[display.source, separator, display.address],
            &mut utf16,
            RECT {
                left,
                right,
                top: top + d(20),
                bottom: row_bounds.bottom - d(1),
            },
            alignment,
        );
    }
    RestoreDC(dc, saved);
}

fn blend(from: COLORREF, to: COLORREF, level: u8) -> COLORREF {
    if level == 0 {
        return from;
    }
    if level == 255 {
        return to;
    }
    let level = u32::from(level);
    let channel = |shift: u32| {
        let from = (from >> shift) & 255;
        let to = (to >> shift) & 255;
        ((from * (255 - level) + to * level + 127) / 255) << shift
    };
    channel(0) | channel(8) | channel(16)
}

unsafe fn fill_row(dc: HDC, bounds: RECT, diameter: i32, color: COLORREF) {
    if diameter > 0 && vector::rounded(dc, bounds, diameter as f32 / 2.0, color, None) {
        return;
    }
    SetDCBrushColor(dc, color);
    if diameter == 0 {
        FillRect(dc, &bounds, GetStockObject(DC_BRUSH));
    } else {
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
}

unsafe fn draw_icon(dc: HDC, icon: Icon, x: i32, y: i32, dpi: u32, color: COLORREF) {
    let d = |value| px(value, dpi);
    let width = d(1);
    let pen = CreatePen(PS_SOLID, width, color);
    let old_pen = if pen.is_null() {
        pen
    } else {
        SelectObject(dc, pen)
    };
    let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
    let point = |dx, dy| (x + d(dx), y + d(dy));
    let rect = |left, top, right, bottom| RECT {
        left: x + d(left),
        top: y + d(top),
        right: x + d(right),
        bottom: y + d(bottom),
    };
    let ellipse = |bounds: RECT| {
        if !vector::ellipse_outline(dc, bounds, color, width as f32) && !pen.is_null() {
            Ellipse(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        }
    };
    let path = |points: &[(i32, i32)]| {
        if !vector::polyline(dc, points, color, width as f32) && !pen.is_null() {
            let (x, y) = points[0];
            MoveToEx(dc, x, y, std::ptr::null_mut());
            for &(x, y) in &points[1..] {
                LineTo(dc, x, y);
            }
        }
    };
    match icon {
        Icon::Search => {
            ellipse(rect(1, 1, 12, 12));
            path(&[point(10, 10), point(15, 15)]);
        }
        Icon::History => {
            ellipse(rect(1, 1, 16, 16));
            path(&[point(8, 4), point(8, 8), point(11, 10)]);
        }
        Icon::Bookmark => {
            path(&[
                point(4, 2),
                point(12, 2),
                point(12, 14),
                point(8, 11),
                point(4, 14),
                point(4, 2),
            ]);
        }
        Icon::Tab => {
            let bounds = rect(1, 2, 16, 14);
            let diameter = d(4);
            if !vector::rounded_outline(dc, bounds, diameter as f32 / 2.0, color, width as f32)
                && !pen.is_null()
            {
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
            path(&[point(2, 6), point(14, 6)]);
        }
        Icon::Address => {
            ellipse(rect(1, 1, 16, 16));
            ellipse(rect(5, 1, 12, 16));
            path(&[point(2, 8), point(15, 8)]);
        }
    }
    SelectObject(dc, old_brush);
    if !pen.is_null() {
        SelectObject(dc, old_pen);
        DeleteObject(pen);
    }
}

unsafe fn draw_line(dc: HDC, parts: &[&str], text: &mut [u16], mut line: RECT, flags: u32) {
    if line.right <= line.left || line.bottom <= line.top {
        return;
    }
    let mut len = 0;
    for (unit, slot) in parts
        .iter()
        .flat_map(|value| value.encode_utf16())
        .zip(text.iter_mut())
    {
        *slot = unit;
        len += 1;
    }
    if len != 0 && (0xd800..=0xdbff).contains(&text[len - 1]) {
        len -= 1;
    }
    DrawTextW(
        dc,
        text.as_ptr(),
        len as i32,
        &mut line,
        flags | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

unsafe fn select_font(dc: HDC, font: HFONT) {
    let handle = if font.is_null() {
        GetStockObject(DEFAULT_GUI_FONT)
    } else {
        font
    };
    SelectObject(dc, handle);
}

unsafe fn font(height: i32, weight: FONT_WEIGHT) -> HFONT {
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        ANTIALIASED_QUALITY.into(),
        DEFAULT_PITCH as u32,
        w!("Segoe UI"),
    )
}

#[cfg(test)]
mod tests {
    use super::{DisplayRow, Icon};

    #[test]
    fn row_hierarchy_keeps_search_context_and_page_titles() {
        let url = "https://www.bing.com/search?q=history+query";
        let search = DisplayRow::new("Search Bing · history query", url);
        assert_eq!(search.title, "history query");
        assert_eq!(search.source, "Search Bing");
        assert_eq!(search.address, "www.bing.com");
        assert_eq!(search.icon, Icon::Search);

        let recent = DisplayRow::new("Recent search · history query", url);
        assert_eq!(recent.address, "www.bing.com");
        assert_eq!(recent.icon, Icon::History);

        let page = DisplayRow::new("Bookmark · History · Search", url);
        assert_eq!(page.title, "History · Search");
        assert_eq!(page.address, url);
        assert_eq!(page.icon, Icon::Bookmark);
    }
}
