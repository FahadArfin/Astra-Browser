use std::{
    cell::Cell,
    mem::size_of,
    ptr::{null, null_mut},
};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FW_SEMIBOLD, HFONT, OUT_DEFAULT_PRECIS,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Downloads, SHGetKnownFolderIDList, SHOpenFolderAndSelectItems, KF_FLAG_DEFAULT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::TITLE;

const BUTTON: u16 = 0x80;
const STATIC: u16 = 0x82;
const STATUS: u16 = 101;
const NOTE: u16 = 102;
const OPEN_FOLDER: i32 = 103;
const DWLP_USER: i32 = (2 * size_of::<isize>()) as i32;
const RESCALE_HEADING: u32 = WM_APP + 1;

pub(super) fn show(
    hwnd: HWND,
    private: bool,
    has_pending_activity: bool,
    panel_failed: bool,
) -> Result<(), String> {
    let status = if has_pending_activity {
        "Live download status unavailable"
    } else {
        "No active downloads in this window"
    };
    let note = if panel_failed {
        "The browser download panel couldn’t open."
    } else if private {
        "Open Downloads from a web tab to manage private downloads."
    } else {
        "Open Downloads from a web tab to see recent transfers."
    };

    let mut template = ui::dialog::Template::new(TITLE, 256, 82);
    template.add(STATIC, STATUS, 0, 0, [12, 10, 232, 15], status);
    template.add(STATIC, NOTE, 0, 0, [12, 29, 232, 19], note);
    if !private {
        template.add(
            BUTTON,
            OPEN_FOLDER as u16,
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            0,
            [83, 54, 103, 19],
            "&Open Downloads folder",
        );
    }
    template.add(
        BUTTON,
        IDCANCEL as u16,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        0,
        [192, 54, 52, 19],
        "Close",
    );

    let heading = HeadingFont(Cell::new(null_mut()));
    // SAFETY: show_custom is modal. The heading font stays available until the
    // dialog and its controls are destroyed.
    let result =
        unsafe { template.show_custom(hwnd, Some(dialog_proc), (&raw const heading) as LPARAM) };
    if result == -1 {
        return Err("Windows could not open the Downloads dialog.".into());
    }
    if result == OPEN_FOLDER as isize && !private && !open_windows_downloads() {
        return Err("Windows could not open the Downloads folder.".into());
    }
    Ok(())
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(hwnd, DWLP_USER, lp);
            if let Some(font) = (lp as *const HeadingFont).as_ref() {
                font.apply(hwnd);
            }
            ui::controls::install(hwnd);
            ui::controls::set_muted(GetDlgItem(hwnd, i32::from(NOTE)));
            SetFocus(GetDlgItem(hwnd, IDCANCEL));
            0
        }
        WM_DPICHANGED => {
            // Let the dialog manager update its controls before setting the heading font.
            PostMessageW(hwnd, RESCALE_HEADING, 0, 0);
            0
        }
        RESCALE_HEADING => {
            let font = GetWindowLongPtrW(hwnd, DWLP_USER) as *const HeadingFont;
            if let Some(font) = font.as_ref() {
                font.apply(hwnd);
            }
            1
        }
        WM_COMMAND if wp == OPEN_FOLDER as usize => {
            EndDialog(hwnd, OPEN_FOLDER as isize);
            1
        }
        WM_COMMAND if wp == IDCANCEL as usize => {
            EndDialog(hwnd, 0);
            1
        }
        WM_CLOSE => {
            EndDialog(hwnd, 0);
            1
        }
        _ => 0,
    }
}

struct HeadingFont(Cell<HFONT>);

impl HeadingFont {
    unsafe fn apply(&self, dialog: HWND) {
        let heading = GetDlgItem(dialog, i32::from(STATUS));
        let dpi = GetDpiForWindow(dialog).max(96);
        let height = ((16 * dpi + 48) / 96) as i32;
        let font = CreateFontW(
            -height,
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            OUT_DEFAULT_PRECIS.into(),
            CLIP_DEFAULT_PRECIS.into(),
            CLEARTYPE_QUALITY.into(),
            DEFAULT_PITCH.into(),
            windows_sys::w!("Segoe UI"),
        );
        if !font.is_null() {
            SendMessageW(heading, WM_SETFONT, font as WPARAM, 1);
            let old = self.0.replace(font);
            if !old.is_null() {
                DeleteObject(old);
            }
        }
    }
}

impl Drop for HeadingFont {
    fn drop(&mut self) {
        let font = self.0.get();
        if !font.is_null() {
            unsafe { DeleteObject(font) };
        }
    }
}

fn open_windows_downloads() -> bool {
    let mut folder = null_mut();
    // SAFETY: the shell supplies a COM-allocated item ID list for the current
    // user's known folder. Zero selected items opens the folder itself.
    unsafe {
        let status = SHGetKnownFolderIDList(
            &FOLDERID_Downloads,
            KF_FLAG_DEFAULT as u32,
            null_mut(),
            &mut folder,
        );
        let opened = status >= 0
            && !folder.is_null()
            && SHOpenFolderAndSelectItems(folder, 0, null(), 0) >= 0;
        CoTaskMemFree(folder.cast());
        opened
    }
}
