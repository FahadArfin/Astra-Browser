//! A single native website window with no browser session or tab strip.

use crate::{browser::set_bounds, profiles::Profile};
use engine::{Environment, Event, SendEvent, View};
use model::Action;
use std::{
    cell::RefCell,
    collections::VecDeque,
    mem::size_of,
    ptr::{null, null_mut},
    rc::Rc,
};
use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
use windows::core::{BOOL, HSTRING};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{GetStockObject, GetSysColorBrush, COLOR_WINDOW, DEFAULT_GUI_FONT},
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
};

const CLASS: *const u16 = w!("AstraWebsiteApp");
const ENGINE_EVENT: u32 = WM_APP + 1;
const RESIZE: u32 = WM_APP + 2;
const MENU_COMMAND: u32 = WM_APP + 3;
const CLOSE_REQUESTED: u32 = WM_APP + 4;
const BACK: usize = 1;
const RELOAD: usize = 2;

pub(crate) fn run(profile: &Profile, origin: &str) -> Result<(), String> {
    let folder = profile.site_app_engine(origin)?;
    let (window, label) = create_window(origin)?;
    let hwnd = window.0;
    let pending = Rc::new(RefCell::new(VecDeque::new()));
    let send: SendEvent = {
        let pending = Rc::downgrade(&pending);
        Rc::new(move |event| {
            if matches!(
                &event,
                Event::Ready(_)
                    | Event::Created(..)
                    | Event::Error(..)
                    | Event::Failed(_)
                    | Event::Source { .. }
                    | Event::Complete(..)
                    | Event::Status(..)
                    | Event::Action(..)
                    | Event::NavigationBlocked(..)
            ) {
                if let Some(pending) = pending.upgrade() {
                    pending.borrow_mut().push_back(event);
                    unsafe { PostMessageW(hwnd, ENGINE_EVENT, 0, 0) };
                }
            }
        })
    };
    // Keep the environment until the controller closes.
    let mut _environment = None::<Environment>;
    let mut view = None::<View>;
    let mut message = MSG::default();
    let mut status_set = false;
    let start_page = format!("{origin}/");
    layout(hwnd, label, None);
    unsafe { ShowWindow(hwnd, SW_SHOW) };
    engine::initialize(&folder, false, false, false, send.clone())
        .map_err(|error| format!("Could not start the Astra website app ({error})."))?;
    loop {
        match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
            -1 => return Err("The website app's Windows message loop failed.".into()),
            0 => return Ok(()),
            _ => {}
        }
        if message.hwnd == hwnd && message.message == ENGINE_EVENT {
            loop {
                let event = pending.borrow_mut().pop_front();
                let Some(event) = event else { break };
                match event {
                    Event::Ready(environment) => {
                        environment
                            .create_site_app(hwnd as isize, origin, send.clone())
                            .map_err(|error| {
                                format!("Could not create the website view ({error}).")
                            })?;
                        _environment = Some(environment);
                    }
                    Event::Created(_, new_view) => {
                        layout(hwnd, label, Some(&new_view));
                        new_view
                            .navigate_address(&start_page)
                            .map_err(|error| format!("Could not open the website ({error})."))?;
                        unsafe {
                            let _ = new_view
                                .controller
                                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                        }
                        view = Some(new_view);
                    }
                    Event::Error(_, error) => return Err(error),
                    Event::Failed(_) => return Err("The website app stopped unexpectedly.".into()),
                    Event::Source { url, .. } if !url.is_empty() && url != "about:blank" => {
                        if model::navigation::origin(&url) != origin {
                            return Err("The website app could not verify the page origin.".into());
                        }
                    }
                    Event::Complete(_, true) => {
                        set_label(label, origin);
                        status_set = false;
                    }
                    Event::Complete(_, false) if !status_set => {
                        set_label(label, "The page couldn't load. Try Reload.");
                    }
                    Event::Status(_, status) => {
                        set_label(label, &status);
                        status_set = true;
                    }
                    Event::NavigationBlocked(..) => {
                        set_label(label, "Astra blocked this navigation.");
                        status_set = true;
                    }
                    Event::Action(_, Action::CloseTab | Action::CloseWindow) => return Ok(()),
                    Event::Action(_, Action::Back) => navigate(view.as_ref(), BACK),
                    Event::Action(_, Action::Reload | Action::HardReload) => {
                        navigate(view.as_ref(), RELOAD);
                        status_set = false;
                    }
                    _ => {}
                }
            }
        } else if message.hwnd == hwnd && message.message == CLOSE_REQUESTED {
            return Ok(());
        } else if message.hwnd == hwnd && message.message == RESIZE {
            layout(hwnd, label, view.as_ref());
        } else if message.hwnd == hwnd && message.message == MENU_COMMAND {
            let command = message.wParam;
            navigate(view.as_ref(), command);
            status_set &= command != RELOAD;
        } else {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

fn navigate(view: Option<&View>, command: usize) {
    let Some(view) = view else { return };
    unsafe {
        if command == BACK {
            let mut can_go_back = BOOL::default();
            if view.core.CanGoBack(&mut can_go_back).is_ok() && can_go_back.as_bool() {
                let _ = view.core.GoBack();
            }
        } else if command == RELOAD {
            let _ = view.core.Reload();
        }
    }
}

fn create_window(origin: &str) -> Result<(Window, HWND), String> {
    let caption = HSTRING::from(format!("{origin} · Astra"));
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err("Could not register the Astra website app window.".into());
        }
        let menu = CreateMenu();
        if menu.is_null() {
            return Err("Could not create the website app menu.".into());
        }
        if AppendMenuW(menu, MF_STRING, BACK, w!("Go &back")) == 0
            || AppendMenuW(menu, MF_STRING, RELOAD, w!("&Reload")) == 0
        {
            DestroyMenu(menu);
            return Err("Could not add website app controls.".into());
        }
        let hwnd = CreateWindowExW(
            0,
            CLASS,
            caption.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1080,
            760,
            null_mut(),
            menu,
            instance,
            null(),
        );
        if hwnd.is_null() {
            DestroyMenu(menu);
            return Err("Could not create the Astra website app window.".into());
        }
        let window = Window(hwnd);
        let label = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("Opening website…"),
            WS_CHILD | WS_VISIBLE | 0x0080 | 0x0200, // SS_NOPREFIX | SS_CENTERIMAGE
            0,
            0,
            0,
            0,
            hwnd,
            null_mut(),
            instance,
            null(),
        );
        if label.is_null() {
            return Err("Could not create the website app origin label.".into());
        }
        SendMessageW(
            label,
            WM_SETFONT,
            GetStockObject(DEFAULT_GUI_FONT) as usize,
            1,
        );
        Ok((window, label))
    }
}

fn set_label(label: HWND, text: &str) {
    let text = HSTRING::from(text);
    unsafe { SetWindowTextW(label, text.as_ptr()) };
}

fn layout(hwnd: HWND, label: HWND, view: Option<&View>) {
    unsafe {
        let mut bounds = RECT::default();
        if GetClientRect(hwnd, &mut bounds) == 0 {
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let header = (28 * dpi / 96).min(bounds.bottom);
        let inset = (10 * dpi / 96).min(bounds.right);
        MoveWindow(label, inset, 0, bounds.right - inset, header, 1);
        if let Some(view) = view {
            set_bounds(&view.controller, [0, header, bounds.right, bounds.bottom]);
            let _ = view.controller.SetIsVisible(IsIconic(hwnd) == 0);
            let _ = view.controller.NotifyParentWindowPositionChanged();
        }
    }
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.0) != 0 {
                DestroyWindow(self.0);
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SIZE | WM_MOVE | WM_DPICHANGED => {
            PostMessageW(hwnd, RESIZE, 0, 0);
        }
        WM_COMMAND => {
            PostMessageW(hwnd, MENU_COMMAND, wparam & 0xffff, 0);
        }
        WM_CLOSE => {
            PostMessageW(hwnd, CLOSE_REQUESTED, 0, 0);
            return 0;
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => {}
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}
