use super::*;
use windows_sys::Win32::UI::{
    Controls::{
        BCM_GETNOTE, BCM_GETNOTELENGTH, BST_HOT, BST_INDETERMINATE, BST_UNCHECKED, BS_COMMANDLINK,
        BS_DEFCOMMANDLINK, CDDS_PREPAINT, CDIS_HOT, CDRF_SKIPDEFAULT, NMCUSTOMDRAW,
    },
    Input::KeyboardAndMouse::GetFocus,
};

const SWITCH_WIDTH: i32 = 36;
const SWITCH_GAP: i32 = 12;
const SWITCH_PAD: i32 = 2;

/// Returns the physical width available for a preference switch's label.
pub fn switch_label_width(row_width: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    (row_width - px(SWITCH_WIDTH, dpi) - px(SWITCH_GAP, dpi) - px(SWITCH_PAD, dpi)).max(0)
}

pub(super) unsafe fn custom_draw(
    theme: Theme,
    button: HWND,
    data: LPARAM,
    switches: bool,
) -> Option<LRESULT> {
    let draw = &*(data as *const NMCUSTOMDRAW);
    if draw.dwDrawStage != CDDS_PREPAINT || draw.hdc.is_null() {
        return None;
    }
    let style = GetWindowLongW(button, GWL_STYLE) as u32;
    let kind = (style & BS_TYPEMASK as u32) as i32;
    let scale = dpi(button);
    let switch_row = switches && kind == BS_AUTOCHECKBOX;
    let label_width = switch_label_width(draw.rc.right - draw.rc.left, scale);
    if style & (BS_BITMAP | BS_ICON | BS_PUSHLIKE) as u32 != 0
        || (!switch_row && style & BS_MULTILINE as u32 != 0)
        || (switch_row && label_width == 0)
    {
        return None;
    }
    let command = matches!(kind, BS_COMMANDLINK | BS_DEFCOMMANDLINK);
    let push = command || matches!(kind, BS_PUSHBUTTON | BS_DEFPUSHBUTTON);
    let check = matches!(
        kind,
        BS_CHECKBOX | BS_AUTOCHECKBOX | BS_3STATE | BS_AUTO3STATE
    );
    let radio = matches!(kind, BS_RADIOBUTTON | BS_AUTORADIOBUTTON);
    if !(push || check || radio) {
        return None;
    }

    let dc = draw.hdc;
    let saved = SaveDC(dc);
    if saved == 0 {
        return None;
    }
    let mut rect = draw.rc;
    let state = SendMessageW(button, BM_GETSTATE, 0, 0) as u32;
    let ui_state = SendMessageW(button, WM_QUERYUISTATE, 0, 0) as u32;
    let enabled = IsWindowEnabled(button) != 0;
    let hot = enabled && (state & BST_HOT != 0 || draw.uItemState & CDIS_HOT != 0);
    let pressed = enabled && state & BST_PUSHED != 0;
    let focused = enabled && GetFocus() == button && ui_state & UISF_HIDEFOCUS == 0;
    let primary = matches!(kind, BS_DEFPUSHBUTTON | BS_DEFCOMMANDLINK) && enabled;
    let rtl = GetWindowLongW(button, GWL_EXSTYLE) as u32 & WS_EX_RTLREADING != 0;
    let mut text_flags = if switch_row {
        DT_WORDBREAK
    } else {
        DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
    };
    if ui_state & UISF_HIDEACCEL != 0 {
        text_flags |= DT_HIDEPREFIX;
    }
    if rtl {
        text_flags |= DT_RTLREADING;
    }

    fill(dc, &rect, theme.surface);
    let (background, text, edge) = colors(theme, enabled, primary, hot, pressed);
    let focus_color = if primary { text } else { theme.text };
    if push {
        // Keep the native button type so the dialog manager continues to
        // choose the Enter action as focus moves.
        if style & BS_FLAT as u32 != 0 && !theme.high {
            if hot || pressed {
                smooth_round(dc, rect, px(6, scale), background, theme.surface);
            }
        } else {
            rounded_border(dc, rect, scale, background, edge, 6);
        }
        if focused {
            let ring = inset(rect, px(3, scale), px(3, scale));
            rounded_border(dc, ring, scale, background, focus_color, 4);
        }
        rect = inset(rect, px(8, scale), 0);
        text_flags |= if style & BS_CENTER as u32 == BS_RIGHT as u32 {
            DT_RIGHT
        } else if style & BS_CENTER as u32 == BS_LEFT as u32 {
            DT_LEFT
        } else {
            DT_CENTER
        };
    } else {
        let value = SendMessageW(button, BM_GETCHECK, 0, 0) as u32;
        let row_color = if switch_row && pressed {
            background
        } else if hot {
            theme.hover
        } else {
            theme.surface
        };
        if row_color != theme.surface {
            rounded(dc, rect, row_color, px(4, scale).max(1));
        }
        if switch_row {
            switch_glyph(
                row_color,
                dc,
                rect,
                scale,
                theme,
                enabled,
                pressed,
                value != BST_UNCHECKED,
            );
            rect.right = rect.left + label_width;
        } else {
            let glyph_right = style & BS_LEFTTEXT as u32 != 0;
            let size = px(16, scale).min(rect.bottom - rect.top).max(1);
            let padding = px(2, scale);
            let left = if glyph_right {
                rect.right - size - padding
            } else {
                rect.left + padding
            };
            let top = rect.top + (rect.bottom - rect.top - size) / 2;
            let glyph = RECT {
                left,
                top,
                right: left + size,
                bottom: top + size,
            };
            check_glyph(dc, glyph, scale, theme, enabled, pressed, radio, value);
            let gap = px(8, scale);
            if glyph_right {
                rect.right = glyph.left - gap;
                text_flags |= DT_RIGHT;
            } else {
                rect.left = glyph.right + gap;
            }
        }
        if focused {
            let focus = inset(draw.rc, 0, 1);
            // Use the native focus cue, honoring the system focus metrics.
            SetTextColor(dc, theme.text);
            SetBkColor(dc, row_color);
            DrawFocusRect(dc, &focus);
        }
    }

    SetTextColor(dc, text);
    SetBkMode(dc, TRANSPARENT as i32);
    select_font(dc, button);
    let capacity = GetWindowTextLengthW(button).saturating_add(1).max(1);
    let mut units = vec![0; capacity as usize];
    let count = GetWindowTextW(button, units.as_mut_ptr(), capacity);
    if command && count > 0 {
        draw_command(
            dc,
            button,
            rect,
            &units[..count as usize],
            text,
            background,
            scale,
            rtl,
            ui_state & UISF_HIDEACCEL != 0,
        );
    } else if count > 0 {
        if switch_row {
            let mut measured = rect;
            DrawTextW(
                dc,
                units.as_ptr(),
                count,
                &mut measured,
                text_flags | DT_CALCRECT,
            );
            rect.top += ((rect.bottom - measured.bottom) / 2).max(0);
            text_flags |= DT_WORD_ELLIPSIS;
        }
        crate::text::label(dc, &units[..count as usize], &mut rect, text_flags);
    }
    RestoreDC(dc, saved);
    Some(CDRF_SKIPDEFAULT as LRESULT)
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_command(
    dc: HDC,
    button: HWND,
    mut rect: RECT,
    title: &[u16],
    text: COLORREF,
    background: COLORREF,
    dpi: u32,
    rtl: bool,
    hide_prefix: bool,
) {
    let mut count = SendMessageW(button, BCM_GETNOTELENGTH, 0, 0).clamp(0, 4096) as u32 + 1;
    let mut note = vec![0u16; count as usize];
    let read = SendMessageW(
        button,
        BCM_GETNOTE,
        &mut count as *mut u32 as WPARAM,
        note.as_mut_ptr() as LPARAM,
    ) != 0;
    let length = note
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(note.len());
    let mut metrics = TEXTMETRICW::default();
    GetTextMetricsW(dc, &mut metrics);
    let line = metrics.tmHeight.max(px(14, dpi));
    let gap = px(3, dpi);
    let center_y = (rect.top + rect.bottom) / 2;
    let (arrow_x, direction) = if rtl {
        (rect.left + px(11, dpi), -1)
    } else {
        (rect.right - px(11, dpi), 1)
    };
    let arm = px(4, dpi);
    stroked_glyph(
        dc,
        [
            (arrow_x - direction * arm, center_y - arm),
            (arrow_x, center_y),
            (arrow_x - direction * arm, center_y + arm),
        ],
        text,
        px(1, dpi).max(1),
    );
    let mut flags = DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER;
    if rtl {
        rect.left += px(27, dpi);
        rect.right -= px(6, dpi);
        flags |= DT_RTLREADING | DT_RIGHT;
    } else {
        rect.left += px(6, dpi);
        rect.right -= px(27, dpi);
    }
    let mut heading = rect;
    if read && length != 0 {
        heading.top = center_y - line - gap / 2;
        heading.bottom = heading.top + line;
        rect.top = heading.bottom + gap;
        rect.bottom = rect.top + line;
        SetTextColor(dc, mix(text, background, 15));
        DrawTextW(
            dc,
            note.as_ptr(),
            length as i32,
            &mut rect,
            flags | DT_NOPREFIX,
        );
        SetTextColor(dc, text);
    }
    if hide_prefix {
        flags |= DT_HIDEPREFIX;
    }
    DrawTextW(dc, title.as_ptr(), title.len() as i32, &mut heading, flags);
}

fn colors(
    theme: Theme,
    enabled: bool,
    primary: bool,
    hot: bool,
    pressed: bool,
) -> (COLORREF, COLORREF, COLORREF) {
    if !enabled {
        return (mix(theme.field, theme.surface, 45), theme.muted, theme.edge);
    }
    if primary {
        // Move away from the contrast-paired foreground so that a hover or
        // press cannot make the action label harder to read.
        let opposite = !theme.primary_text & 0x00ff_ffff;
        let amount = if pressed {
            22
        } else if hot {
            12
        } else {
            0
        };
        let background = mix(theme.primary, opposite, amount);
        return (background, theme.primary_text, background);
    }
    if pressed || hot {
        let background = if pressed {
            mix(theme.hover, theme.hover_text, 8)
        } else {
            theme.hover
        };
        return (
            background,
            theme.hover_text,
            mix(theme.edge, theme.hover_text, 20),
        );
    }
    (theme.field, theme.text, theme.edge)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn switch_glyph(
    surface: COLORREF,
    dc: HDC,
    row: RECT,
    dpi: u32,
    theme: Theme,
    enabled: bool,
    pressed: bool,
    checked: bool,
) {
    let right = row.right - px(SWITCH_PAD, dpi);
    let height = px(20, dpi).min(row.bottom - row.top);
    let top = row.top + (row.bottom - row.top - height) / 2;
    let track = RECT {
        left: right - px(SWITCH_WIDTH, dpi),
        top,
        right,
        bottom: top + height,
    };
    let (background, thumb, edge) = if !enabled {
        let background = if checked {
            mix(theme.field, theme.primary, 18)
        } else {
            theme.field
        };
        (
            background,
            mix(theme.muted, theme.surface, 32),
            mix(theme.edge, theme.muted, 15),
        )
    } else if checked {
        colors(theme, true, true, false, pressed)
    } else {
        (theme.field, theme.muted, mix(theme.edge, theme.text, 38))
    };
    let border = px(1, dpi).max(1);
    let stroke = (background != edge).then_some((edge, border as f32));
    if theme.high || !crate::vector::rounded(dc, track, height as f32 / 2.0, background, stroke) {
        smooth_round_gdi(dc, track, height / 2, edge, surface);
        smooth_round_gdi(
            dc,
            inset(track, border, border),
            height / 2 - border,
            background,
            edge,
        );
    }

    let mut knob = inset(track, px(3, dpi), px(3, dpi));
    let diameter = knob.bottom - knob.top;
    if checked {
        knob.left = knob.right - diameter;
    } else {
        knob.right = knob.left + diameter;
    }
    if theme.high || !crate::vector::ellipse(dc, knob, thumb, None) {
        smooth_round_gdi(dc, knob, diameter / 2, thumb, background);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn check_glyph(
    dc: HDC,
    rect: RECT,
    dpi: u32,
    theme: Theme,
    enabled: bool,
    pressed: bool,
    radio: bool,
    value: u32,
) {
    let checked = value != BST_UNCHECKED;
    let (background, ink, edge) = if checked && enabled {
        colors(theme, true, true, false, pressed)
    } else if enabled {
        (theme.field, theme.text, mix(theme.edge, theme.text, 38))
    } else {
        (theme.surface, theme.muted, mix(theme.edge, theme.muted, 15))
    };
    rounded_border(dc, rect, dpi, background, edge, if radio { 8 } else { 4 });
    if !checked {
        return;
    }
    if radio {
        let dot = inset(rect, px(5, dpi), px(5, dpi));
        if !crate::vector::ellipse(dc, dot, ink, None) {
            rounded_gdi(dc, dot, ink, px(3, dpi).max(1));
        }
        return;
    }
    let w = rect.right - rect.left;
    let mid = (rect.top + rect.bottom) / 2;
    let thick = px(2, dpi).max(1);
    if value == BST_INDETERMINATE {
        fill(
            dc,
            &RECT {
                left: rect.left + w / 4,
                right: rect.right - w / 4,
                top: mid - thick / 2,
                bottom: mid + (thick + 1) / 2,
            },
            ink,
        );
    } else {
        stroked_glyph(
            dc,
            [
                (rect.left + w / 4, mid),
                (rect.left + w * 7 / 16, mid + w / 5),
                (rect.right - w / 5, mid - w / 4),
            ],
            ink,
            thick,
        );
    }
}

unsafe fn select_font(dc: HDC, hwnd: HWND) {
    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0);
    if font != 0 {
        SelectObject(dc, font as HGDIOBJ);
    }
}
