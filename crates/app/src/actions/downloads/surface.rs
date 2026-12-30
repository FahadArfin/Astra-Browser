use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Downloads, ILCreateFromPathW, SHGetKnownFolderIDList, SHOpenFolderAndSelectItems,
    KF_FLAG_DEFAULT,
};

use super::TITLE;

use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use ui::dialog::DownloadAction;
use windows_sys::Win32::Foundation::HWND;

pub(super) enum Outcome {
    Closed,
    Settings,
    Review,
}

pub(super) fn show(
    hwnd: HWND,
    private: bool,
    pending: bool,
    failed: bool,
    files: &[PathBuf],
) -> Result<Outcome, String> {
    let message = if pending {
        "Open the download's source tab to check its progress and available actions."
    } else if failed {
        "Downloads couldn't open. Try again from a web tab."
    } else {
        "When you download files from the web, they'll show up here."
    };
    let Some(mut action) = ui::dialog::download_panel(hwnd, message, private, files) else {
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
        return Ok(Outcome::Closed);
    };
    if private {
        return Ok(Outcome::Closed);
    }
    if matches!(action, DownloadAction::More) {
        let r = crate::frame::action_anchor(hwnd, model::Action::Downloads).unwrap_or_else(|| {
            let mut bounds = windows_sys::Win32::Foundation::RECT::default();
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut bounds)
            };
            bounds.bottom = bounds.top;
            bounds
        });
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
            Some(2) => return Ok(Outcome::Settings),
            _ => return Ok(Outcome::Closed),
        };
    }
    match action {
        DownloadAction::Folder if !open_windows_downloads() => {
            return Err("Windows could not open the Downloads folder.".into())
        }
        DownloadAction::Search => search_folder(hwnd)?,
        DownloadAction::Review => return Ok(Outcome::Review),
        DownloadAction::CopyPath(index) => {
            let file = present_file(files, index)?;
            if !crate::platform::copy_os(hwnd, file.as_os_str()) {
                return Err("The clipboard is unavailable.".into());
            }
        }
        DownloadAction::Reveal(index) if !reveal_file(present_file(files, index)?) => {
            return Err("Windows could not show the selected file.".into());
        }
        _ => {}
    }
    Ok(Outcome::Closed)
}

fn present_file(files: &[PathBuf], index: usize) -> Result<&Path, String> {
    files
        .get(index)
        .filter(|file| file.is_file())
        .map(PathBuf::as_path)
        .ok_or_else(|| "This downloaded file is no longer available at its original path.".into())
}

// Let Explorer search the actual known folder without enumerating it on startup.
// Reveal the selected file in Explorer, never execute it.
fn search_folder(hwnd: HWND) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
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
    if reveal_file(&file) {
        Ok(())
    } else {
        Err("Windows could not show the selected file.".into())
    }
}

pub(crate) fn reveal_file(file: &Path) -> bool {
    if !file.is_absolute() || !file.is_file() {
        return false;
    }
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let id = ILCreateFromPathW(wide.as_ptr());
        if id.is_null() {
            return false;
        }
        let result = SHOpenFolderAndSelectItems(id, 0, null(), 0);
        CoTaskMemFree(id.cast());
        result >= 0
    }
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
