use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Downloads, SHGetKnownFolderIDList, SHOpenFolderAndSelectItems, KF_FLAG_DEFAULT,
};

use super::TITLE;

use std::{
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};
use ui::dialog::DownloadAction;
use windows_sys::Win32::Foundation::HWND;

pub(super) fn show(hwnd: HWND, private: bool, pending: bool, failed: bool) -> Result<bool, String> {
    let message = if pending {
        "Open the download's source tab to check its progress and available actions."
    } else if failed {
        "Downloads couldn't open. Try again from a web tab."
    } else {
        "When you download files from the web, they'll show up here."
    };
    let Some(mut action) = ui::dialog::download_panel(hwnd, message, private) else {
        if private {
            ui::dialog::info(hwnd, TITLE, message);
        } else if ui::dialog::choose_with_description(
            hwnd,
            TITLE,
            message,
            &["Open Downloads folder".into()],
        ) == Some(0)
            && !open_windows_downloads()
        {
            return Err("Windows could not open the Downloads folder.".into());
        }
        return Ok(false);
    };
    if private {
        return Ok(false);
    }
    if matches!(action, DownloadAction::More) {
        let Some(r) = crate::frame::action_anchor(hwnd, model::Action::Downloads) else {
            return Ok(false);
        };
        let mut pt = windows_sys::Win32::Foundation::POINT {
            x: r.right,
            y: r.bottom,
        };
        unsafe {
            windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
        }
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } as i32;
        action = match ui::menu::choose(
            hwnd,
            pt.x - 238 * dpi / 96,
            pt.y + 8 * dpi / 96,
            &[
                "Open Downloads folder".into(),
                "Search Downloads folder".into(),
                "Download settings".into(),
            ],
        ) {
            Some(0) => DownloadAction::Folder,
            Some(1) => DownloadAction::Search,
            Some(2) => return Ok(true),
            _ => return Ok(false),
        };
    }
    match action {
        DownloadAction::Folder if !open_windows_downloads() => {
            return Err("Windows could not open the Downloads folder.".into())
        }
        DownloadAction::Search => search_folder(hwnd)?,
        _ => {}
    }
    Ok(false)
}

// Let Explorer search the actual known folder without enumerating it on startup.
// Reveal the selected file in Explorer, never execute it.
fn search_folder(hwnd: HWND) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, SHGetKnownFolderPath};
    let mut dir = null_mut();
    let result = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_Downloads,
            KF_FLAG_DEFAULT as u32,
            null_mut(),
            &mut dir,
        )
    };
    if result < 0 || dir.is_null() {
        return Err("Windows could not locate Downloads.".into());
    }
    let path = unsafe { windows::core::PWSTR::from_raw(dir).as_wide().to_vec() };
    unsafe { CoTaskMemFree(dir.cast()) };
    let Some(file) = ui::dialog::find_file(hwnd, "Search Downloads and show in folder", &path)
    else {
        return Ok(());
    };
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let id = ILCreateFromPathW(wide.as_ptr());
        if !id.is_null() {
            let result = SHOpenFolderAndSelectItems(id, 0, null(), 0);
            CoTaskMemFree(id.cast());
            if result >= 0 {
                return Ok(());
            }
        }
    }
    Err("Windows could not show the selected file.".into())
}

pub(crate) fn open_windows_downloads() -> bool {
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
