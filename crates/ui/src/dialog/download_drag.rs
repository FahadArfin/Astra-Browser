//! Drag a completed file from a native Downloads row to a Windows drop target.

use std::{
    cell::Cell,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, PathBuf, Prefix},
};

use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{HWND as ShellWindow, S_OK},
        System::{
            Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
            Ole::DROPEFFECT_COPY,
        },
        UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName, SHDoDragDrop},
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::{Ole::CF_HDROP, SystemServices::MK_LBUTTON},
    UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            IsWindow, SM_CXDRAG, SM_CYDRAG, WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
        },
    },
};

struct Gesture {
    path: PathBuf,
    pressed: Cell<Option<POINT>>,
}

/// The caller supplies a completed download and a passive row on the UI thread.
pub(super) unsafe fn register(hwnd: HWND, path: &Path) -> bool {
    let gesture = Box::new(Gesture {
        path: path.to_owned(),
        pressed: Cell::new(None),
    });
    let raw = Box::into_raw(gesture);
    if SetWindowSubclass(hwnd, Some(row_proc), 0, raw as usize) == 0 {
        drop(Box::from_raw(raw));
        return false;
    }
    true
}

unsafe extern "system" fn row_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    reference: usize,
) -> LRESULT {
    let raw = reference as *mut Gesture;
    let point = || POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    };
    match message {
        WM_LBUTTONDOWN => {
            (*raw).pressed.set(Some(point()));
            SetCapture(hwnd);
            return 0;
        }
        WM_MOUSEMOVE if GetCapture() == hwnd && wp & MK_LBUTTON as usize != 0 => {
            if let Some(origin) = (*raw).pressed.get() {
                let current = point();
                let dpi = GetDpiForWindow(hwnd);
                if (origin.x - current.x).abs() >= GetSystemMetricsForDpi(SM_CXDRAG, dpi).max(1)
                    || (origin.y - current.y).abs() >= GetSystemMetricsForDpi(SM_CYDRAG, dpi).max(1)
                {
                    // Releasing capture and running the drag can dispatch messages
                    // that close the panel and destroy its rows.
                    let path = (*raw).path.clone();
                    (*raw).pressed.set(None);
                    ReleaseCapture();
                    if IsWindow(hwnd) != 0 {
                        drag(hwnd, &path);
                    }
                    return 0;
                }
            }
        }
        WM_LBUTTONUP | WM_CANCELMODE => {
            (*raw).pressed.set(None);
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            return 0;
        }
        WM_CAPTURECHANGED => (*raw).pressed.set(None),
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(row_proc), id);
            drop(Box::from_raw(raw));
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wp, lp)
}

fn regular_file(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    // Accept filesystem paths only. Exclude device namespaces and alternate streams.
    path.is_absolute()
        && matches!(
            prefix.kind(),
            Prefix::Disk(_)
                | Prefix::VerbatimDisk(_)
                | Prefix::UNC(_, _)
                | Prefix::VerbatimUNC(_, _)
        )
        && components.all(|part| match part {
            Component::RootDir => true,
            Component::Normal(name) => !name
                .encode_wide()
                .any(|unit| unit == 0 || unit == u16::from(b':')),
            _ => false,
        })
        && std::fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        })
}

unsafe fn drag(hwnd: HWND, path: &Path) {
    if !regular_file(path) {
        return;
    }
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let Ok(item): windows::core::Result<IShellItem> =
        SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
    else {
        return;
    };
    let Ok(data): windows::core::Result<IDataObject> = item.BindToHandler(None, &BHID_DataObject)
    else {
        return;
    };
    let file_drop = FORMATETC {
        cfFormat: CF_HDROP,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    };
    if data.QueryGetData(&file_drop) != S_OK {
        return;
    }
    // Use the Shell's default drag source with copy as the only allowed effect.
    let _ = SHDoDragDrop(Some(ShellWindow(hwnd)), &data, None, DROPEFFECT_COPY);
}
