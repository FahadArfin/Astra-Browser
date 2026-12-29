//! A small, input-transparent window silhouette for a detached tab drag.

use super::*;
use ui::{theme::Theme, vector};

const CLASS: PCWSTR = w!("AstraTabDragPreview");
const WIDTH: i32 = 264;
const HEIGHT: i32 = 60;
const RADIUS: i32 = 10;

#[derive(Clone, Copy)]
struct Target {
    monitor: HMONITOR,
    work: RECT,
    dpi: u32,
}

#[derive(Clone)]
struct Ghost {
    owner: HWND,
    popup: HWND,
    target: Target,
    bounds: RECT,
    tab: u64,
    title: Rc<str>,
    theme: Theme,
    dark: bool,
}

thread_local! {
    static GHOST: RefCell<Option<Ghost>> = const { RefCell::new(None) };
}

pub(super) unsafe fn class() -> WNDCLASSEXW {
    WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: CLASS,
        ..Default::default()
    }
}

impl Target {
    unsafe fn new(monitor: HMONITOR, fallback_dpi: u32) -> Option<Self> {
        let work = monitor_info(monitor)?.rcWork;
        let mut x = 0;
        let mut y = 0;
        let dpi = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) >= 0 {
            x
        } else {
            fallback_dpi
        };
        Some(Self {
            monitor,
            work,
            dpi: dpi.clamp(96, 768),
        })
    }

    fn bounds(self, point: POINT) -> Option<RECT> {
        let d = |n| pixels(n, self.dpi);
        let width = d(WIDTH);
        let height = d(HEIGHT);
        let right = self.work.right - width;
        let bottom = self.work.bottom - height;
        if right < self.work.left || bottom < self.work.top {
            return None;
        }
        let left = point.x.saturating_add(d(14)).clamp(self.work.left, right);
        let top = point.y.saturating_add(d(18)).clamp(self.work.top, bottom);
        Some(RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        })
    }
}

pub(super) fn show(owner: HWND, screen: POINT, dpi: u32, title: &str, id: u64, dark: bool) {
    // Never keep the state borrowed when calling Win32. Position and teardown
    // can send messages to this window or its owner before returning.
    let previous = GHOST.with_borrow(Clone::clone);
    if let Some(other) = previous.as_ref().filter(|ghost| ghost.owner != owner) {
        hide(other.owner);
    }
    let previous = previous.filter(|ghost| ghost.owner == owner);
    unsafe {
        let monitor = MonitorFromPoint(screen, MONITOR_DEFAULTTONEAREST);
        let target = previous
            .as_ref()
            .map(|ghost| ghost.target)
            .filter(|target| target.monitor == monitor)
            .or_else(|| Target::new(monitor, dpi));
        let Some(target) = target else {
            hide(owner);
            return;
        };
        let Some(bounds) = target.bounds(screen) else {
            hide(owner);
            return;
        };

        let theme = Theme::for_window(owner);
        let same_contents = previous.as_ref().filter(|ghost| {
            ghost.target.dpi == target.dpi
                && ghost.tab == id
                && ghost.title.as_ref() == title
                && ghost.theme == theme
                && ghost.dark == dark
        });
        if same_contents.is_some_and(|ghost| same_rect(ghost.bounds, bounds)) {
            return;
        }

        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let resize = previous
            .as_ref()
            .is_none_or(|ghost| ghost.target.dpi != target.dpi);
        let popup = previous
            .as_ref()
            .map_or_else(|| create_popup(owner, bounds), |ghost| ghost.popup);
        if popup.is_null() {
            return;
        }
        if resize {
            let diameter = 2 * pixels(RADIUS, target.dpi);
            let region = CreateRoundRectRgn(0, 0, width, height, diameter, diameter);
            if !region.is_null() && SetWindowRgn(popup, region, 0) == 0 {
                DeleteObject(region);
            }
        }

        GHOST.replace(Some(Ghost {
            owner,
            popup,
            target,
            bounds,
            tab: id,
            title: same_contents.map_or_else(|| Rc::from(title), |ghost| ghost.title.clone()),
            theme,
            dark,
        }));
        let mut flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
        if !resize {
            flags |= SWP_NOSIZE;
        }
        if previous.is_none() {
            flags |= SWP_SHOWWINDOW;
        }
        if SetWindowPos(
            popup,
            null_mut(),
            bounds.left,
            bounds.top,
            width,
            height,
            flags,
        ) == 0
        {
            hide(owner);
        } else if same_contents.is_none() {
            InvalidateRect(popup, null(), 0);
            UpdateWindow(popup);
        }
    }
}

unsafe fn create_popup(owner: HWND, bounds: RECT) -> HWND {
    // The layered transparent style passes input through even on another
    // thread. A disabled tool window is also skipped by WindowFromPoint.
    let popup = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        CLASS,
        w!(""),
        WS_POPUP | WS_DISABLED,
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
        owner,
        null_mut(),
        GetModuleHandleW(null()),
        null(),
    );
    if popup.is_null() {
        return popup;
    }
    if SetLayeredWindowAttributes(popup, 0, 255, LWA_ALPHA) == 0 {
        DestroyWindow(popup);
        return null_mut();
    }
    let disabled = 1i32;
    DwmSetWindowAttribute(
        popup,
        DWMWA_TRANSITIONS_FORCEDISABLED as u32,
        std::ptr::from_ref(&disabled).cast(),
        size_of::<i32>() as u32,
    );
    popup
}

pub(super) fn hide(owner: HWND) {
    let ghost = GHOST.with_borrow_mut(|current| {
        if current.as_ref().is_some_and(|ghost| ghost.owner == owner) {
            current.take()
        } else {
            None
        }
    });
    if let Some(ghost) = ghost {
        unsafe { DestroyWindow(ghost.popup) };
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => return HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => return 1,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            InvalidateRect(hwnd, null(), 0);
        }
        WM_PRINTCLIENT if wp != 0 => {
            paint_client(hwnd, wp as HDC);
            return 0;
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint_client(hwnd, dc);
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_NCDESTROY => GHOST.with_borrow_mut(|current| {
            if current.as_ref().is_some_and(|ghost| ghost.popup == hwnd) {
                *current = None;
            }
        }),
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn paint_client(hwnd: HWND, dc: HDC) {
    let ghost = GHOST.with_borrow(|current| {
        current
            .as_ref()
            .filter(|ghost| ghost.popup == hwnd)
            .cloned()
    });
    let mut client = RECT::default();
    if let Some(ghost) = ghost.filter(|_| !dc.is_null() && GetClientRect(hwnd, &mut client) != 0) {
        paint(dc, client, &ghost);
    }
}

unsafe fn fill(dc: HDC, bounds: RECT, color: u32) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &bounds, GetStockObject(DC_BRUSH));
}

unsafe fn round(dc: HDC, bounds: RECT, diameter: i32, color: u32) {
    if vector::rounded(dc, bounds, diameter as f32 / 2.0, color, None) {
        return;
    }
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

unsafe fn paint(dc: HDC, client: RECT, ghost: &Ghost) {
    let d = |n| pixels(n, ghost.target.dpi);
    let theme = Theme::for_window(ghost.owner);
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(NULL_PEN));
    let border = if theme.high {
        theme.text
    } else if ghost.dark {
        theme.muted
    } else {
        theme.edge
    };
    let line = d(if theme.high { 2 } else { 1 });
    let frame = RECT {
        left: line,
        top: line,
        right: client.right - line,
        bottom: client.bottom - line,
    };
    fill(dc, client, border);
    round(dc, frame, d(2 * RADIUS) - 2 * line, theme.tray);

    let tab = RECT {
        left: d(6),
        top: d(5),
        right: frame.right - d(65),
        bottom: d(35),
    };
    round(dc, tab, d(14), theme.surface);
    let icon = RECT {
        left: d(13),
        top: d(12),
        right: d(29),
        bottom: d(28),
    };
    if theme.high || !ui::icons::draw(dc, ghost.tab, icon, d(16), theme.surface.swap_bytes() >> 8) {
        paint_icon(dc, ghost.owner, icon, d(16), theme);
    }

    let font = CreateFontW(
        -d(13),
        0,
        0,
        0,
        600,
        0,
        0,
        0,
        DEFAULT_CHARSET.into(),
        0,
        0,
        ANTIALIASED_QUALITY.into(),
        DEFAULT_PITCH.into(),
        w!("Segoe UI"),
    );
    if !font.is_null() {
        SelectObject(dc, font);
    }
    let mut label_bounds = RECT {
        left: icon.right + d(8),
        right: tab.right - d(7),
        ..tab
    };
    let title = label(&ghost.title);
    let title = wide(if title.trim().is_empty() {
        "New tab"
    } else {
        &title
    });
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, theme.text);
    DrawTextW(
        dc,
        title.as_ptr(),
        -1,
        &mut label_bounds,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );

    let separator = RECT {
        top: d(36),
        bottom: d(36) + line,
        ..frame
    };
    fill(
        dc,
        separator,
        if theme.high { theme.text } else { theme.edge },
    );
    let address = RECT {
        left: d(12),
        top: d(43),
        right: frame.right - d(12),
        bottom: d(53),
    };
    if theme.high {
        round(dc, address, d(10), theme.text);
        round(
            dc,
            RECT {
                left: address.left + line,
                top: address.top + line,
                right: address.right - line,
                bottom: address.bottom - line,
            },
            d(10) - 2 * line,
            theme.field,
        );
    } else {
        round(dc, address, d(10), theme.field);
    }
    paint_controls(dc, frame.right, ghost.target.dpi, theme.muted);

    RestoreDC(dc, saved);
    if !font.is_null() {
        DeleteObject(font);
    }
}

unsafe fn paint_icon(dc: HDC, owner: HWND, bounds: RECT, side: i32, theme: Theme) {
    if !theme.high {
        let icon = GetClassLongPtrW(owner, GCLP_HICONSM) as HICON;
        if !icon.is_null()
            && DrawIconEx(
                dc,
                bounds.left,
                bounds.top,
                icon,
                side,
                side,
                0,
                null_mut(),
                DI_NORMAL,
            ) != 0
        {
            return;
        }
    }
    // A monochrome document remains legible with any contrast palette.
    let inset = (side / 8).max(1);
    let outer = RECT {
        left: bounds.left + inset,
        right: bounds.right - inset,
        ..bounds
    };
    let inner = RECT {
        left: outer.left + inset,
        top: outer.top + inset,
        right: outer.right - inset,
        bottom: outer.bottom - inset,
    };
    round(dc, outer, 2 * inset, theme.text);
    round(dc, inner, inset, theme.surface);
}

unsafe fn paint_controls(dc: HDC, right: i32, dpi: u32, ink: u32) {
    let d = |n| pixels(n, dpi);
    let y = d(19);
    let arm = d(3);
    let width = d(1);
    let path = |points: &[(i32, i32)]| {
        if !vector::polyline(dc, points, ink, width as f32) {
            let pen = CreatePen(PS_SOLID, width, ink);
            if !pen.is_null() {
                let old = SelectObject(dc, pen);
                let (x, y) = points[0];
                MoveToEx(dc, x, y, null_mut());
                for &(x, y) in &points[1..] {
                    LineTo(dc, x, y);
                }
                SelectObject(dc, old);
                DeleteObject(pen);
            }
        }
    };
    let x = right - d(51);
    path(&[(x - arm, y + arm), (x + arm + width, y + arm)]);
    let x = right - d(32);
    path(&[
        (x - arm, y - arm),
        (x + arm, y - arm),
        (x + arm, y + arm),
        (x - arm, y + arm),
        (x - arm, y - arm),
    ]);
    let x = right - d(13);
    path(&[(x - arm, y - arm), (x + arm + width, y + arm + width)]);
    path(&[(x - arm, y + arm), (x + arm + width, y - arm - width)]);
}
