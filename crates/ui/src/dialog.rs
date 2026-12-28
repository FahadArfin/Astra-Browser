//! Modal Win32 dialogs shared by the browser's native windows.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, MAX_PATH, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetDC, GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, MapWindowPoints,
    MonitorFromWindow, ReleaseDC, SelectObject, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_ENABLESIZING, OFN_EXPLORER,
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETSEL};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_DOWN, VK_UP};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHBrowseForFolderW, SHGetPathFromIDListEx,
    SetWindowSubclass, BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
    GPFIDL_DEFAULT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TEXT: u16 = 100;
const SEARCH: u16 = 101;
const RESULTS: u16 = 102;
const STATUS: u16 = 103;
const LABEL: u16 = u16::MAX;
const DWLP_USER: i32 = (2 * size_of::<isize>()) as i32;
const SS_NOPREFIX: u32 = 0x0080;
const REFRESH_DPI_LAYOUT: u32 = WM_APP + 1;
const DETAIL_TEXT_TOP: u16 = 12;
const DETAIL_MIN_TEXT_HEIGHT: u16 = 35;
const DETAIL_EXTRA_HEIGHT: u16 = 46;
const BUTTON_BOTTOM_OFFSET: u16 = 27;

// Ordinals of the predefined control classes in a standard dialog template.
const BUTTON: u16 = 0x0080;
const EDIT: u16 = 0x0081;
const STATIC: u16 = 0x0082;
const LISTBOX: u16 = 0x0083;
const PATH_CAPACITY: usize = 32_768;

pub fn ask(hwnd: HWND, title: &str, prompt: &str, initial: &str) -> Option<String> {
    let prompt_height = 11 * estimated_lines(prompt, 58).clamp(1, 6);
    let height = prompt_height + 61;
    let mut template = Template::new(title, 310, height);
    template.add(
        STATIC,
        LABEL,
        SS_NOPREFIX,
        0,
        [12, 12, 286, prompt_height],
        prompt,
    );
    template.add(
        EDIT,
        TEXT,
        WS_TABSTOP | ES_AUTOHSCROLL as u32,
        WS_EX_CLIENTEDGE,
        [12, 15 + prompt_height, 286, 16],
        "",
    );
    template.buttons("OK", Some("Cancel"), true);

    let answer = OnceCell::new();
    template.show(
        hwnd,
        &Dialog::Ask {
            initial,
            answer: &answer,
        },
    );
    answer.into_inner()
}

pub fn info(hwnd: HWND, title: &str, text: &str) {
    detail_dialog(hwnd, title, text, false, 172);
}

/// Give multi-section diagnostic reports enough room for the first section.
pub fn report(hwnd: HWND, title: &str, text: &str) {
    detail_dialog(hwnd, title, text, false, 265);
}

pub fn confirm(hwnd: HWND, title: &str, text: &str) -> bool {
    detail_dialog(hwnd, title, text, true, 172)
}

fn detail_dialog(hwnd: HWND, title: &str, text: &str, confirm: bool, max_height: u16) -> bool {
    let text_height =
        (12 * estimated_lines(text, 66) + 12).clamp(DETAIL_MIN_TEXT_HEIGHT, max_height);
    let mut template = Template::new(title, 355, text_height + DETAIL_EXTRA_HEIGHT);
    template.add(
        EDIT,
        TEXT,
        WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        WS_EX_CLIENTEDGE,
        [12, DETAIL_TEXT_TOP, 331, text_height],
        "",
    );
    if confirm {
        template.buttons("Yes", Some("No"), false);
    } else {
        template.buttons("Close", None, true);
    }
    template.show(hwnd, &Dialog::Detail { text, text_height }) == 1
}

pub fn pick(hwnd: HWND, title: &str, labels: &[String]) -> Option<usize> {
    pick_with_selection(hwnd, title, labels, None)
}

/// Open the picker with the given choice selected and keyboard focus in the results.
pub fn pick_with_selection(
    hwnd: HWND,
    title: &str,
    labels: &[String],
    initial_selection: Option<usize>,
) -> Option<usize> {
    let mut template = Template::new(title, 355, 229);
    template.add(STATIC, LABEL, 0, 0, [12, 10, 331, 10], "&Search");
    template.add(
        EDIT,
        SEARCH,
        WS_TABSTOP | ES_AUTOHSCROLL as u32,
        WS_EX_CLIENTEDGE,
        [12, 22, 331, 16],
        "",
    );
    template.add(STATIC, LABEL, 0, 0, [12, 45, 331, 10], "&Results");
    template.add(
        LISTBOX,
        RESULTS,
        WS_TABSTOP | WS_VSCROLL | WS_HSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
        WS_EX_CLIENTEDGE,
        [12, 57, 331, 126],
        "",
    );
    template.add(STATIC, STATUS, 0, 0, [12, 187, 331, 10], "");
    template.buttons("Select", Some("Cancel"), true);

    let result = template.show(
        hwnd,
        &Dialog::Pick {
            choices: Choices {
                labels,
                search_keys: OnceCell::new(),
            },
            initial_selection: initial_selection.filter(|&index| index < labels.len()),
        },
    );
    (result > 0).then(|| (result - 1) as usize)
}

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

fn estimated_lines(text: &str, columns: usize) -> u16 {
    let lines = text.split('\n').fold(0usize, |lines, line| {
        lines.saturating_add(line.chars().count().div_ceil(columns).max(1))
    });
    lines.min(20) as u16
}

/// An in-memory Win32 template for an owner-modal dialog using system controls.
pub struct Template {
    words: Vec<u16>,
    width: u16,
    height: u16,
}

impl Template {
    /// Creates a dialog sized in dialog units, centered over its owner.
    pub fn new(title: &str, width: u16, height: u16) -> Self {
        let mut template = Self {
            words: Vec::new(),
            width,
            height,
        };
        template.dword(
            WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32,
        );
        template.dword(0);
        template.words.extend([0, 0, 0, width, height, 0, 0]);
        template.words.extend(wide(title));
        template.words.push(9);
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

    fn buttons(&mut self, action: &str, cancel: Option<&str>, default_action: bool) {
        let right = self.width - 12;
        let x = if cancel.is_some() {
            right - 118
        } else {
            right - 55
        };
        self.button(IDOK, action, x, default_action);
        if let Some(cancel) = cancel {
            self.button(IDCANCEL, cancel, right - 55, !default_action);
        }
    }

    fn button(&mut self, id: i32, text: &str, x: u16, default: bool) {
        let style = if default {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        };
        self.add(
            BUTTON,
            id as u16,
            WS_TABSTOP | style as u32,
            0,
            [x, self.height - BUTTON_BOTTOM_OFFSET, 55, 16],
            text,
        );
    }

    fn show(self, owner: HWND, state: &Dialog<'_>) -> isize {
        // The modal call keeps the borrowed state live until the HWND is gone.
        unsafe {
            self.show_custom(
                owner,
                Some(dialog_proc),
                state as *const Dialog<'_> as LPARAM,
            )
        }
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

enum Dialog<'a> {
    Ask {
        initial: &'a str,
        answer: &'a OnceCell<String>,
    },
    Detail {
        text: &'a str,
        text_height: u16,
    },
    Pick {
        choices: Choices<'a>,
        initial_selection: Option<usize>,
    },
}

struct Choices<'a> {
    labels: &'a [String],
    search_keys: OnceCell<Vec<Cow<'a, str>>>,
}

impl Choices<'_> {
    fn search_keys(&self) -> &[Cow<'_, str>] {
        self.search_keys.get_or_init(|| {
            self.labels
                .iter()
                .map(|label| {
                    if label.is_ascii() && !label.bytes().any(|byte| byte.is_ascii_uppercase()) {
                        Cow::Borrowed(label.as_str())
                    } else {
                        Cow::Owned(label.to_lowercase())
                    }
                })
                .collect()
        })
    }
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dialog, DWLP_USER, lp);
            let state = &*(lp as *const Dialog<'_>);
            match state {
                Dialog::Ask { initial, .. } => {
                    let edit = GetDlgItem(dialog, i32::from(TEXT));
                    SendMessageW(edit, EM_SETLIMITTEXT, 0, 0);
                    SetWindowTextW(edit, wide(initial).as_ptr());
                    SendMessageW(edit, EM_SETSEL, 0, -1);
                    SetWindowSubclass(edit, Some(edit_proc), 0, 0);
                }
                Dialog::Detail { text, text_height } => {
                    let edit = GetDlgItem(dialog, i32::from(TEXT));
                    let paragraphs = text
                        .replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .replace('\n', "\r\n");
                    SetWindowTextW(edit, wide(&paragraphs).as_ptr());
                    SetWindowSubclass(edit, Some(edit_proc), 0, 0);
                    fit_detail_height(dialog, *text_height);
                    SetFocus(edit);
                    SendMessageW(edit, EM_SETSEL, 0, 0);
                    return 0;
                }
                Dialog::Pick {
                    choices,
                    initial_selection,
                } => {
                    let edit = GetDlgItem(dialog, i32::from(SEARCH));
                    let list = GetDlgItem(dialog, i32::from(RESULTS));
                    SetWindowSubclass(edit, Some(edit_proc), 0, list as usize);
                    filter_choices(dialog, choices, *initial_selection);
                    if initial_selection.is_some() && selected_source(list) == *initial_selection {
                        SetFocus(list);
                        return 0;
                    }
                }
            }
            1
        }
        WM_DPICHANGED => {
            // Let the dialog manager finish updating the font and controls first.
            PostMessageW(dialog, REFRESH_DPI_LAYOUT, 0, 0);
            0
        }
        REFRESH_DPI_LAYOUT => {
            let state = GetWindowLongPtrW(dialog, DWLP_USER) as *const Dialog<'_>;
            match state.as_ref() {
                Some(Dialog::Detail { text_height, .. }) => fit_detail_height(dialog, *text_height),
                Some(Dialog::Pick { choices, .. }) => {
                    refresh_choice_extent(
                        GetDlgItem(dialog, i32::from(RESULTS)),
                        choices.labels,
                        &mut Vec::new(),
                    );
                }
                _ => {}
            }
            1
        }
        WM_COMMAND => {
            let state = GetWindowLongPtrW(dialog, DWLP_USER) as *const Dialog<'_>;
            let Some(state) = state.as_ref() else {
                return 0;
            };
            let id = (wp & 0xffff) as u16;
            let notification = ((wp >> 16) & 0xffff) as u32;
            match (id, notification, state) {
                (SEARCH, EN_CHANGE, Dialog::Pick { choices, .. }) => {
                    filter_choices(dialog, choices, None);
                }
                (id, _, _) if i32::from(id) == IDCANCEL => {
                    EndDialog(dialog, 0);
                }
                (id, _, Dialog::Ask { answer, .. }) if i32::from(id) == IDOK => {
                    let edit = GetDlgItem(dialog, i32::from(TEXT));
                    let _ = answer.set(control_text(edit));
                    EndDialog(dialog, 1);
                }
                (id, _, Dialog::Detail { .. }) if i32::from(id) == IDOK => {
                    EndDialog(dialog, 1);
                }
                (id, _, Dialog::Pick { .. }) if i32::from(id) == IDOK => accept_choice(dialog),
                (RESULTS, LBN_DBLCLK, Dialog::Pick { .. }) => accept_choice(dialog),
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            EndDialog(dialog, 0);
            1
        }
        _ => 0,
    }
}

unsafe fn fit_detail_height(dialog: HWND, text_height: u16) {
    let monitor = MonitorFromWindow(dialog, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut window = RECT::default();
    let mut client = RECT::default();
    if GetMonitorInfoW(monitor, &mut info) == 0
        || GetWindowRect(dialog, &mut window) == 0
        || GetClientRect(dialog, &mut client) == 0
    {
        return;
    }

    let dialog_height = text_height + DETAIL_EXTRA_HEIGHT;
    // Map the original dialog units using the effective dialog font. This also
    // restores the original layout when moving back to a larger work area.
    let mut content = RECT {
        top: i32::from(DETAIL_TEXT_TOP),
        bottom: i32::from(text_height),
        ..Default::default()
    };
    let mut footer = RECT {
        top: i32::from(dialog_height - BUTTON_BOTTOM_OFFSET),
        bottom: i32::from(dialog_height),
        ..Default::default()
    };
    let mut minimum = RECT {
        bottom: i32::from(DETAIL_MIN_TEXT_HEIGHT),
        ..Default::default()
    };
    if MapDialogRect(dialog, &mut content) == 0
        || MapDialogRect(dialog, &mut footer) == 0
        || MapDialogRect(dialog, &mut minimum) == 0
    {
        return;
    }

    let current_height = window.bottom - window.top;
    let frame_height = current_height - client.bottom;
    let nominal_height = footer.bottom + frame_height;
    let work = info.rcWork;
    let reduction = (nominal_height - (work.bottom - work.top))
        .clamp(0, (content.bottom - minimum.bottom).max(0));
    let height = nominal_height - reduction;
    let top = (window.top + (current_height - height) / 2)
        .clamp(work.top, (work.bottom - height).max(work.top));
    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
    if window.top != top || current_height != height {
        SetWindowPos(
            dialog,
            null_mut(),
            window.left,
            top,
            window.right - window.left,
            height,
            flags,
        );
    }

    fit_detail_control(
        dialog,
        i32::from(TEXT),
        content.top,
        Some(content.bottom - reduction),
    );
    fit_detail_control(dialog, IDOK, footer.top - reduction, None);
    fit_detail_control(dialog, IDCANCEL, footer.top - reduction, None);
}

unsafe fn fit_detail_control(dialog: HWND, id: i32, top: i32, height: Option<i32>) {
    let control = GetDlgItem(dialog, id);
    let mut rect = RECT::default();
    if control.is_null() || GetWindowRect(control, &mut rect) == 0 {
        return;
    }
    let mut origin = POINT {
        x: rect.left,
        y: rect.top,
    };
    MapWindowPoints(null_mut(), dialog, &mut origin, 1);
    let current_height = rect.bottom - rect.top;
    let height = height.unwrap_or(current_height);
    if top != origin.y || height != current_height {
        SetWindowPos(
            control,
            null_mut(),
            origin.x,
            top,
            rect.right - rect.left,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

unsafe extern "system" fn edit_proc(
    edit: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    list: usize,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(edit, Some(edit_proc), id);
        }
        WM_CHAR if wp == 1 => {
            SendMessageW(edit, EM_SETSEL, 0, -1);
            return 0;
        }
        WM_KEYDOWN if list != 0 && (wp == usize::from(VK_UP) || wp == usize::from(VK_DOWN)) => {
            let list = list as HWND;
            let current = SendMessageW(list, LB_GETCURSEL, 0, 0);
            let count = SendMessageW(list, LB_GETCOUNT, 0, 0);
            if count > 0 {
                let direction = if wp == usize::from(VK_UP) { -1 } else { 1 };
                let next = (current + direction).clamp(0, count - 1);
                SendMessageW(list, LB_SETCURSEL, next as usize, 0);
            }
            return 0;
        }
        _ => {}
    }
    DefSubclassProc(edit, message, wp, lp)
}

unsafe fn control_text(hwnd: HWND) -> String {
    let length = GetWindowTextLengthW(hwnd).max(0);
    let capacity = length.saturating_add(1);
    let mut units = vec![0u16; capacity as usize];
    let count = GetWindowTextW(hwnd, units.as_mut_ptr(), capacity).max(0) as usize;
    String::from_utf16_lossy(&units[..count])
}

unsafe fn selected_source(list: HWND) -> Option<usize> {
    let selected = SendMessageW(list, LB_GETCURSEL, 0, 0);
    if selected < 0 {
        return None;
    }
    let source = SendMessageW(list, LB_GETITEMDATA, selected as usize, 0);
    (source >= 0).then_some(source as usize)
}

unsafe fn accept_choice(dialog: HWND) {
    let list = GetDlgItem(dialog, i32::from(RESULTS));
    if let Some(source) = selected_source(list) {
        EndDialog(dialog, source as isize + 1);
    }
}

unsafe fn filter_choices(dialog: HWND, choices: &Choices<'_>, initial_selection: Option<usize>) {
    let search = GetDlgItem(dialog, i32::from(SEARCH));
    let list = GetDlgItem(dialog, i32::from(RESULTS));
    let query = control_text(search).to_lowercase();
    let terms = query.split_whitespace();
    let search_keys = terms.clone().next().map(|_| choices.search_keys());
    let previous = initial_selection.or_else(|| selected_source(list));
    let mut selected = 0;
    let mut count = 0;
    // The native list box copies the text of each result as it is added.
    let mut text = Vec::new();

    SendMessageW(list, WM_SETREDRAW, 0, 0);
    SendMessageW(list, LB_RESETCONTENT, 0, 0);
    for (source, label) in choices.labels.iter().enumerate() {
        if search_keys.is_some_and(|keys| !terms.clone().all(|term| keys[source].contains(term))) {
            continue;
        }
        encode_choice(label, &mut text);
        let row = SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as LPARAM);
        if row < 0 {
            break;
        }
        SendMessageW(list, LB_SETITEMDATA, row as usize, source as LPARAM);
        if previous == Some(source) {
            selected = row as usize;
        }
        count += 1;
    }

    refresh_choice_extent(list, choices.labels, &mut text);
    if count > 0 {
        SendMessageW(list, LB_SETCURSEL, selected, 0);
    }
    SendMessageW(list, WM_SETREDRAW, 1, 0);
    InvalidateRect(list, null(), 1);
    EnableWindow(GetDlgItem(dialog, IDOK), i32::from(count > 0));
    let status = if choices.labels.is_empty() {
        "No items available."
    } else if count == 0 {
        "No matches."
    } else {
        ""
    };
    SetDlgItemTextW(dialog, i32::from(STATUS), wide(status).as_ptr());
}

fn encode_choice(label: &str, text: &mut Vec<u16>) {
    text.clear();
    text.extend(label.encode_utf16().map(|unit| match unit {
        0 => 0xfffd,
        9 | 10 | 13 => u16::from(b' '),
        _ => unit,
    }));
    text.push(0);
}

unsafe fn refresh_choice_extent(list: HWND, labels: &[String], text: &mut Vec<u16>) {
    let count = SendMessageW(list, LB_GETCOUNT, 0, 0).max(0) as usize;
    if count == 0 {
        SendMessageW(list, LB_SETHORIZONTALEXTENT, 0, 0);
        return;
    }
    let dc = GetDC(list);
    if dc.is_null() {
        return;
    }
    let font = SendMessageW(list, WM_GETFONT, 0, 0);
    let previous_font = if font == 0 {
        null_mut()
    } else {
        SelectObject(dc, font as _)
    };
    let dpi = GetDpiForWindow(list);
    let dpi = if dpi == 0 { 96 } else { dpi };
    let padding = ((8 * dpi + 48) / 96) as i32;
    let mut extent = 0;
    for row in 0..count {
        let source = SendMessageW(list, LB_GETITEMDATA, row, 0);
        if let Some(label) = labels.get(source as usize) {
            encode_choice(label, text);
            let mut size = SIZE::default();
            let length = (text.len() - 1).min(i32::MAX as usize) as i32;
            if GetTextExtentPoint32W(dc, text.as_ptr(), length, &mut size) != 0 {
                extent = extent.max(size.cx.saturating_add(padding));
            }
        }
    }
    if !previous_font.is_null() {
        SelectObject(dc, previous_font);
    }
    ReleaseDC(list, dc);
    SendMessageW(list, LB_SETHORIZONTALEXTENT, extent as usize, 0);
}
