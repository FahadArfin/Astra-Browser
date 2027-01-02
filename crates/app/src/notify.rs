//! Owner-bound Win32 banners for site notifications and browser warnings.

use crate::frame::motion;
use engine::{downloads::Warning, security::NavigationBlock};
use std::cell::Cell;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateFontW, DeleteObject, GetMonitorInfoW, MonitorFromWindow, COLOR_BTNFACE,
    HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[cfg(test)]
mod tests;

const ORIGIN: u16 = 100;
const TITLE: u16 = 101;
const BODY: u16 = 102;
const OPEN: u16 = 1001;
const DISMISS: u16 = 1002;
const EXPIRE: usize = 1;
const REPOSITION: usize = 2;
const SS_NOPREFIX: u32 = 0x0080;
const SS_EDITCONTROL: u32 = 0x2000;
const SS_ENDELLIPSIS: u32 = 0x4000;

struct Banner {
    owner: HWND,
    dpi: u32,
    normal_font: HFONT,
    title_font: HFONT,
    finish: Option<Box<dyn FnOnce(bool)>>,
    opened: bool,
}

impl Drop for Banner {
    fn drop(&mut self) {
        for font in [self.normal_font, self.title_font] {
            if !font.is_null() {
                unsafe { DeleteObject(font) };
            }
        }
    }
}

#[derive(Clone, Copy)]
struct DownloadBanner {
    owner: HWND,
    hwnd: HWND,
    warning: Warning,
}

#[derive(Clone, Copy)]
struct NavigationBanner {
    owner: HWND,
    hwnd: HWND,
    reason: NavigationBlock,
}

thread_local! {
    // A stronger warning can replace the open banner. The retained state is
    // limited to one banner and contains no download metadata.
    static DOWNLOAD_BANNER: Cell<Option<DownloadBanner>> = const { Cell::new(None) };
    static NAVIGATION_BANNER: Cell<Option<NavigationBanner>> = const { Cell::new(None) };
}

pub(super) fn download_warning(owner: HWND, warning: Warning) -> bool {
    let current = DOWNLOAD_BANNER.get();
    if current.is_some_and(|banner| !warning.takes_precedence_over(banner.warning)) {
        return false;
    }
    let Some(hwnd) = show_banner(
        owner,
        w!("Astra download protection"),
        "Astra",
        "Download protection",
        warning.message(),
        None,
    ) else {
        return false;
    };
    DOWNLOAD_BANNER.set(Some(DownloadBanner {
        owner,
        hwnd,
        warning,
    }));
    if let Some(previous) = current {
        unsafe { DestroyWindow(previous.hwnd) };
    }
    if let Some(navigation) = NAVIGATION_BANNER
        .get()
        .filter(|banner| banner.owner == owner)
    {
        unsafe { DestroyWindow(navigation.hwnd) };
    }
    true
}

pub(super) fn navigation_block(owner: HWND, reason: NavigationBlock) -> bool {
    // Coalesce repeated page requests. Download protection takes precedence.
    let current = NAVIGATION_BANNER.get();
    if current
        .is_some_and(|banner| banner.owner != owner || !reason.takes_precedence_over(banner.reason))
        || DOWNLOAD_BANNER
            .get()
            .is_some_and(|banner| banner.owner == owner)
    {
        return false;
    }
    let body = match reason {
        NavigationBlock::UnsafeDestination => {
            "Tab navigation requires a valid HTTP or HTTPS address."
        }
        NavigationBlock::ForceServo => "Open the public address in the address bar to use Servo.",
        NavigationBlock::ExternalApp => "You can continue browsing in this tab.",
    };
    let Some(hwnd) = show_banner(
        owner,
        w!("Astra navigation protection"),
        "Astra",
        reason.message(),
        body,
        None,
    ) else {
        return false;
    };
    NAVIGATION_BANNER.set(Some(NavigationBanner {
        owner,
        hwnd,
        reason,
    }));
    if let Some(previous) = current {
        unsafe { DestroyWindow(previous.hwnd) };
    }
    true
}

pub(super) fn site_foreground(owner: HWND) -> bool {
    unsafe {
        GetForegroundWindow() == owner
            && IsWindowVisible(owner) != 0
            && IsIconic(owner) == 0
            && IsWindowEnabled(owner) != 0
    }
}

pub(super) fn site_banner_available(owner: HWND) -> bool {
    site_foreground(owner)
        && !DOWNLOAD_BANNER.get().is_some_and(|b| b.owner == owner)
        && !NAVIGATION_BANNER.get().is_some_and(|b| b.owner == owner)
}

/// Request attention without restoring the owner or exposing site text.
pub(super) fn request_site_attention(owner: HWND) -> bool {
    unsafe {
        if IsWindowVisible(owner) != 0
            && IsWindowEnabled(owner) != 0
            && (IsIconic(owner) != 0 || GetForegroundWindow() != owner)
        {
            FlashWindowEx(&FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd: owner,
                dwFlags: FLASHW_TRAY,
                uCount: 3,
                dwTimeout: 0,
            });
            return true;
        }
    }
    false
}

/// Shows a site notification aligned to the owning browser window on its UI thread.
/// On successful creation, `finish` runs once when the banner is destroyed.
pub(super) fn show(
    owner: HWND,
    origin: &str,
    title: &str,
    body: &str,
    finish: Box<dyn FnOnce(bool)>,
) -> Option<HWND> {
    if !site_banner_available(owner) {
        return None;
    }
    show_banner(
        owner,
        w!("Astra site notification"),
        origin,
        title,
        body,
        Some(finish),
    )
}

fn show_banner(
    owner: HWND,
    caption: PCWSTR,
    origin: &str,
    title: &str,
    body: &str,
    finish: Option<Box<dyn FnOnce(bool)>>,
) -> Option<HWND> {
    unsafe {
        if GetWindowThreadProcessId(owner, null_mut()) != GetCurrentThreadId() {
            return None;
        }
        let dpi = GetDpiForWindow(owner).max(96);
        let area = owner_area(owner)?;
        let margin = scale(12, dpi);
        let width = scale(380, dpi).min(area.right - area.left - 2 * margin);
        let height = scale(156, dpi);
        let (x, y) = anchor(area, width, height, dpi)?;
        if width < scale(190, dpi) {
            return None;
        }

        let instance = GetModuleHandleW(null());
        register_class(instance)?;
        let mut state = Some(Box::new(Banner {
            owner,
            dpi,
            normal_font: font(9, 400, dpi),
            title_font: font(11, 600, dpi),
            finish: None,
            opened: false,
        }));
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("AstraSiteNotification"),
            caption,
            WS_POPUP | WS_BORDER | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            owner,
            null_mut(),
            instance,
            (&mut state as *mut Option<Box<Banner>>).cast(),
        );
        if hwnd.is_null() {
            return None;
        }

        if !populate(hwnd, dpi, origin, title, body, finish.is_some())
            || SetTimer(hwnd, EXPIRE, 8_000, None) == 0
            || SetTimer(hwnd, REPOSITION, 125, None) == 0
        {
            DestroyWindow(hwnd);
            return None;
        }
        motion::apply_popup_preference(hwnd);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let banner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Banner;
        banner.as_mut()?.finish = finish;
        Some(hwnd)
    }
}

unsafe fn register_class(instance: HINSTANCE) -> Option<()> {
    static CLASS: OnceLock<u16> = OnceLock::new();
    let atom = CLASS.get_or_init(|| {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as _,
            lpszClassName: w!("AstraSiteNotification"),
            ..Default::default()
        })
    });
    (*atom != 0).then_some(())
}

unsafe fn owner_area(owner: HWND) -> Option<RECT> {
    if IsWindowVisible(owner) == 0 || IsIconic(owner) != 0 {
        return None;
    }
    let mut client = RECT::default();
    let mut point = POINT::default();
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetClientRect(owner, &mut client) == 0
        || ClientToScreen(owner, &mut point) == 0
        || GetMonitorInfoW(
            MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        ) == 0
    {
        return None;
    }
    let work = monitor.rcWork;
    Some(RECT {
        left: point.x.max(work.left),
        top: point.y.max(work.top),
        right: (point.x + client.right).min(work.right),
        bottom: (point.y + client.bottom).min(work.bottom),
    })
}

fn anchor(area: RECT, width: i32, height: i32, dpi: u32) -> Option<(i32, i32)> {
    let margin = scale(12, dpi);
    let x = area.right - width - margin;
    let y = area.bottom - height - margin;
    (x >= area.left + margin && y >= area.top + margin).then_some((x, y))
}

fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

unsafe fn font(points: i32, weight: i32, dpi: u32) -> HFONT {
    let height = -((points * dpi as i32 + 36) / 72);
    CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        1,
        0,
        0,
        windows_sys::Win32::Graphics::Gdi::ANTIALIASED_QUALITY.into(),
        0,
        w!("Segoe UI"),
    )
}

fn plain(text: &str, multiline: bool) -> Vec<u16> {
    let mut plain = String::with_capacity(text.len());
    for ch in text.replace("\r\n", "\n").chars() {
        match ch {
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{206f}' => {}
            '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}' if multiline => {
                plain.push_str("\r\n")
            }
            '\u{2028}' | '\u{2029}' => plain.push(' '),
            ch if ch.is_control() => plain.push(' '),
            ch => plain.push(ch),
        }
    }
    plain.encode_utf16().chain([0]).collect()
}

unsafe fn populate(
    hwnd: HWND,
    dpi: u32,
    origin: &str,
    title: &str,
    body: &str,
    can_open: bool,
) -> bool {
    let banner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Banner;
    let Some(banner) = banner.as_ref() else {
        return false;
    };
    let normal_font = banner.normal_font;
    let title_font = banner.title_font;
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client) == 0 {
        return false;
    }

    let pad = scale(12, dpi);
    let content_width = client.right - 2 * pad;
    let button_width = scale(74, dpi);
    let dismiss_x = client.right - pad - button_width;
    let open_x = dismiss_x - scale(8, dpi) - button_width;
    let static_text = |id, text, top, height, style, font| {
        child(
            hwnd,
            w!("STATIC"),
            text,
            id,
            SS_NOPREFIX | style,
            [pad, scale(top, dpi), content_width, scale(height, dpi)],
            font,
        )
    };
    let button = |id, text, left| {
        child(
            hwnd,
            w!("BUTTON"),
            text,
            id,
            WS_TABSTOP,
            [left, scale(119, dpi), button_width, scale(24, dpi)],
            normal_font,
        )
    };
    static_text(
        ORIGIN,
        plain(origin, false).as_ptr(),
        11,
        18,
        SS_ENDELLIPSIS,
        normal_font,
    ) && static_text(
        TITLE,
        plain(title, false).as_ptr(),
        31,
        22,
        SS_ENDELLIPSIS,
        title_font,
    ) && static_text(
        BODY,
        plain(body, true).as_ptr(),
        58,
        55,
        SS_EDITCONTROL,
        normal_font,
    ) && (!can_open || button(OPEN, w!("Open"), open_x))
        && button(DISMISS, w!("Dismiss"), dismiss_x)
}

unsafe fn child(
    owner: HWND,
    class: *const u16,
    text: *const u16,
    id: u16,
    style: u32,
    bounds: [i32; 4],
    font: HFONT,
) -> bool {
    let [x, y, width, height] = bounds;
    let hwnd = CreateWindowExW(
        0,
        class,
        text,
        WS_CHILD | WS_VISIBLE | style,
        x,
        y,
        width,
        height,
        owner,
        id as usize as _,
        GetModuleHandleW(null()),
        null(),
    );
    if hwnd.is_null() {
        return false;
    }
    if !font.is_null() {
        SendMessageW(hwnd, WM_SETFONT, font as usize, 0);
    }
    true
}

unsafe fn reposition(hwnd: HWND, owner: HWND, dpi: u32) -> Option<()> {
    let mut position = RECT::default();
    if GetWindowRect(hwnd, &mut position) == 0 {
        return None;
    }
    let (x, y) = anchor(
        owner_area(owner)?,
        position.right - position.left,
        position.bottom - position.top,
        dpi,
    )?;
    if x != position.left || y != position.top {
        SetWindowPos(
            hwnd,
            null_mut(),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    Some(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_NCCREATE => {
            // Let Windows initialize the window text for assistive technology.
            if DefWindowProcW(hwnd, message, wp, lp) == 0 {
                return 0;
            }
            let create = &*(lp as *const CREATESTRUCTW);
            let transfer = &mut *(create.lpCreateParams as *mut Option<Box<Banner>>);
            let Some(banner) = transfer.take() else {
                return 0;
            };
            let banner = Box::into_raw(banner);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, banner as isize);
            if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != banner as isize {
                drop(Box::from_raw(banner));
                return 0;
            }
            1
        }
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            motion::apply_popup_preference(hwnd);
            DefWindowProcW(hwnd, message, wp, lp)
        }
        WM_COMMAND if (wp >> 16) as u32 == BN_CLICKED => {
            let id = wp as u16;
            if !matches!(id, OPEN | DISMISS) {
                return DefWindowProcW(hwnd, message, wp, lp);
            }
            let button = GetDlgItem(hwnd, i32::from(id));
            if button.is_null() || lp != button as LPARAM {
                return DefWindowProcW(hwnd, message, wp, lp);
            }
            let banner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Banner;
            if let Some(banner) = banner.as_mut() {
                banner.opened = id == OPEN;
            }
            DestroyWindow(hwnd);
            0
        }
        WM_TIMER if wp == REPOSITION => {
            let banner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Banner;
            if let Some(banner) = banner.as_ref() {
                let (owner, dpi) = (banner.owner, banner.dpi);
                if (banner.finish.is_some() && !site_foreground(owner))
                    || reposition(hwnd, owner, dpi).is_none()
                {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_CLOSE | WM_DPICHANGED => {
            DestroyWindow(hwnd);
            0
        }
        WM_TIMER if wp == EXPIRE => {
            DestroyWindow(hwnd);
            0
        }
        WM_NCDESTROY => {
            if DOWNLOAD_BANNER
                .get()
                .is_some_and(|banner| banner.hwnd == hwnd)
            {
                DOWNLOAD_BANNER.set(None);
            }
            if NAVIGATION_BANNER
                .get()
                .is_some_and(|banner| banner.hwnd == hwnd)
            {
                NAVIGATION_BANNER.set(None);
            }
            KillTimer(hwnd, EXPIRE);
            KillTimer(hwnd, REPOSITION);
            let data = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Banner;
            let result = DefWindowProcW(hwnd, message, wp, lp);
            if !data.is_null() {
                let mut banner = Box::from_raw(data);
                let opened = banner.opened;
                let finish = banner.finish.take();
                drop(banner);
                if let Some(finish) = finish {
                    let _ = catch_unwind(AssertUnwindSafe(|| finish(opened)));
                }
            }
            result
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}
