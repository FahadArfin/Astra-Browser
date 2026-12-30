use std::ffi::{OsStr, OsString};
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr::{copy_nonoverlapping, null};
use std::slice;

use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub(crate) fn quote_windows_argument(argument: &OsStr) -> OsString {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    let mut result = vec![QUOTE];
    let mut slashes = 0;
    for unit in argument.encode_wide() {
        if unit == SLASH {
            slashes += 1;
            continue;
        }
        // Escape embedded quotes and the backslashes bordering them.
        let repeats = if unit == QUOTE {
            slashes * 2 + 1
        } else {
            slashes
        };
        result.extend(std::iter::repeat_n(SLASH, repeats));
        result.push(unit);
        slashes = 0;
    }
    result.extend(std::iter::repeat_n(SLASH, slashes * 2));
    result.push(QUOTE);
    OsString::from_wide(&result)
}

struct Clipboard;

impl Clipboard {
    fn open(hwnd: HWND) -> Option<Self> {
        if unsafe { OpenClipboard(hwnd) } == 0 {
            return None;
        }
        Some(Self)
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

pub fn copy(hwnd: HWND, value: &str) -> bool {
    copy_os(hwnd, OsStr::new(value))
}

pub fn copy_os(hwnd: HWND, value: &OsStr) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut text: Vec<u16> = value.encode_wide().collect();
    if text.contains(&0) {
        return false;
    }
    text.push(0);
    // Prepare the block before replacing the existing clipboard contents.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice()));
        if memory.is_null() {
            return false;
        }
        let buffer = GlobalLock(memory).cast::<u16>();
        if buffer.is_null() {
            GlobalFree(memory);
            return false;
        }
        copy_nonoverlapping(text.as_ptr(), buffer, text.len());
        GlobalUnlock(memory);

        if let Some(_clipboard) = Clipboard::open(hwnd) {
            if EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT.into(), memory).is_null() {
                // Windows owns the moveable block after SetClipboardData succeeds.
                return true;
            }
        }
        GlobalFree(memory);
        false
    }
}

pub fn paste(hwnd: HWND) -> Option<String> {
    let _clipboard = Clipboard::open(hwnd)?;
    // The clipboard owns this block and keeps it alive until CloseClipboard.
    unsafe {
        let memory = GetClipboardData(CF_UNICODETEXT.into());
        if memory.is_null() {
            return None;
        }
        let bytes = GlobalSize(memory);
        if bytes < size_of::<u16>() || bytes > isize::MAX as usize {
            return None;
        }
        let buffer = GlobalLock(memory).cast::<u16>();
        if buffer.is_null() {
            return None;
        }
        let end = (0..bytes / size_of::<u16>()).find(|&index| buffer.add(index).read() == 0);
        let text = end.map(|end| String::from_utf16_lossy(slice::from_raw_parts(buffer, end)));
        GlobalUnlock(memory);
        text
    }
}

/// Open a canonical web URL in the system browser after the user chooses to.
pub fn open_external(hwnd: HWND, url: &str) -> bool {
    if !model::navigation::allowed(url) {
        return false;
    }
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    let target: Vec<u16> = url.as_str().encode_utf16().chain([0]).collect();
    unsafe {
        ShellExecuteW(
            hwnd,
            windows_sys::w!("open"),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            > 32
    }
}

pub fn launch_external_app(
    request: &engine::security::ExternalAppRequest,
) -> windows::core::Result<()> {
    use windows::{
        core::{Error, HSTRING},
        Foundation::Uri,
        System::Launcher,
        Win32::{
            Foundation::E_INVALIDARG,
            System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED},
        },
    };

    // The browser already owns an STA. Balance this function's WinRT entry
    // even if activation fails, and let the OS dispatch the typed URI.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
    let launch = (|| {
        let exact = HSTRING::from(request.uri());
        let uri = Uri::CreateUri(&exact)?;
        if uri.RawUri()? != exact {
            return Err(Error::from(E_INVALIDARG));
        }
        Launcher::LaunchUriAsync(&uri).map(|_| ())
    })();
    unsafe { RoUninitialize() };
    launch
}
