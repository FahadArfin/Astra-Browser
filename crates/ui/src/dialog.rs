//! Modal Win32 dialogs shared by the browser's native windows.

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, MAX_PATH, RECT, SYSTEMTIME};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_ENABLESIZING, OFN_EXPLORER,
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Downloads, SHBrowseForFolderW, SHGetKnownFolderPath, SHGetPathFromIDListEx,
    BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, GPFIDL_DEFAULT,
    KF_FLAG_DEFAULT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

mod download_drag;
mod downloads;
mod flyout;
pub use downloads::{download_panel, DownloadAction};
mod modal;
mod reader;
mod recovery;
pub use reader::reader;
pub use recovery::restore_tabs;
mod picker;

pub use flyout::{finish, with_flyout, with_toolbar_panel};
pub use modal::{ask, ask_secret, confirm, info, report};
pub use picker::{
    choose, choose_with_description, choose_with_icons, choose_with_selection, pick,
    pick_with_selection, search_recently_closed, search_tabs, ChoiceIcon,
};

const PATH_CAPACITY: usize = 32_768;

pub fn open(hwnd: HWND, title: &str) -> Option<PathBuf> {
    file_dialog(hwnd, title, "All files (*.*)\0*.*\0\0", None, "", false)
}

const SYNC_SNAPSHOT_FILTER: &str = "Astra encrypted snapshots (*.age)\0*.age\0\0";

pub fn open_sync_snapshot(hwnd: HWND) -> Option<PathBuf> {
    file_dialog(
        hwnd,
        "Choose an Astra encrypted snapshot",
        SYNC_SNAPSHOT_FILTER,
        None,
        "",
        false,
    )
}

pub fn save_sync_snapshot(hwnd: HWND) -> Option<PathBuf> {
    let mut local = SYSTEMTIME::default();
    unsafe { GetLocalTime(&mut local) };
    let filename = format!(
        "Astra Sync {:04}-{:02}-{:02} {:02}{:02}{:02}.age",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
    );
    file_dialog(
        hwnd,
        "Save a new snapshot in your synced folder",
        SYNC_SNAPSHOT_FILTER,
        Some("age"),
        &filename,
        false,
    )
}

pub fn open_extension_zip(hwnd: HWND) -> Option<PathBuf> {
    let mut downloads = null_mut();
    let status = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_Downloads,
            KF_FLAG_DEFAULT as u32,
            null_mut(),
            &mut downloads,
        )
    };
    let folder = (status >= 0 && !downloads.is_null()).then(|| unsafe {
        let path = windows::core::PWSTR::from_raw(downloads);
        path.as_wide()
            .iter()
            .copied()
            .chain([0])
            .collect::<Vec<_>>()
    });
    unsafe { CoTaskMemFree(downloads.cast()) };
    file_dialog_in(
        hwnd,
        "Choose a local extension ZIP",
        "ZIP archives (*.zip)\0*.zip\0\0",
        None,
        "",
        false,
        folder.as_deref(),
    )
}

pub fn save_png(hwnd: HWND) -> Option<PathBuf> {
    file_dialog(
        hwnd,
        "Save screenshot",
        "PNG image (*.png)\0*.png\0\0",
        Some("png"),
        "screenshot.png",
        true,
    )
}

pub fn save_pdf(hwnd: HWND) -> Option<PathBuf> {
    file_dialog(
        hwnd,
        "Print to a new PDF file",
        "PDF document (*.pdf)\0*.pdf\0\0",
        Some("pdf"),
        "page.pdf",
        false,
    )
}

pub fn save_site_app_shortcut(hwnd: HWND, filename: &str) -> Option<PathBuf> {
    file_dialog(
        hwnd,
        "Save website app shortcut",
        "Windows shortcut (*.lnk)\0*.lnk\0\0",
        Some("lnk"),
        filename,
        false,
    )
}

fn file_dialog(
    hwnd: HWND,
    title: &str,
    filter: &str,
    extension: Option<&str>,
    initial: &str,
    overwrite_prompt: bool,
) -> Option<PathBuf> {
    file_dialog_in(
        hwnd,
        title,
        filter,
        extension,
        initial,
        overwrite_prompt,
        None,
    )
}

pub fn find_file(hwnd: HWND, title: &str, folder: &[u16]) -> Option<PathBuf> {
    let mut dir = folder.to_vec();
    dir.push(0);
    file_dialog_in(
        hwnd,
        title,
        "All files (*.*)\0*.*\0\0",
        None,
        "",
        false,
        Some(&dir),
    )
}

fn file_dialog_in(
    hwnd: HWND,
    title: &str,
    filter: &str,
    extension: Option<&str>,
    initial: &str,
    overwrite_prompt: bool,
    dir: Option<&[u16]>,
) -> Option<PathBuf> {
    let title = wide(title);
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let extension = extension.map(wide);
    let mut path = vec![0u16; PATH_CAPACITY];
    let initial = wide(initial);
    path[..initial.len()].copy_from_slice(&initial);

    let mut config = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: filter.as_ptr(),
        lpstrInitialDir: dir.map_or(null(), |s| s.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_ENABLESIZING
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | OFN_DONTADDTORECENT,
        ..Default::default()
    };

    let accepted = unsafe {
        if let Some(extension) = &extension {
            config.lpstrDefExt = extension.as_ptr();
            if overwrite_prompt {
                config.Flags |= OFN_OVERWRITEPROMPT;
            }
            GetSaveFileNameW(&mut config)
        } else {
            config.Flags |= OFN_FILEMUSTEXIST;
            GetOpenFileNameW(&mut config)
        }
    };
    (accepted != 0).then(|| path_from_wide(&path))
}

pub fn folder(hwnd: HWND) -> Option<PathBuf> {
    // A successful COM initialization, including S_FALSE, requires one matching release.
    let _apartment = Apartment::enter()?;
    let title = wide("Choose a folder");
    let mut display_name = [0u16; MAX_PATH as usize];
    let config = BROWSEINFOW {
        hwndOwner: hwnd,
        pszDisplayName: display_name.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX,
        ..Default::default()
    };

    let selected = unsafe { SHBrowseForFolderW(&config) };
    if selected.is_null() {
        return None;
    }
    let mut path = vec![0u16; PATH_CAPACITY];
    let converted = unsafe {
        let result = SHGetPathFromIDListEx(
            selected,
            path.as_mut_ptr(),
            path.len() as u32,
            GPFIDL_DEFAULT,
        );
        CoTaskMemFree(selected.cast());
        result
    };
    (converted != 0).then(|| path_from_wide(&path))
}

struct Apartment;

impl Apartment {
    fn enter() -> Option<Self> {
        let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        (result >= 0).then(|| Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .map(|unit| if unit == 0 { 0xfffd } else { unit })
        .chain([0])
        .collect()
}

fn path_from_wide(path: &[u16]) -> PathBuf {
    let end = path
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(path.len());
    PathBuf::from(OsString::from_wide(&path[..end]))
}

/// An in-memory Win32 template for a dialog using system controls.
pub struct Template {
    words: Vec<u16>,
    items: Vec<usize>,
    dropdown: Option<bool>,
}

impl Template {
    /// Creates a dialog sized in dialog units, centered over its owner.
    /// Use a compact headerless drop-down when launched from a tab strip.
    pub fn tab_dropdown(&mut self, save_on_click_away: bool) {
        self.dropdown = Some(save_on_click_away);
    }
    pub fn new(title: &str, width: u16, height: u16) -> Self {
        Self::with_point_size(title, width, height, 9)
    }

    /// Creates a centered dialog at the given Segoe UI point size.
    pub fn with_point_size(title: &str, width: u16, height: u16, point_size: u16) -> Self {
        let mut template = Self {
            words: Vec::new(),
            items: Vec::new(),
            dropdown: None,
        };
        template.dword(
            WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32,
        );
        template.dword(0);
        template.words.extend([0, 0, 0, width, height, 0, 0]);
        template.words.extend(wide(title));
        template.words.push(point_size);
        template.words.extend(wide("Segoe UI"));
        template
    }

    fn dword(&mut self, value: u32) {
        self.words.extend([value as u16, (value >> 16) as u16]);
    }

    fn align_item(&mut self) {
        if !self.words.len().is_multiple_of(2) {
            self.words.push(0);
        }
    }

    /// Adds a visible child control using its Win32 class ordinal and dialog-unit bounds.
    pub fn add(
        &mut self,
        class: u16,
        id: u16,
        style: u32,
        extended: u32,
        bounds: [u16; 4],
        text: &str,
    ) {
        self.align_item();
        self.items.push(self.words.len());
        self.words[4] += 1;
        self.dword(WS_CHILD | WS_VISIBLE | style);
        self.dword(extended);
        self.words.extend(bounds);
        self.words.extend([id, 0xffff, class]);
        self.words.extend(wide(text));
        self.words.push(0); // No control creation data.
    }

    /// Calls the supplied dialog procedure for the lifetime of a modal Win32 dialog.
    ///
    /// # Safety
    /// Any data referenced by `data` must satisfy the callback's validity and aliasing
    /// requirements until this call returns. The callback must not unwind across the ABI.
    pub unsafe fn show_custom(self, owner: HWND, callback: DLGPROC, data: LPARAM) -> isize {
        let aligned = self.aligned();
        // Per-monitor v2 lets the dialog manager update the template font and child layout.
        let _dpi_context = DialogDpiContext::enter();
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            aligned.as_ptr().cast(),
            owner,
            callback,
            data,
        )
    }

    /// Shows an owned flyout aligned with `anchor` in screen pixels. Use [`finish`]
    /// in the dialog procedure to return a value. Clicking away or pressing Escape returns 0.
    ///
    /// # Safety
    /// `owner` must belong to the calling UI thread. The callback and data must meet
    /// the requirements of [`Self::show_custom`].
    pub unsafe fn show_flyout(
        self,
        owner: HWND,
        anchor: RECT,
        callback: DLGPROC,
        data: LPARAM,
    ) -> isize {
        flyout::show(self, owner, flyout::standard(owner, anchor), callback, data)
    }

    /// Consumes the current [`with_flyout`] anchor for `owner`, if one was supplied.
    /// Uses the centered dialog and the same callback when invoked without an anchor.
    ///
    /// # Safety
    /// The caller must meet the requirements of [`Self::show_flyout`]. The callback
    /// must use [`finish`] both for anchored and centered invocation.
    pub unsafe fn show_flyout_if_anchored(
        self,
        owner: HWND,
        callback: DLGPROC,
        data: LPARAM,
    ) -> isize {
        match flyout::take_anchor(owner) {
            Some(anchor) => flyout::show(self, owner, anchor, callback, data),
            None => self.show_custom(owner, callback, data),
        }
    }

    fn aligned(mut self) -> Vec<u32> {
        self.align_item();
        // Use u32 storage to align the base as well as each item on DWORD boundaries.
        self.words
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u32::from(pair[0]) | (u32::from(pair[1]) << 16))
            .collect()
    }
}

struct DialogDpiContext(DPI_AWARENESS_CONTEXT);

impl DialogDpiContext {
    fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for DialogDpiContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}
