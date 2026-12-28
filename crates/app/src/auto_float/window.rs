use super::{queue, Msg};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows::core::HSTRING;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{GetStockObject, BLACK_BRUSH},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

const CLASS: windows_sys::core::PCWSTR = windows_sys::w!("AstraAutomaticVideoWindow");

pub(super) struct Window(HWND);

impl Window {
    pub(super) fn new(id: u64, owner: HWND, bounds: [i32; 4], title: &str) -> Option<Self> {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        let window_data = usize::try_from(id).ok()? as isize;
        unsafe {
            let instance = GetModuleHandleW(null());
            if !*REGISTERED.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    hInstance: instance,
                    lpszClassName: CLASS,
                    lpfnWndProc: Some(window_proc),
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    hbrBackground: GetStockObject(BLACK_BRUSH) as _,
                    ..Default::default()
                }) != 0
            }) {
                return None;
            }
            let title = HSTRING::from(title);
            let [x, y, width, height] = bounds;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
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
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, window_data);
            Some(Self(hwnd))
        }
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.0
    }

    pub(super) fn show(&self) {
        unsafe { ShowWindow(self.0, SW_SHOWNOACTIVATE) };
    }

    pub(super) fn client(&self) -> RECT {
        let mut rect = RECT::default();
        unsafe { GetClientRect(self.0, &mut rect) };
        rect
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let id = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize as u64;
    if id != 0 {
        match msg {
            // Pass the click through without taking focus from the browser.
            WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
            WM_CLOSE => {
                queue(Msg::Close(id));
                return 0;
            }
            // Refresh the controller's output context on display changes even
            // when this floating window keeps its position and bounds.
            WM_WINDOWPOSCHANGED | WM_DISPLAYCHANGE | WM_DWMCOMPOSITIONCHANGED => {
                queue(Msg::Resize(id));
            }
            WM_POWERBROADCAST if w as u32 == PBT_APMRESUMEAUTOMATIC => {
                queue(Msg::Resize(id));
                return 1;
            }
            WM_DPICHANGED => {
                let rect = &*(l as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, w, l)
}
