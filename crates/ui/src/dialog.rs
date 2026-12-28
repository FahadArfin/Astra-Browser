//! Modal Win32 dialogs shared by the browser's native windows.

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null;

use windows_sys::Win32::Foundation::{HWND, LPARAM, MAX_PATH};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_ENABLESIZING, OFN_EXPLORER,
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListEx, BIF_EDITBOX, BIF_NEWDIALOGSTYLE,
    BIF_RETURNONLYFSDIRS, BROWSEINFOW, GPFIDL_DEFAULT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

mod modal;
mod picker;

pub use modal::{ask, confirm, info, report};
pub use picker::{
    choose, choose_with_description, choose_with_icons, choose_with_selection, pick,
    pick_with_selection, ChoiceIcon,
};

const PATH_CAPACITY: usize = 32_768;

pub fn open(hwnd: HWND, title: &str) -> Option<PathBuf> {
    file_dialog(hwnd, title, "All files (*.*)\0*.*\0\0", None, "", false)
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

fn file_dialog(
    hwnd: HWND,
    title: &str,
    filter: &str,
    extension: Option<&str>,
    initial: &str,
    overwrite_prompt: bool,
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

/// An in-memory Win32 template for an owner-modal dialog using system controls.
pub struct Template {
    words: Vec<u16>,
}

impl Template {
    /// Creates a dialog sized in dialog units, centered over its owner.
    pub fn new(title: &str, width: u16, height: u16) -> Self {
        Self::with_point_size(title, width, height, 9)
    }

    /// Creates a centered dialog at the given Segoe UI point size.
    pub fn with_point_size(title: &str, width: u16, height: u16, point_size: u16) -> Self {
        let mut template = Self { words: Vec::new() };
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
    pub unsafe fn show_custom(mut self, owner: HWND, callback: DLGPROC, data: LPARAM) -> isize {
        self.align_item();
        // Use u32 storage to align the base as well as each item on DWORD boundaries.
        let aligned: Vec<u32> = self
            .words
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u32::from(pair[0]) | (u32::from(pair[1]) << 16))
            .collect();
        // Per-monitor v2 lets the dialog manager update the template font and child layout.
        let _dpi_context = DialogDpiContext(SetThreadDpiAwarenessContext(
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        ));
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            aligned.as_ptr().cast(),
            owner,
            callback,
            data,
        )
    }
}

struct DialogDpiContext(DPI_AWARENESS_CONTEXT);

impl Drop for DialogDpiContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}
