//! Native shells for extension pages opened from Astra's extension controls.

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use engine::extensions::{self, PageKind, Pages, Panel};
use ui::theme::Theme;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT,
    DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DEFAULT, DWMWCP_ROUNDSMALL,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DeleteObject, FillRect, GetMonitorInfoW, GetStockObject,
    GetSysColorBrush, InvalidateRect, MonitorFromWindow, SetBkColor, SetTextColor, COLOR_WINDOW,
    DEFAULT_GUI_FONT, HBRUSH, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetFocus, SetFocus, VK_ESCAPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("AstraExtensionPanel");
const STARTUP_TIMER: usize = 1;
const STARTUP_TIMEOUT_MS: u32 = 20_000;
const STARTUP_COMPLETE: u32 = WM_APP + 75;
const KEEP_ORDER: u32 = SWP_NOACTIVATE | SWP_NOZORDER;
const SS_NOPREFIX: u32 = 0x0080;

thread_local! {
    static WINDOWS: RefCell<Vec<Weak<Window>>> = const { RefCell::new(Vec::new()) };
}

enum Content {
    Loading,
    Ready(Rc<Panel>),
    Failed,
    Closed,
}

struct Window {
    owner: HWND,
    id: String,
    kind: PageKind,
    hwnd: Cell<HWND>,
    host: Cell<HWND>,
    status: Cell<HWND>,
    font: Cell<HFONT>,
    theme: Cell<Theme>,
    background: Cell<HBRUSH>,
    content: RefCell<Content>,
    completion: RefCell<Option<Result<Panel, String>>>,
    // The native start page borrows a temporary profile controller. Keep it
    // through the enabled-state query and creation of the panel's own controller.
    startup_owner: RefCell<Option<super::Post>>,
}

pub(super) fn open(
    owner: HWND,
    core: &ICoreWebView2,
    item: &extensions::Item,
    pages: &Pages,
    kind: PageKind,
    startup_owner: super::Post,
) -> Result<(), String> {
    unsafe {
        if owner.is_null() || GetWindowThreadProcessId(owner, null_mut()) != GetCurrentThreadId() {
            return Err("The browser window has closed.".into());
        }
    }
    if !item.enabled || item.is_runtime_component() || pages.extension_url(&item.id, kind).is_none()
    {
        return Err("This extension page is unavailable.".into());
    }
    let existing = WINDOWS.with(|windows| {
        windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|window| {
                window.owner == owner
                    && window.id == item.id
                    && window.kind == kind
                    && !window.hwnd.get().is_null()
            })
    });
    if let Some(window) = existing {
        let failed = matches!(*window.content.borrow(), Content::Failed);
        if !failed {
            window.activate();
            return Ok(());
        }
        window.close();
    }

    let [x, y, width, height] = initial_bounds(owner, kind)?;
    let prefix = match kind {
        PageKind::Options => "Extension settings",
        PageKind::Popup => "Extension action",
    };
    let name = super::extension_name(item);
    // Directional isolation keeps an extension name between the trusted labels.
    let title = wide(&format!("{prefix} · \u{2068}{name}\u{2069} · Astra"));
    let theme = panel_theme(owner);
    let state = Rc::new(Window {
        owner,
        id: item.id.clone(),
        kind,
        hwnd: Cell::new(null_mut()),
        host: Cell::new(null_mut()),
        status: Cell::new(null_mut()),
        font: Cell::new(null_mut()),
        theme: Cell::new(theme),
        background: Cell::new(unsafe { CreateSolidBrush(theme.surface) }),
        content: RefCell::new(Content::Loading),
        completion: RefCell::new(None),
        startup_owner: RefCell::new(Some(startup_owner)),
    });

    unsafe {
        let instance = GetModuleHandleW(null());
        if !register(instance) {
            return Err("Could not register Astra's extension window.".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            owner,
            null_mut(),
            instance,
            std::ptr::from_ref(&state).cast(),
        );
        if hwnd.is_null() {
            return Err("Could not create Astra's extension window.".into());
        }
        if !state.initialize(instance) {
            state.close();
            return Err("Could not initialize Astra's extension window.".into());
        }
    }
    WINDOWS.with(|windows| windows.borrow_mut().push(Rc::downgrade(&state)));
    state.activate();

    let host = state.host.get();
    if !host.is_null() {
        let close = Rc::downgrade(&state);
        let completed = Rc::downgrade(&state);
        extensions::open_panel(
            core,
            host as isize,
            item,
            pages,
            kind,
            move || {
                if let Some(window) = close.upgrade() {
                    let hwnd = window.hwnd.get();
                    if !hwnd.is_null() {
                        // WebView2 delivers the accelerator before the renderer resumes.
                        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                    }
                }
            },
            move |result| {
                if let Some(window) = completed.upgrade() {
                    window.queue_completion(result);
                }
            },
        );
    }
    Ok(())
}

pub(super) fn close_for(id: &str) {
    let matches = WINDOWS.with(|windows| {
        windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|window| window.id == id)
            .collect::<Vec<_>>()
    });
    for window in matches {
        window.close();
    }
}

impl Window {
    unsafe fn initialize(&self, instance: HINSTANCE) -> bool {
        let hwnd = self.hwnd.get();
        let create_child = |title, style| {
            CreateWindowExW(
                0,
                w!("STATIC"),
                title,
                WS_CHILD | WS_CLIPSIBLINGS | style,
                0,
                0,
                0,
                0,
                hwnd,
                null_mut(),
                instance,
                null(),
            )
        };
        // Destroying this dedicated child cancels an outstanding WebView2 host.
        self.host.set(create_child(null(), WS_CLIPCHILDREN));
        self.status.set(create_child(
            w!("Loading extension page…"),
            WS_VISIBLE | SS_NOPREFIX,
        ));
        if self.host.get().is_null()
            || self.status.get().is_null()
            || SetTimer(hwnd, STARTUP_TIMER, STARTUP_TIMEOUT_MS, None) == 0
        {
            return false;
        }
        self.apply_frame();
        self.update_font();
        self.resize();
        true
    }

    fn activate(&self) {
        let hwnd = self.hwnd.get();
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            if self.hwnd.get() == hwnd {
                SetForegroundWindow(hwnd);
            }
        }
    }

    fn close(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            unsafe { DestroyWindow(hwnd) };
        }
    }

    fn panel(&self) -> Option<Rc<Panel>> {
        match &*self.content.borrow() {
            Content::Ready(panel) => Some(Rc::clone(panel)),
            _ => None,
        }
    }

    fn queue_completion(&self, result: Result<Panel, String>) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() || !matches!(*self.content.borrow(), Content::Loading) {
            return;
        }
        // Apply UI changes after returning from the WebView2 COM callback.
        self.completion.replace(Some(result));
        if unsafe { PostMessageW(hwnd, STARTUP_COMPLETE, 0, 0) } == 0 {
            self.completion.replace(None);
        }
    }

    unsafe fn finish(&self) {
        let hwnd = self.hwnd.get();
        let Some(result) = self.completion.replace(None) else {
            return;
        };
        KillTimer(hwnd, STARTUP_TIMER);
        match result {
            Ok(panel) => {
                self.content.replace(Content::Ready(Rc::new(panel)));
                self.startup_owner.take();
                self.resize();
                if self.panel().is_some() {
                    ShowWindow(self.status.get(), SW_HIDE);
                    ShowWindow(self.host.get(), SW_SHOWNA);
                    if GetActiveWindow() == hwnd && GetFocus() == hwnd {
                        self.focus();
                    }
                }
            }
            Err(error) => self.fail(&error),
        }
    }

    unsafe fn fail(&self, reason: &str) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        KillTimer(hwnd, STARTUP_TIMER);
        let host = self.host.replace(null_mut());
        self.content.replace(Content::Failed);
        self.completion.replace(None);
        self.startup_owner.take();
        if !host.is_null() && self.hwnd.get() == hwnd {
            DestroyWindow(host);
        }
        if self.hwnd.get() == hwnd {
            let status = self.status.get();
            let detail = super::display(reason).chars().take(360).collect::<String>();
            let text = wide(&format!(
                "Could not open this extension page.\r\n\r\n{detail}"
            ));
            SetWindowTextW(status, text.as_ptr());
            ShowWindow(status, SW_SHOWNA);
            if GetActiveWindow() == hwnd {
                SetFocus(hwnd);
            }
        }
    }

    unsafe fn update_font(&self) {
        let status = self.status.get();
        if status.is_null() {
            return;
        }
        let metrics_size = size_of::<NONCLIENTMETRICSW>() as u32;
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: metrics_size,
            ..Default::default()
        };
        let font = if SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            metrics_size,
            std::ptr::from_mut(&mut metrics).cast(),
            0,
            dpi(self.hwnd.get()),
        ) != 0
        {
            if !self.theme.get().high {
                let face = wide("Segoe UI");
                metrics.lfMessageFont.lfFaceName.fill(0);
                metrics.lfMessageFont.lfFaceName[..face.len()].copy_from_slice(&face);
                metrics.lfMessageFont.lfHeight = -metrics
                    .lfMessageFont
                    .lfHeight
                    .saturating_abs()
                    .max(pixels(14, dpi(self.hwnd.get())));
            }
            CreateFontIndirectW(&metrics.lfMessageFont)
        } else {
            null_mut()
        };
        let display_font = if font.is_null() {
            GetStockObject(DEFAULT_GUI_FONT)
        } else {
            font
        };
        let old = self.font.replace(font);
        SendMessageW(status, WM_SETFONT, display_font as WPARAM, 1);
        if !old.is_null() {
            DeleteObject(old);
        }
    }

    fn background(&self) -> HBRUSH {
        let brush = self.background.get();
        if brush.is_null() {
            unsafe { GetSysColorBrush(COLOR_WINDOW) }
        } else {
            brush
        }
    }

    unsafe fn apply_frame(&self) {
        let hwnd = self.hwnd.get();
        let theme = self.theme.get();
        let dark = i32::from(theme.dark && !theme.high);
        let corners = if theme.high {
            DWMWCP_DEFAULT
        } else {
            DWMWCP_ROUNDSMALL
        };
        let frame_color = |color| {
            if theme.high {
                DWMWA_COLOR_DEFAULT
            } else {
                color
            }
        };
        for (attribute, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32),
            (DWMWA_WINDOW_CORNER_PREFERENCE, corners as u32),
            (DWMWA_CAPTION_COLOR, frame_color(theme.tray)),
            (DWMWA_TEXT_COLOR, frame_color(theme.text)),
            (DWMWA_BORDER_COLOR, frame_color(theme.edge)),
        ] {
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                std::ptr::from_ref(&value).cast(),
                size_of::<u32>() as u32,
            );
        }
    }

    unsafe fn update_theme(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let theme = panel_theme(self.owner);
        let old = self.theme.replace(theme);
        if theme == old {
            return;
        }
        if theme.surface != old.surface {
            let brush = self.background.replace(CreateSolidBrush(theme.surface));
            if !brush.is_null() {
                DeleteObject(brush);
            }
        }
        self.apply_frame();
        if self.hwnd.get() == hwnd {
            if theme.high != old.high {
                self.update_font();
            }
            InvalidateRect(hwnd, null(), 1);
            let status = self.status.get();
            if !status.is_null() {
                InvalidateRect(status, null(), 1);
            }
        }
    }

    unsafe fn resize(&self) {
        let hwnd = self.hwnd.get();
        let mut client = RECT::default();
        if hwnd.is_null() || GetClientRect(hwnd, &mut client) == 0 {
            return;
        }
        let width = client.right;
        let height = client.bottom;
        let status = self.status.get();
        if !status.is_null() {
            let margin = pixels(16, dpi(hwnd));
            SetWindowPos(
                status,
                null_mut(),
                margin,
                margin,
                (width - 2 * margin).max(0),
                (height - 2 * margin).max(0),
                KEEP_ORDER,
            );
        }
        let host = self.host.get();
        if !host.is_null() {
            if SetWindowPos(host, null_mut(), 0, 0, width, height, KEEP_ORDER) == 0 {
                self.fail("Windows could not resize the extension page.");
            } else if let Some(panel) = self.panel() {
                if let Err(error) = panel.resize(width, height) {
                    self.fail(&format!(
                        "WebView2 could not resize the extension page. {error}"
                    ));
                }
            }
        }
    }

    fn focus(&self) {
        if let Some(panel) = self.panel() {
            panel.focus();
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let font = self.font.get();
        if !font.is_null() {
            unsafe { DeleteObject(font) };
        }
        let background = self.background.get();
        if !background.is_null() {
            unsafe { DeleteObject(background) };
        }
    }
}

unsafe fn register(instance: HINSTANCE) -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: CLASS,
            ..Default::default()
        }) != 0
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        if DefWindowProcW(hwnd, message, wp, lp) == 0 {
            return 0;
        }
        let create = &*(lp as *const CREATESTRUCTW);
        let state = &*create.lpCreateParams.cast::<Rc<Window>>();
        let data = Rc::into_raw(Rc::clone(state));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != data as isize {
            drop(Rc::from_raw(data));
            return 0;
        }
        state.hwnd.set(hwnd);
        return 1;
    }
    if message == WM_GETMINMAXINFO && lp != 0 {
        let info = &mut *(lp as *mut MINMAXINFO);
        let dpi = dpi(hwnd);
        let mut width = pixels(320, dpi);
        let mut height = pixels(240, dpi);
        if let Some(work) = work_area(hwnd) {
            width = width.min((work.right - work.left).max(1));
            height = height.min((work.bottom - work.top).max(1));
        }
        info.ptMinTrackSize.x = width;
        info.ptMinTrackSize.y = height;
        return 0;
    }
    if message == WM_NCDESTROY {
        let data = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const Window;
        if !data.is_null() {
            let state = Rc::from_raw(data);
            state.hwnd.set(null_mut());
            WINDOWS.with(|windows| {
                windows
                    .borrow_mut()
                    .retain(|window| window.as_ptr() != data)
            });
        }
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window;
    if data.is_null() {
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    // Native and COM calls can reenter the procedure and close the HWND.
    Rc::increment_strong_count(data);
    let state = Rc::from_raw(data);
    match message {
        WM_CLOSE => state.close(),
        WM_KEYDOWN if wp == WPARAM::from(VK_ESCAPE) => state.close(),
        WM_ERASEBKGND => {
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client) != 0 {
                FillRect(wp as HDC, &client, state.background());
            }
            return 1;
        }
        WM_CTLCOLORSTATIC => {
            let dc = wp as HDC;
            let theme = state.theme.get();
            SetTextColor(dc, theme.text);
            SetBkColor(dc, theme.surface);
            return state.background() as LRESULT;
        }
        WM_ACTIVATE | WM_THEMECHANGED | WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
            state.update_theme();
            return DefWindowProcW(hwnd, message, wp, lp);
        }
        WM_DESTROY => {
            state.hwnd.set(null_mut());
            state.host.set(null_mut());
            state.status.set(null_mut());
            KillTimer(hwnd, STARTUP_TIMER);
            state.content.replace(Content::Closed);
            state.completion.replace(None);
        }
        WM_TIMER if wp == STARTUP_TIMER => {
            if matches!(*state.content.borrow(), Content::Loading) {
                state.fail("WebView2 did not open the extension page in time.");
            }
        }
        STARTUP_COMPLETE => state.finish(),
        WM_SIZE => state.resize(),
        WM_MOVE => {
            if let Some(panel) = state.panel() {
                panel.owner_moved();
            }
        }
        WM_SETFOCUS => state.focus(),
        WM_DPICHANGED if lp != 0 => {
            let rect = &*(lp as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                KEEP_ORDER,
            );
            state.update_font();
        }
        _ => return DefWindowProcW(hwnd, message, wp, lp),
    }
    0
}

fn panel_theme(owner: HWND) -> Theme {
    let theme = Theme::for_window(owner);
    // The system contrast notification may reach this window before its owner
    // refreshes the registered browser palette.
    if theme.high || ui::high_contrast() {
        return Theme::for_window(null_mut());
    }
    theme
}

fn initial_bounds(owner: HWND, kind: PageKind) -> Result<[i32; 4], String> {
    let work = work_area(owner).ok_or("Could not locate the browser window's display.")?;
    let mut anchor = RECT::default();
    if unsafe { GetWindowRect(owner, &mut anchor) } == 0 {
        return Err("Could not locate the browser window.".into());
    }
    let dpi = dpi(owner);
    let preferred_width = match kind {
        PageKind::Options => 720,
        PageKind::Popup => 440,
    };
    let width = pixels(preferred_width, dpi).min(work.right - work.left);
    let height = pixels(560, dpi).min(work.bottom - work.top);
    let x = (anchor.left + (anchor.right - anchor.left - width) / 2)
        .clamp(work.left, work.right - width);
    let y = (anchor.top + (anchor.bottom - anchor.top - height) / 2)
        .clamp(work.top, work.bottom - height);
    Ok([x, y, width, height])
}

fn work_area(hwnd: HWND) -> Option<RECT> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetMonitorInfoW(monitor, &mut info) } != 0;
    let work = info.rcWork;
    (ok && work.right > work.left && work.bottom > work.top).then_some(work)
}

fn dpi(hwnd: HWND) -> u32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 96,
        dpi => dpi,
    }
}

fn pixels(dip: i32, dpi: u32) -> i32 {
    ((i64::from(dip) * i64::from(dpi) + 48) / 96) as i32
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
