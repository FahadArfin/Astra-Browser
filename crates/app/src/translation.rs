//! Selection review stays in the native dialog. Only an explicit Translate
//! command can start a request. Never put text into a navigation or history.
pub(super) mod page;
mod provider;

use super::{queue, Msg};
use std::{
    cell::Cell,
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};
use ui::dialog::Template;
use webview2_com::{ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2};
use windows::core::HSTRING;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Controls::EM_LIMITTEXT,
        Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled},
        WindowsAndMessaging::*,
    },
};

const SOURCE: i32 = 100;
const FROM: i32 = 101;
const TO: i32 = 102;
const RESULT: i32 = 103;
const NOTICE: i32 = 104;
const SWAP: i32 = 105;
const BYTE_COUNT: i32 = 106;
const STATE: i32 = 2 * size_of::<isize>() as i32;
const TIMER: usize = 1;
const LANGS: &[(&str, &str)] = &[
    ("English", "en"),
    ("Spanish", "es"),
    ("Arabic", "ar"),
    ("Bengali", "bn"),
    ("Chinese", "zh"),
    ("Dutch", "nl"),
    ("French", "fr"),
    ("German", "de"),
    ("Greek", "el"),
    ("Hebrew", "he"),
    ("Hindi", "hi"),
    ("Indonesian", "id"),
    ("Italian", "it"),
    ("Japanese", "ja"),
    ("Korean", "ko"),
    ("Persian", "fa"),
    ("Polish", "pl"),
    ("Portuguese", "pt"),
    ("Russian", "ru"),
    ("Swedish", "sv"),
    ("Thai", "th"),
    ("Turkish", "tr"),
    ("Ukrainian", "uk"),
    ("Urdu", "ur"),
    ("Vietnamese", "vi"),
];
// The page is untrusted. Never read the clipboard or a form control here.
const SELECTION: &str = r#"(() => {
    const el = document.activeElement;
    const s = window.getSelection();
    if (!s || s.isCollapsed || el?.matches('input,textarea,select') || el?.isContentEditable) return "";
    return [String(s).slice(0, 2049), document.documentElement.lang.slice(0, 16)];
})()"#;

fn clean(s: &str) -> String {
    s.chars().filter(|c| {
        (!c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            && !matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }).collect::<String>().trim().to_owned()
}

fn selection(body: &str) -> (String, usize) {
    if body.len() > 16384 {
        return Default::default();
    }
    let Ok((text, lang)) = serde_json::from_str::<(String, String)>(body) else {
        return Default::default();
    };
    let code = lang.split(['-', '_']).next().unwrap_or("");
    let from = LANGS
        .iter()
        .position(|(_, c)| code.eq_ignore_ascii_case(c))
        .unwrap_or(0);
    // An oversized selection must be shortened by the user, never silently sent in part.
    let text = if text.chars().count() > 2048 {
        String::new()
    } else {
        clean(&text)
    };
    (text, from)
}

pub(super) fn open(hwnd: HWND, core: Option<&ICoreWebView2>) {
    if let Some(core) = core {
        let cb = ExecuteScriptCompletedHandler::create(Box::new(move |status, body| {
            let selected = if status.is_ok() {
                selection(&body)
            } else {
                Default::default()
            };
            queue(Msg::Exec(Box::new(move || {
                if unsafe { IsWindow(hwnd) } != 0 {
                    show(hwnd, selected);
                }
            })));
            Ok(())
        }));
        if unsafe { core.ExecuteScript(&HSTRING::from(SELECTION), &cb) }.is_ok() {
            return;
        }
    }
    show(hwnd, Default::default());
}

type Reply = Result<String, &'static str>;
struct Dialog {
    selected: (String, usize),
    pending: Cell<Option<Receiver<Reply>>>,
}

fn show(owner: HWND, selected: (String, usize)) {
    let mut t = Template::with_point_size("Translate text", 344, 262, 10);
    let combo = WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32;
    let field = WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL) as u32;
    t.add(0x82, 201, 0, 0, [12, 10, 128, 11], "&From");
    t.add(0x85, FROM as u16, combo, 0, [12, 23, 128, 160], "");
    t.add(0x80, SWAP as u16, WS_TABSTOP, 0, [146, 23, 52, 18], "S&wap");
    t.add(0x82, 202, 0, 0, [204, 10, 128, 11], "&To");
    t.add(0x85, TO as u16, combo, 0, [204, 23, 128, 160], "");
    t.add(0x82, 203, 0, 0, [12, 48, 168, 11], "Te&xt to translate");
    t.add(
        0x81,
        SOURCE as u16,
        field | ES_WANTRETURN as u32,
        WS_EX_CLIENTEDGE,
        [12, 61, 320, 52],
        "",
    );
    // Keep the edit adjacent to its label in dialog order for the native
    // accessibility provider. The byte counter is separate status text.
    t.add(0x82, BYTE_COUNT as u16, 2, 0, [190, 48, 142, 11], "");
    t.add(
        0x82,
        NOTICE as u16,
        0,
        0,
        [12, 119, 320, 25],
        "Translate sends the text above and your language choices to MyMemory. Leave out passwords and personal information.",
    );
    t.add(0x82, 204, 0, 0, [12, 150, 320, 11], "Trans&lation");
    t.add(
        0x81,
        RESULT as u16,
        field | ES_READONLY as u32,
        WS_EX_CLIENTEDGE,
        [12, 163, 320, 65],
        "",
    );
    t.add(
        0x80,
        IDOK as u16,
        WS_TABSTOP,
        0,
        [186, 234, 82, 18],
        "T&ranslate",
    );
    t.add(
        0x80,
        IDCANCEL as u16,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        0,
        [274, 234, 58, 18],
        "Close",
    );
    let state = Dialog {
        selected,
        pending: Cell::new(None),
    };
    unsafe {
        t.show_custom(owner, Some(proc), (&state as *const Dialog) as LPARAM);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe fn set(hwnd: HWND, id: i32, text: &str) {
    SetDlgItemTextW(hwnd, id, wide(text).as_ptr());
}

unsafe fn read(hwnd: HWND) -> String {
    let mut buf = [0; 4097];
    let len = GetDlgItemTextW(hwnd, SOURCE, buf.as_mut_ptr(), buf.len() as i32);
    clean(&String::from_utf16_lossy(&buf[..len as usize]))
}

unsafe fn busy(hwnd: HWND, active: bool) {
    for id in [IDOK, SOURCE, FROM, TO, SWAP] {
        EnableWindow(GetDlgItem(hwnd, id), (!active).into());
    }
}

// A closed dialog drops its receiver. Never post a pointer or a response to a
// recycled window handle. Allow just one outstanding worker across all windows.
static ACTIVE: AtomicBool = AtomicBool::new(false);
struct Ticket;
impl Drop for Ticket {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}
unsafe fn start(hwnd: HWND, state: &Dialog, from: usize, to: usize) -> Result<(), &'static str> {
    let text = read(hwnd);
    set(hwnd, BYTE_COUNT, &format!("{} / 500 bytes", text.len()));
    if text.is_empty() {
        return Err("Enter text to translate.");
    }
    if text.len() > 500 {
        return Err("Shorten the text to 500 UTF-8 bytes or less.");
    }
    if from == to {
        return Err("Choose two different languages.");
    }
    let (_, from) = *LANGS.get(from).ok_or("Choose a source language.")?;
    let (_, to) = *LANGS.get(to).ok_or("Choose a target language.")?;
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return Err("A translation is already in progress.");
    }
    let ticket = Ticket;
    if SetTimer(hwnd, TIMER, 120, None) == 0 {
        return Err("Could not start translation.");
    }
    let (tx, rx) = mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("translate".into())
        .spawn(move || {
            let result = provider::fetch(&text, from, to);
            drop(ticket);
            let _ = tx.send(result);
        })
        .is_err()
    {
        KillTimer(hwnd, TIMER);
        return Err("Could not start translation.");
    }
    state.pending.set(Some(rx));
    busy(hwnd, true);
    set(hwnd, RESULT, "Translating…");
    Ok(())
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, STATE, lp);
        let state = &*(lp as *const Dialog);
        for id in [FROM, TO] {
            for (name, _) in LANGS {
                SendDlgItemMessageW(hwnd, id, CB_ADDSTRING, 0, wide(name).as_ptr() as LPARAM);
            }
        }
        let (text, idx) = &state.selected;
        SendDlgItemMessageW(hwnd, FROM, CB_SETCURSEL, *idx, 0);
        SendDlgItemMessageW(hwnd, TO, CB_SETCURSEL, usize::from(*idx == 0), 0);
        SendDlgItemMessageW(hwnd, SOURCE, EM_LIMITTEXT, 4096, 0);
        set(hwnd, SOURCE, text);
        set(hwnd, BYTE_COUNT, &format!("{} / 500 bytes", text.len()));
        ui::controls::install(hwnd);
        return 1;
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, STATE) as *const Dialog).as_ref() else {
        return 0;
    };
    match msg {
        WM_COMMAND => {
            let from = SendDlgItemMessageW(hwnd, FROM, CB_GETCURSEL, 0, 0) as usize;
            let to = SendDlgItemMessageW(hwnd, TO, CB_GETCURSEL, 0, 0) as usize;
            match wp as u16 as i32 {
                IDCANCEL => {
                    EndDialog(hwnd, 0);
                }
                SOURCE if (wp >> 16) as u32 == EN_CHANGE => {
                    set(
                        hwnd,
                        BYTE_COUNT,
                        &format!("{} / 500 bytes", read(hwnd).len()),
                    );
                    set(hwnd, RESULT, "");
                }
                FROM | TO if (wp >> 16) as u32 == CBN_SELCHANGE => set(hwnd, RESULT, ""),
                SWAP => {
                    SendDlgItemMessageW(hwnd, FROM, CB_SETCURSEL, to, 0);
                    SendDlgItemMessageW(hwnd, TO, CB_SETCURSEL, from, 0);
                    set(hwnd, RESULT, "");
                }
                IDOK if IsWindowEnabled(GetDlgItem(hwnd, IDOK)) != 0 => {
                    if let Err(message) = start(hwnd, state, from, to) {
                        set(hwnd, RESULT, message);
                    }
                }
                _ => return 0,
            }
        }
        WM_TIMER if wp == TIMER => {
            let Some(rx) = state.pending.take() else {
                return 0;
            };
            let reply = match rx.try_recv() {
                Ok(reply) => reply,
                Err(TryRecvError::Empty) => {
                    state.pending.set(Some(rx));
                    return 1;
                }
                Err(TryRecvError::Disconnected) => Err("Translation stopped unexpectedly."),
            };
            KillTimer(hwnd, TIMER);
            busy(hwnd, false);
            set(hwnd, RESULT, reply.as_deref().unwrap_or_else(|e| *e));
        }
        WM_CLOSE => {
            EndDialog(hwnd, 0);
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, STATE, 0);
            return 0;
        }
        _ => return 0,
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selections_are_untrusted_and_do_not_choose_unlisted_codes() {
        assert_eq!(
            selection(r#"["Bon\u0000jour\u202e","fr-CA"]"#),
            ("Bonjour".into(), 6)
        );
        assert_eq!(selection(r#"[" Hi ","not-a-language"]"#), ("Hi".into(), 0));
        assert_eq!(
            selection(&serde_json::json!(["x".repeat(2049), "en"]).to_string()),
            Default::default()
        );
        assert_eq!(selection("null"), Default::default());
    }
}
