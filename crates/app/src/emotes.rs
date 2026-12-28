//! On-demand native chat emote codes, independent of the page and extensions.
mod bttv;
mod ffz;
mod seventv;

mod request;

use std::{
    cell::{Cell, OnceCell},
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

use ui::dialog::{self, Template};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Controls::EM_LIMITTEXT,
        Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus},
        WindowsAndMessaging::*,
    },
};

const SEARCH: i32 = 100;
const RESULTS: i32 = 101;
const STATUS: i32 = 102;
const COPY: i32 = 103;
const PREVIOUS: i32 = 104;
const NEXT: i32 = 105;
const COPY_LINK: i32 = 106;
const TIMER: usize = 1;
const DWLP_USER: i32 = (2 * size_of::<isize>()) as i32;
const MAX_CODE_BYTES: usize = 128;
const SEARCH_LIMIT: usize = 128;
const PAGE_SIZE: usize = 64;
const CHANNEL_DISCLOSURE: &str =
    "The provider receives your network IP address and the requested channel identifier.";

type Decode<T> = fn(&[u8]) -> serde_json::Result<Vec<T>>;

#[derive(Clone, Copy)]
enum Decoder {
    Codes(Decode<String>),
    BetterTtv(Decode<bttv::Emote>),
}

impl Decoder {
    fn load(self, endpoint: &str, closed: &AtomicBool) -> Reply {
        match self {
            Self::Codes(decode) => {
                let codes = request::get_entries(endpoint, closed, decode)?;
                normalize(codes.into_iter().map(|text| (text, None)), false)
            }
            Self::BetterTtv(decode) => {
                let emotes = request::get_entries(endpoint, closed, decode)?;
                normalize(emotes.into_iter().map(|emote| (emote.code, emote.id)), true)
            }
        }
    }
}

enum Target {
    Global(&'static str),
    Channel {
        prompt: &'static str,
        build_url: fn(&str) -> Option<String>,
    },
    PublicProfile {
        prompt: &'static str,
        build_url: fn(&str) -> Option<String>,
    },
    PublicSet {
        prompt: &'static str,
        build_url: fn(&str) -> Option<String>,
    },
}

struct Catalog {
    label: &'static str,
    target: Target,
    decode: Decoder,
}

const BTTV_CHANNEL: Target = Target::Channel {
    prompt: "Enter the numeric Twitch ID or paste the BetterTTV cached channel link.",
    build_url: bttv::channel_endpoint,
};

static CATALOGS: &[Catalog] = &[
    Catalog {
        label: "BetterTTV · Global",
        target: Target::Global(bttv::API),
        decode: Decoder::BetterTtv(bttv::emotes),
    },
    Catalog {
        label: "FrankerFaceZ · Global",
        target: Target::Global(ffz::API),
        decode: Decoder::Codes(ffz::codes),
    },
    Catalog {
        label: "7TV · Global",
        target: Target::Global(seventv::API),
        decode: Decoder::Codes(seventv::codes),
    },
    Catalog {
        label: "7TV · Channel by Twitch ID",
        target: Target::Channel {
            prompt: "Enter the channel's numeric Twitch ID.",
            build_url: seventv::channel_endpoint,
        },
        decode: Decoder::Codes(seventv::channel_codes),
    },
    Catalog {
        label: "7TV · Channel by Kick user ID",
        target: Target::Channel {
            prompt: "Enter the Kick broadcaster's numeric user ID.",
            build_url: seventv::kick_channel_endpoint,
        },
        decode: Decoder::Codes(seventv::channel_codes),
    },
    Catalog {
        label: "7TV · Twitch set from a 7TV profile",
        target: Target::PublicProfile {
            prompt: "Enter the channel's 7TV profile ID or its HTTPS 7TV profile link.",
            build_url: seventv::profile_endpoint,
        },
        decode: Decoder::Codes(seventv::profile_codes),
    },
    Catalog {
        label: "7TV · Kick set from a 7TV profile",
        target: Target::PublicProfile {
            prompt: "Enter the channel's 7TV profile ID or its HTTPS 7TV profile link.",
            build_url: seventv::profile_endpoint,
        },
        decode: Decoder::Codes(seventv::kick_profile_codes),
    },
    Catalog {
        label: "7TV · Public emote set",
        target: Target::PublicSet {
            prompt: "Enter a public 7TV emote-set ID or paste its HTTPS link.",
            build_url: seventv::set_endpoint,
        },
        decode: Decoder::Codes(seventv::codes),
    },
    Catalog {
        label: "BetterTTV · Channel by Twitch ID",
        target: BTTV_CHANNEL,
        decode: Decoder::BetterTtv(bttv::channel_emotes),
    },
    Catalog {
        label: "BetterTTV · Channel-owned emotes by Twitch ID",
        target: BTTV_CHANNEL,
        decode: Decoder::BetterTtv(bttv::owned_channel_emotes),
    },
    Catalog {
        label: "BetterTTV · Shared channel emotes by Twitch ID",
        target: BTTV_CHANNEL,
        decode: Decoder::BetterTtv(bttv::shared_channel_emotes),
    },
    Catalog {
        label: "BetterTTV · Still-image emotes by Twitch ID",
        target: BTTV_CHANNEL,
        decode: Decoder::BetterTtv(bttv::still_channel_emotes),
    },
    Catalog {
        label: "BetterTTV · YouTube channel",
        target: Target::Channel {
            prompt: "Enter a YouTube channel ID starting with UC or its HTTPS /channel/ link.",
            build_url: bttv::youtube_channel_endpoint,
        },
        decode: Decoder::BetterTtv(bttv::channel_emotes),
    },
    Catalog {
        label: "FrankerFaceZ · Channel by Twitch login or link",
        target: Target::Channel {
            prompt: "Enter a Twitch login or an HTTPS Twitch channel or chat link.",
            build_url: ffz::channel_endpoint,
        },
        decode: Decoder::Codes(ffz::channel_codes),
    },
    Catalog {
        label: "FrankerFaceZ · Channel by Twitch ID",
        target: Target::Channel {
            prompt: "Enter the channel's numeric Twitch ID.",
            build_url: ffz::channel_id_endpoint,
        },
        decode: Decoder::Codes(ffz::channel_codes),
    },
];

pub(crate) fn open(owner: HWND, page_url: &str) {
    let channel = ffz::current_channel_login(page_url);
    let choices: Vec<String> = channel
        .iter()
        .map(|login| format!("FrankerFaceZ · This Twitch channel · {login}"))
        .chain(CATALOGS.iter().map(|catalog| catalog.label.into()))
        .collect();
    let Some(index) = dialog::pick(owner, "Chat emote codes", &choices) else {
        return;
    };
    let index = match (index, channel) {
        (0, Some(login)) => {
            confirm_and_show(
                owner,
                &choices[0],
                ffz::login_endpoint(&login),
                CHANNEL_DISCLOSURE,
                Decoder::Codes(ffz::channel_codes),
            );
            return;
        }
        (index, Some(_)) => index - 1,
        (index, None) => index,
    };
    let Some(catalog) = CATALOGS.get(index) else {
        return;
    };

    let (title, endpoint, disclosure) = match &catalog.target {
        Target::Global(endpoint) => (
            catalog.label.to_owned(),
            (*endpoint).to_owned(),
            "The provider receives your network IP address.",
        ),
        target @ (Target::Channel { prompt, build_url }
        | Target::PublicProfile { prompt, build_url }
        | Target::PublicSet { prompt, build_url }) => {
            let (invalid, disclosure) = match target {
                Target::PublicSet { .. } => (
                    "Invalid emote-set identifier",
                    "The provider receives your network IP address and the requested emote-set identifier.",
                ),
                Target::PublicProfile { .. } => (
                    "Invalid 7TV profile identifier",
                    "7TV receives your network IP address and the requested 7TV profile identifier.",
                ),
                _ => ("Invalid channel identifier", CHANNEL_DISCLOSURE),
            };
            let endpoint = loop {
                let Some(input) = dialog::ask(owner, catalog.label, prompt, "") else {
                    return;
                };
                if let Some(endpoint) = build_url(input.trim()) {
                    break endpoint;
                }
                dialog::info(owner, invalid, prompt);
            };
            let identifier = endpoint.rsplit_once('/').map_or("", |(_, id)| id);
            (
                format!("{} · {identifier}", catalog.label),
                endpoint,
                disclosure,
            )
        }
    };
    confirm_and_show(owner, &title, endpoint, disclosure, catalog.decode);
}

fn confirm_and_show(owner: HWND, title: &str, endpoint: String, disclosure: &str, decode: Decoder) {
    if dialog::confirm(
        owner,
        "Load emote codes?",
        &format!(
            "Astra will request the public emote list at {endpoint}.\n\n{disclosure} Astra sends no sign-in information, page address or search text.",
        ),
    ) {
        show(owner, title, endpoint, decode);
    }
}

struct Code {
    text: Box<str>,
    lowercase: Option<Box<str>>,
    bttv_id: Option<bttv::EmoteId>,
}

impl Code {
    fn search_key(&self) -> &str {
        self.lowercase.as_deref().unwrap_or(&self.text)
    }
}

type Reply = Result<Vec<Code>, &'static str>;

struct Dialog {
    endpoint: String,
    decode: Decoder,
    pending: Cell<Option<Receiver<Reply>>>,
    codes: OnceCell<Vec<Code>>,
    page: Cell<usize>,
    closed: Arc<AtomicBool>,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

fn show(owner: HWND, title: &str, endpoint: String, decode: Decoder) {
    let supports_links = matches!(decode, Decoder::BetterTtv(_));
    let [previous, next, copy, close] = if supports_links {
        [
            [12, 205, 68, 16],
            [85, 205, 59, 16],
            [149, 205, 64, 16],
            [288, 205, 44, 16],
        ]
    } else {
        [
            [12, 205, 75, 16],
            [93, 205, 75, 16],
            [174, 205, 96, 16],
            [276, 205, 56, 16],
        ]
    };
    let mut template = Template::new(title, 344, 230);
    template.add(
        0x82,
        u16::MAX,
        0,
        0,
        [12, 11, 320, 22],
        if supports_links {
            "Copy a code for chat or a link to the emote's BetterTTV page. Display in chat depends on the chat client."
        } else {
            "Copy an emote code to paste into chat. Display depends on the chat client."
        },
    );
    template.add(0x82, u16::MAX, 0, 0, [12, 38, 320, 10], "&Search codes");
    template.add(
        0x81,
        SEARCH as u16,
        WS_TABSTOP | WS_DISABLED | ES_AUTOHSCROLL as u32,
        WS_EX_CLIENTEDGE,
        [12, 50, 320, 16],
        "",
    );
    template.add(0x82, u16::MAX, 0, 0, [12, 72, 320, 10], "&Emote codes");
    template.add(
        0x83,
        RESULTS as u16,
        WS_TABSTOP | WS_DISABLED | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
        WS_EX_CLIENTEDGE,
        [12, 84, 320, 100],
        "",
    );
    template.add(
        0x82,
        STATUS as u16,
        0,
        0,
        [12, 189, 320, 12],
        "Loading emote codes…",
    );
    template.add(
        0x80,
        PREVIOUS as u16,
        WS_TABSTOP | WS_DISABLED,
        0,
        previous,
        "&Previous page",
    );
    template.add(
        0x80,
        NEXT as u16,
        WS_TABSTOP | WS_DISABLED,
        0,
        next,
        "&Next page",
    );
    template.add(
        0x80,
        COPY as u16,
        WS_TABSTOP | WS_DISABLED | BS_DEFPUSHBUTTON as u32,
        0,
        copy,
        "&Copy code",
    );
    if supports_links {
        template.add(
            0x80,
            COPY_LINK as u16,
            WS_TABSTOP | WS_DISABLED,
            0,
            [218, 205, 65, 16],
            "Copy &link",
        );
    }
    template.add(0x80, IDCANCEL as u16, WS_TABSTOP, 0, close, "Close");

    let state = Dialog {
        endpoint,
        decode,
        pending: Cell::new(None),
        codes: OnceCell::new(),
        page: Cell::new(0),
        closed: Arc::new(AtomicBool::new(false)),
    };
    // The modal dialog is destroyed before this stack-owned state is dropped.
    unsafe {
        template.show_custom(
            owner,
            Some(dialog_proc),
            (&state as *const Dialog) as LPARAM,
        )
    };
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct RequestSlot;

impl Drop for RequestSlot {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

unsafe fn start(hwnd: HWND, state: &Dialog) -> Result<(), &'static str> {
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return Err("An emote list is already loading. Try again shortly.");
    }
    let slot = RequestSlot;
    if SetTimer(hwnd, TIMER, 100, None) == 0 {
        return Err("Could not load the emote list.");
    }

    let endpoint = state.endpoint.clone();
    let decode = state.decode;
    let closed = state.closed.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("twitch-emotes".into())
        .spawn(move || {
            let reply = decode.load(&endpoint, &closed);
            drop(slot);
            let _ = tx.send(reply);
        });
    if worker.is_err() {
        KillTimer(hwnd, TIMER);
        return Err("Could not start loading the emote list.");
    }
    state.pending.set(Some(rx));
    Ok(())
}

fn normalize(
    entries: impl Iterator<Item = (String, Option<bttv::EmoteId>)>,
    preserve_duplicate_order: bool,
) -> Reply {
    let mut codes: Vec<_> = entries
        .filter(|(code, _)| {
            !code.is_empty()
                && code.len() <= MAX_CODE_BYTES
                && !code.starts_with(['/', '.'])
                && !code.chars().any(|c| {
                    c.is_control()
                        || c.is_whitespace()
                        || matches!(
                            c,
                            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                                | '\u{2066}'..='\u{2069}' | '\u{feff}'
                        )
                })
        })
        .map(|(text, bttv_id)| {
            let lowercase = (!text.is_ascii()
                || text.bytes().any(|byte| byte.is_ascii_uppercase()))
            .then(|| text.to_lowercase().into_boxed_str());
            Code {
                text: text.into_boxed_str(),
                lowercase,
                bttv_id,
            }
        })
        .collect();
    if codes.is_empty() {
        return Err("The provider returned no usable emote codes.");
    }
    let compare = |a: &Code, b: &Code| a.search_key().cmp(b.search_key()).then(a.text.cmp(&b.text));
    if preserve_duplicate_order {
        // For an exact alias collision, keep the first record (owned before shared).
        codes.sort_by(compare);
    } else {
        codes.sort_unstable_by(compare);
    }
    codes.dedup_by(|a, b| a.text == b.text);
    Ok(codes)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe fn set_status(hwnd: HWND, text: &str) {
    SetDlgItemTextW(hwnd, STATUS, wide(text).as_ptr());
}

unsafe fn selected(hwnd: HWND, state: &Dialog) -> Option<&Code> {
    let row = SendDlgItemMessageW(hwnd, RESULTS, LB_GETCURSEL, 0, 0);
    if row < 0 {
        return None;
    }
    let index = SendDlgItemMessageW(hwnd, RESULTS, LB_GETITEMDATA, row as usize, 0);
    state.codes.get()?.get(index as usize)
}

unsafe fn update_copy_actions(hwnd: HWND, code: Option<&Code>) {
    EnableWindow(GetDlgItem(hwnd, COPY), code.is_some().into());
    let copy_link = GetDlgItem(hwnd, COPY_LINK);
    if !copy_link.is_null() {
        EnableWindow(
            copy_link,
            code.is_some_and(|code| code.bttv_id.is_some()).into(),
        );
    }
}

unsafe fn copy_selection(hwnd: HWND, value: &str, success: &str) {
    if crate::platform::copy(hwnd, value) {
        set_status(hwnd, success);
    } else {
        set_status(hwnd, "The clipboard is unavailable. Try again.");
    }
}

unsafe fn refresh(hwnd: HWND, state: &Dialog, page: usize) {
    let Some(codes) = state.codes.get() else {
        return;
    };
    let mut buf = [0; SEARCH_LIMIT + 1];
    let len = GetDlgItemTextW(hwnd, SEARCH, buf.as_mut_ptr(), buf.len() as i32) as usize;
    let input = String::from_utf16_lossy(&buf[..len]);
    let query = input.trim().to_lowercase();
    SendDlgItemMessageW(hwnd, RESULTS, LB_RESETCONTENT, 0, 0);
    update_copy_actions(hwnd, None);
    EnableWindow(GetDlgItem(hwnd, PREVIOUS), (page > 0).into());
    EnableWindow(GetDlgItem(hwnd, NEXT), 0);
    state.page.set(page);

    let first = page * PAGE_SIZE;
    let mut match_count = 0;
    let mut shown = 0;
    let mut text = [0; MAX_CODE_BYTES + 1];
    for (index, code) in codes
        .iter()
        .enumerate()
        .filter(|(_, code)| code.search_key().contains(&query))
    {
        let position = match_count;
        match_count += 1;
        if !(first..first + PAGE_SIZE).contains(&position) {
            continue;
        }
        for (slot, unit) in text.iter_mut().zip(code.text.encode_utf16().chain([0])) {
            *slot = unit;
        }
        let row = SendDlgItemMessageW(hwnd, RESULTS, LB_ADDSTRING, 0, text.as_ptr() as LPARAM);
        if row < 0 {
            set_status(
                hwnd,
                "Could not display all matching codes. Narrow the search.",
            );
            return;
        }
        if SendDlgItemMessageW(hwnd, RESULTS, LB_SETITEMDATA, row as usize, index as LPARAM) < 0 {
            SendDlgItemMessageW(hwnd, RESULTS, LB_DELETESTRING, row as usize, 0);
            set_status(
                hwnd,
                "Could not display all matching codes. Narrow the search.",
            );
            return;
        }
        shown += 1;
    }
    EnableWindow(GetDlgItem(hwnd, NEXT), (first + shown < match_count).into());
    if match_count == 1 {
        SendDlgItemMessageW(hwnd, RESULTS, LB_SETCURSEL, 0, 0);
        update_copy_actions(hwnd, selected(hwnd, state));
    }
    let status = if match_count == 0 {
        "No matching emote codes.".into()
    } else if match_count <= PAGE_SIZE {
        format!("{match_count} of {} codes", codes.len())
    } else {
        format!("{}–{} of {match_count} matches", first + 1, first + shown)
    };
    set_status(hwnd, &status);
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, DWLP_USER, lp);
        SendDlgItemMessageW(hwnd, SEARCH, EM_LIMITTEXT, SEARCH_LIMIT, 0);
        if let Err(error) = start(hwnd, &*(lp as *const Dialog)) {
            set_status(hwnd, error);
        }
        return 1;
    }

    let Some(state) = (GetWindowLongPtrW(hwnd, DWLP_USER) as *const Dialog).as_ref() else {
        return 0;
    };
    match msg {
        WM_COMMAND => match wp as u16 as i32 {
            IDCANCEL => {
                EndDialog(hwnd, 0);
            }
            SEARCH if (wp >> 16) as u32 == EN_CHANGE => {
                refresh(hwnd, state, 0);
            }
            id @ (PREVIOUS | NEXT)
                if (wp >> 16) as u32 == BN_CLICKED
                    && IsWindowEnabled(GetDlgItem(hwnd, id)) != 0 =>
            {
                let page = state.page.get();
                let page = if id == NEXT { page + 1 } else { page - 1 };
                refresh(hwnd, state, page);
            }
            RESULTS if (wp >> 16) as u32 == LBN_SELCHANGE => {
                update_copy_actions(hwnd, selected(hwnd, state));
            }
            id @ (COPY | COPY_LINK)
                if (wp >> 16) as u32 == BN_CLICKED
                    && IsWindowEnabled(GetDlgItem(hwnd, id)) != 0 =>
            {
                if let Some(code) = selected(hwnd, state) {
                    if id == COPY {
                        copy_selection(hwnd, &code.text, "Emote code copied.");
                    } else if let Some(emote_id) = code.bttv_id {
                        copy_selection(hwnd, &emote_id.page_url(), "BetterTTV emote link copied.");
                    }
                }
            }
            _ => return 0,
        },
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
                Err(TryRecvError::Disconnected) => Err("Loading stopped unexpectedly."),
            };
            KillTimer(hwnd, TIMER);
            match reply {
                Ok(codes) => {
                    state.codes.get_or_init(|| codes);
                    for id in [SEARCH, RESULTS] {
                        EnableWindow(GetDlgItem(hwnd, id), 1);
                    }
                    refresh(hwnd, state, 0);
                    SetFocus(GetDlgItem(hwnd, SEARCH));
                }
                Err(error) => set_status(hwnd, error),
            }
        }
        WM_CLOSE => {
            EndDialog(hwnd, 0);
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, DWLP_USER, 0);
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
    fn betterttv_link_stays_with_the_owned_alias_after_sorting_and_deduplication() {
        let emotes = bttv::channel_emotes(
            br#"{
            "sharedEmotes":[
                {"code":"ChatCode","id":"bbbbbbbbbbbbbbbbbbbbbbbb"},
                {"code":"Another"}
            ],
            "channelEmotes":[{"code":"ChatCode","id":"aaaaaaaaaaaaaaaaaaaaaaaa"}]
        }"#,
        )
        .unwrap();
        let codes =
            normalize(emotes.into_iter().map(|emote| (emote.code, emote.id)), true).unwrap();
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0].text.as_ref(), "Another");
        assert!(codes[0].bttv_id.is_none());
        assert_eq!(codes[1].text.as_ref(), "ChatCode");
        assert_eq!(
            codes[1].bttv_id.unwrap().page_url(),
            "https://betterttv.com/emotes/aaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }
}
