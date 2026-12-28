//! Native address menu and on-demand spelling suggestions for plain-text searches.

use std::{ops::Range, ptr};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Globalization::{
            ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory, CORRECTIVE_ACTION_DELETE,
            CORRECTIVE_ACTION_GET_SUGGESTIONS, CORRECTIVE_ACTION_REPLACE,
        },
        System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, S_OK},
    Globalization::{GetUserDefaultLocaleName, LCIDToLocaleName},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::{
        DataExchange::IsClipboardFormatAvailable, Ole::CF_UNICODETEXT,
        SystemServices::LOCALE_NAME_MAX_LENGTH,
    },
    UI::{
        Controls::{EM_CANUNDO, EM_CHARFROMPOS, EM_GETSEL, EM_REPLACESEL, EM_SETSEL, EM_UNDO},
        Input::KeyboardAndMouse::{GetFocus, GetKeyboardLayout},
        WindowsAndMessaging::*,
    },
};

const MAX_TEXT: usize = 512;
const MAX_SUGGESTIONS: usize = 5;

unsafe fn checker() -> Option<ISpellChecker> {
    let factory: ISpellCheckerFactory =
        CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let mut locale = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
    let language = GetKeyboardLayout(0) as u16;
    let capacity = locale.len() as i32;
    if LCIDToLocaleName(u32::from(language), locale.as_mut_ptr(), capacity, 0) > 0 {
        if let Ok(checker) = factory.CreateSpellChecker(PCWSTR(locale.as_ptr())) {
            return Some(checker);
        }
    }
    if GetUserDefaultLocaleName(locale.as_mut_ptr(), capacity) == 0 {
        return None;
    }
    factory.CreateSpellChecker(PCWSTR(locale.as_ptr())).ok()
}

unsafe fn take_string(value: PWSTR) -> Option<String> {
    if value.0.is_null() {
        return None;
    }
    let text = value.to_string().ok();
    CoTaskMemFree(Some(value.0.cast()));
    text.filter(|text| {
        !text.is_empty()
            && text.encode_utf16().count() <= 128
            && !text.chars().any(|ch| {
                ch.is_control()
                    || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
    })
}

unsafe fn corrections(
    text: &[u16],
    target: Range<usize>,
    keyboard: bool,
) -> Option<(Range<usize>, Vec<String>)> {
    let decoded = String::from_utf16(text).ok()?;
    let input = decoded.trim();
    let authority = input.split(['/', '?', '#']).next().unwrap_or_default();
    if input.is_empty()
        || input.starts_with("//")
        || input.contains("://")
        || (!authority.contains(char::is_whitespace)
            && (authority.eq_ignore_ascii_case("localhost")
                || authority
                    .contains(['.', ':', '@', '\\', '[', '\u{3002}', '\u{ff0e}', '\u{ff61}'])))
    {
        return None;
    }

    let checker = checker()?;
    let mut wide = text.to_vec();
    wide.push(0);
    let errors = checker.Check(PCWSTR(wide.as_ptr())).ok()?;
    for _ in 0..text.len() {
        let mut error = None;
        if errors.Next(&mut error).0 != S_OK {
            break;
        }
        let error = error?;
        // Win32 edit selection and the Windows spelling service both index UTF-16.
        let start = error.StartIndex().ok()? as usize;
        let end = start.checked_add(error.Length().ok()? as usize)?;
        let hits = if target.is_empty() {
            (start..end).contains(&target.start) || (keyboard && target.start == end)
        } else {
            start < target.end && end > target.start
        };
        if !hits || end > text.len() || start == end {
            continue;
        }
        let word_units = text.get(start..end)?;
        let word = String::from_utf16(word_units).ok()?;
        let mut replacements = Vec::new();
        match error.CorrectiveAction().ok()? {
            CORRECTIVE_ACTION_DELETE => replacements.push(String::new()),
            CORRECTIVE_ACTION_REPLACE => {
                replacements.extend(
                    error
                        .Replacement()
                        .ok()
                        .and_then(|value| take_string(value)),
                );
            }
            CORRECTIVE_ACTION_GET_SUGGESTIONS => {
                let mut query = word_units.to_vec();
                query.push(0);
                let suggestions = checker.Suggest(PCWSTR(query.as_ptr())).ok()?;
                for _ in 0..MAX_SUGGESTIONS {
                    let mut value = [PWSTR(ptr::null_mut())];
                    let status = suggestions.Next(&mut value, None);
                    let suggestion = take_string(value[0]);
                    if status.0 != S_OK {
                        break;
                    }
                    if let Some(suggestion) = suggestion {
                        if suggestion != word && !replacements.contains(&suggestion) {
                            replacements.push(suggestion);
                        }
                    }
                }
            }
            _ => continue,
        }
        if !replacements.is_empty() {
            return Some((start..end, replacements));
        }
    }
    None
}

struct Popup(HMENU);

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

impl Popup {
    unsafe fn item(&self, id: usize, label: &str, enabled: bool) -> bool {
        let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
        let flags = if enabled { MF_STRING } else { MF_GRAYED };
        AppendMenuW(self.0, flags, id, label.as_ptr()) != 0
    }
}

pub(crate) enum AddressMenu {
    Handled,
    CopyClean(String),
    PasteGo,
}

/// Return `None` to let EDIT show its stock menu.
pub(crate) unsafe fn context_menu(
    edit: HWND,
    position: LPARAM,
    read_text: impl Fn(HWND) -> Vec<u16>,
    clipboard: bool,
) -> Option<AddressMenu> {
    let read_only = GetWindowLongPtrW(edit, GWL_STYLE) as u32 & ES_READONLY as u32 != 0;
    if read_only {
        return None;
    }
    let focus = GetFocus();
    let text = read_text(edit);
    let clean = String::from_utf16(&text)
        .map(|address| model::navigation::clean(&address))
        .unwrap_or_default();
    let can_paste = clipboard && IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT)) != 0;
    let (mut start, mut end) = (0u32, 0u32);
    SendMessageW(
        edit,
        EM_GETSEL,
        (&mut start as *mut u32) as usize,
        (&mut end as *mut u32) as LPARAM,
    );
    let has_selection = start != end;
    let keyboard = position as u32 == u32::MAX;
    let mut anchor = POINT {
        x: position as i16 as i32,
        y: (position >> 16) as i16 as i32,
    };
    let target = if keyboard {
        if focus != edit || GetCaretPos(&mut anchor) == 0 {
            anchor = POINT::default();
        }
        let mut rect = RECT::default();
        GetClientRect(edit, &mut rect);
        anchor.y = rect.bottom;
        if ClientToScreen(edit, &mut anchor) == 0 {
            return None;
        }
        start as usize..end as usize
    } else {
        let mut client = anchor;
        if ScreenToClient(edit, &mut client) == 0 {
            return None;
        }
        let packed = (u32::from(client.y as u16) << 16) | u32::from(client.x as u16);
        let hit = SendMessageW(edit, EM_CHARFROMPOS, 0, packed as LPARAM) as u16 as usize;
        hit..hit
    };
    let spelling = if clean.is_empty() && focus == edit && text.len() <= MAX_TEXT {
        corrections(&text, target, keyboard)
    } else {
        None
    };
    if clipboard && clean.is_empty() && !can_paste && spelling.is_none() {
        return None;
    }
    // COM can dispatch messages while consulting the installed dictionary.
    if GetFocus() != focus || read_text(edit) != text {
        return None;
    }

    let handle = CreatePopupMenu();
    if handle.is_null() {
        return None;
    }
    let menu = Popup(handle);
    if let Some((_, replacements)) = &spelling {
        for (index, replacement) in replacements.iter().enumerate() {
            let label = if replacement.is_empty() {
                "Remove misspelling".to_owned()
            } else {
                replacement.replace('&', "&&")
            };
            if !menu.item(index + 1, &label, true) {
                return None;
            }
        }
        if AppendMenuW(menu.0, MF_SEPARATOR, 0, ptr::null()) == 0 {
            return None;
        }
    }
    const UNDO: usize = 100;
    const CUT: usize = 101;
    const COPY: usize = 102;
    const PASTE: usize = 103;
    const DELETE: usize = 104;
    const SELECT_ALL: usize = 105;
    const COPY_CLEAN: usize = 106;
    const PASTE_GO: usize = 107;
    let can_undo = SendMessageW(edit, EM_CANUNDO, 0, 0) != 0;
    for (id, label, enabled) in [
        (UNDO, "&Undo", can_undo),
        (CUT, "Cu&t", clipboard && has_selection),
        (COPY, "&Copy", clipboard && has_selection),
        (
            COPY_CLEAN,
            "Copy clean &link",
            clipboard && !clean.is_empty(),
        ),
        (PASTE, "&Paste", can_paste),
        (PASTE_GO, "Paste and &go", can_paste),
        (DELETE, "&Delete", has_selection),
        (SELECT_ALL, "Select &all", true),
    ] {
        if !menu.item(id, label, enabled) {
            return None;
        }
    }
    let selected = TrackPopupMenuEx(
        menu.0,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        anchor.x,
        anchor.y,
        edit,
        ptr::null(),
    ) as usize;
    if selected == 0 || GetFocus() != focus || read_text(edit) != text {
        return Some(AddressMenu::Handled);
    }
    let message = match selected {
        UNDO => EM_UNDO,
        CUT if clipboard => WM_CUT,
        COPY if clipboard => WM_COPY,
        COPY_CLEAN if clipboard && !clean.is_empty() => return Some(AddressMenu::CopyClean(clean)),
        PASTE if clipboard => WM_PASTE,
        PASTE_GO if can_paste => return Some(AddressMenu::PasteGo),
        DELETE => WM_CLEAR,
        SELECT_ALL => {
            SendMessageW(edit, EM_SETSEL, 0, -1);
            return Some(AddressMenu::Handled);
        }
        index => {
            if let Some((word, replacements)) = spelling {
                if let Some(replacement) = replacements.get(index - 1) {
                    let replacement: Vec<u16> = replacement.encode_utf16().chain([0]).collect();
                    SendMessageW(edit, EM_SETSEL, word.start, word.end as LPARAM);
                    SendMessageW(edit, EM_REPLACESEL, 1, replacement.as_ptr() as LPARAM);
                }
            }
            return Some(AddressMenu::Handled);
        }
    };
    SendMessageW(edit, message, 0, 0);
    Some(AddressMenu::Handled)
}
