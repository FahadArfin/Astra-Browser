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
    BetterTtv(Decode<bttv::Emote>),
    FrankerFaceZ(Decode<ffz::Emote>),
    SevenTv(Decode<seventv::Emote>),
}

impl Decoder {
    fn load(self, endpoint: &str, closed: &AtomicBool) -> Reply {
        match self {
            Self::BetterTtv(decode) => {
                let emotes = request::get_json(endpoint, closed, decode)?;
                normalize(
                    emotes
                        .into_iter()
                        .map(|emote| (emote.code, emote.id.map(EmoteLink::BetterTtv))),
                )
            }
            Self::FrankerFaceZ(decode) => {
                let emotes = request::get_json(endpoint, closed, decode)?;
                normalize(
                    emotes
                        .into_iter()
                        .map(|emote| (emote.code, emote.id.map(EmoteLink::FrankerFaceZ))),
                )
            }
            Self::SevenTv(decode) => {
                let emotes = request::get_json(endpoint, closed, decode)?;
                normalize(
                    emotes
                        .into_iter()
                        .map(|emote| (emote.code, emote.id.map(EmoteLink::SevenTv))),
                )
            }
        }
    }
}

enum Target {
    Global(&'static str),
    TwitchChannel(TwitchProvider),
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

#[derive(Clone, Copy)]
enum TwitchProvider {
    BetterTtv,
    SevenTv,
}

impl TwitchProvider {
    fn name(self) -> &'static str {
        match self {
            Self::BetterTtv => "BetterTTV",
            Self::SevenTv => "7TV",
        }
    }

    fn channel_api(self) -> &'static str {
        match self {
            Self::BetterTtv => bttv::CHANNEL_API,
            Self::SevenTv => seventv::CHANNEL_API,
        }
    }

    fn direct_endpoint(self, input: &str) -> Option<String> {
        match self {
            Self::BetterTtv => bttv::channel_endpoint(input),
            Self::SevenTv => seventv::channel_endpoint(input),
        }
    }

    fn endpoint_from_ffz_room(
        self,
        body: &[u8],
        login: &str,
    ) -> serde_json::Result<Option<String>> {
        let id = ffz::twitch_id_from_room(body, login)?;
        Ok(id.map(|id| format!("{}{id}", self.channel_api())))
    }
}

struct Catalog {
    label: &'static str,
    target: Target,
    decode: Decoder,
}

static CATALOGS: &[Catalog] = &[
    Catalog {
        label: "BetterTTV · Global",
        target: Target::Global(bttv::API),
        decode: Decoder::BetterTtv(bttv::emotes),
    },
    Catalog {
        label: "FrankerFaceZ · Global",
        target: Target::Global(ffz::API),
        decode: Decoder::FrankerFaceZ(ffz::emotes),
    },
    Catalog {
        label: "7TV · Global",
        target: Target::Global(seventv::API),
        decode: Decoder::SevenTv(seventv::emotes),
    },
    Catalog {
        label: "7TV · Twitch channel",
        target: Target::TwitchChannel(TwitchProvider::SevenTv),
        decode: Decoder::SevenTv(seventv::channel_emotes),
    },
    Catalog {
        label: "7TV · Channel by Kick user ID",
        target: Target::Channel {
            prompt: "Enter the Kick broadcaster's numeric user ID.",
            build_url: seventv::kick_channel_endpoint,
        },
        decode: Decoder::SevenTv(seventv::channel_emotes),
    },
    Catalog {
        label: "7TV · Twitch set from a 7TV profile",
        target: Target::PublicProfile {
            prompt: "Enter the channel's 7TV profile ID or its HTTPS 7TV profile link.",
            build_url: seventv::profile_endpoint,
        },
        decode: Decoder::SevenTv(seventv::profile_emotes),
    },
    Catalog {
        label: "7TV · Kick set from a 7TV profile",
        target: Target::PublicProfile {
            prompt: "Enter the channel's 7TV profile ID or its HTTPS 7TV profile link.",
            build_url: seventv::profile_endpoint,
        },
        decode: Decoder::SevenTv(seventv::kick_profile_emotes),
    },
    Catalog {
        label: "7TV · Public emote set",
        target: Target::PublicSet {
            prompt: "Enter a public 7TV emote-set ID or paste its HTTPS link.",
            build_url: seventv::set_endpoint,
        },
        decode: Decoder::SevenTv(seventv::emotes),
    },
    Catalog {
        label: "BetterTTV · Twitch channel",
        target: Target::TwitchChannel(TwitchProvider::BetterTtv),
        decode: Decoder::BetterTtv(bttv::channel_emotes),
    },
    Catalog {
        label: "BetterTTV · Channel-owned Twitch emotes",
        target: Target::TwitchChannel(TwitchProvider::BetterTtv),
        decode: Decoder::BetterTtv(bttv::owned_channel_emotes),
    },
    Catalog {
        label: "BetterTTV · Shared Twitch channel emotes",
        target: Target::TwitchChannel(TwitchProvider::BetterTtv),
        decode: Decoder::BetterTtv(bttv::shared_channel_emotes),
    },
    Catalog {
        label: "BetterTTV · Still-image Twitch emotes",
        target: Target::TwitchChannel(TwitchProvider::BetterTtv),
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
        decode: Decoder::FrankerFaceZ(ffz::channel_emotes),
    },
    Catalog {
        label: "FrankerFaceZ · Channel by Twitch ID",
        target: Target::Channel {
            prompt: "Enter the channel's numeric Twitch ID.",
            build_url: ffz::channel_id_endpoint,
        },
        decode: Decoder::FrankerFaceZ(ffz::channel_emotes),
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
    let index = match (index, channel.as_deref()) {
        (0, Some(login)) => {
            confirm_and_show(
                owner,
                &choices[0],
                Endpoint::Direct(ffz::login_endpoint(login)),
                CHANNEL_DISCLOSURE,
                Decoder::FrankerFaceZ(ffz::channel_emotes),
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
        Target::TwitchChannel(provider) => {
            open_twitch_channel(owner, catalog, *provider, channel.as_deref());
            return;
        }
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
    confirm_and_show(
        owner,
        &title,
        Endpoint::Direct(endpoint),
        disclosure,
        catalog.decode,
    );
}

#[derive(Clone)]
enum Endpoint {
    Direct(String),
    ViaFrankerFaceZ {
        room_url: String,
        provider: TwitchProvider,
    },
}

impl Endpoint {
    fn twitch_channel(input: &str, provider: TwitchProvider) -> Option<Self> {
        if let Some(url) = provider.direct_endpoint(input) {
            return Some(Self::Direct(url));
        }
        // Invalid decimal IDs should not become login lookups. @ also permits numeric logins.
        if input.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let room_url = ffz::channel_endpoint(input)?;
        Some(Self::ViaFrankerFaceZ { room_url, provider })
    }

    fn url(&self) -> &str {
        match self {
            Self::Direct(url) | Self::ViaFrankerFaceZ { room_url: url, .. } => url,
        }
    }

    fn identifier(&self) -> &str {
        self.url().rsplit_once('/').map_or("", |(_, id)| id)
    }

    fn load(self, decode: Decoder, closed: &AtomicBool) -> Reply {
        let endpoint = match self {
            Self::Direct(url) => url,
            Self::ViaFrankerFaceZ {
                ref room_url,
                provider,
            } => {
                let login = self.identifier();
                request::get_json(room_url, closed, |body| {
                    provider.endpoint_from_ffz_room(body, login)
                })
                .map_err(|_| "FrankerFaceZ lookup failed. Try the numeric Twitch ID.")?
                .ok_or("No matching Twitch channel. Try the numeric Twitch ID.")?
            }
        };
        decode.load(&endpoint, closed)
    }

    fn explanation(&self, disclosure: &str) -> String {
        match self {
            Self::Direct(endpoint) => format!(
                "Astra will request the public emote list at {endpoint}.\n\n{disclosure} Astra sends no sign-in information, page address or search text.",
            ),
            Self::ViaFrankerFaceZ { room_url, provider } => format!(
                "Astra will look up the Twitch channel at {room_url}, then request its emotes at {}<numeric Twitch ID>.\n\nFrankerFaceZ receives your network IP address and the Twitch login. {} receives your network IP address and the numeric Twitch ID. Astra sends no sign-in information, page address or search text.",
                provider.channel_api(),
                provider.name(),
            ),
        }
    }
}

fn open_twitch_channel(
    owner: HWND,
    catalog: &Catalog,
    provider: TwitchProvider,
    suggested_login: Option<&str>,
) {
    let prompt = match provider {
        TwitchProvider::BetterTtv => "Enter a Twitch login or channel link, a numeric Twitch ID, or a BetterTTV cached channel link.",
        TwitchProvider::SevenTv => "Enter a Twitch login, an HTTPS Twitch channel or chat link, or a numeric Twitch ID.",
    };
    let suggested_input = suggested_login.map_or_else(String::new, |login| format!("@{login}"));
    let endpoint = loop {
        let Some(input) = dialog::ask(owner, catalog.label, prompt, &suggested_input) else {
            return;
        };
        if let Some(endpoint) = Endpoint::twitch_channel(input.trim(), provider) {
            break endpoint;
        }
        dialog::info(owner, "Invalid Twitch channel", prompt);
    };
    let title = format!("{} · {}", catalog.label, endpoint.identifier());
    confirm_and_show(owner, &title, endpoint, CHANNEL_DISCLOSURE, catalog.decode);
}

fn confirm_and_show(
    owner: HWND,
    title: &str,
    endpoint: Endpoint,
    disclosure: &str,
    decode: Decoder,
) {
    let explanation = endpoint.explanation(disclosure);
    if dialog::confirm(owner, "Load emote codes?", &explanation) {
        show(owner, title, endpoint, decode);
    }
}

struct Code {
    text: Box<str>,
    lowercase: Option<Box<str>>,
    link: Option<EmoteLink>,
}

impl Code {
    fn search_key(&self) -> &str {
        self.lowercase.as_deref().unwrap_or(&self.text)
    }
}

#[derive(Clone, Copy)]
enum EmoteLink {
    BetterTtv(bttv::EmoteId),
    FrankerFaceZ(ffz::EmoteId),
    SevenTv(seventv::EmoteId),
}

impl EmoteLink {
    fn page_url(self, code: &str) -> String {
        match self {
            Self::BetterTtv(id) => id.page_url(),
            Self::FrankerFaceZ(id) => id.page_url(code),
            Self::SevenTv(id) => id.page_url(),
        }
    }
}

type Reply = Result<Vec<Code>, &'static str>;

struct Dialog {
    endpoint: Endpoint,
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

fn show(owner: HWND, title: &str, endpoint: Endpoint, decode: Decoder) {
    let mut template = Template::new(title, 344, 230);
    template.add(
        0x82,
        u16::MAX,
        0,
        0,
        [12, 11, 320, 22],
        "Copy a code for chat or a link to the emote's provider page. Display in chat depends on the chat client.",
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
        [12, 205, 68, 16],
        "&Previous page",
    );
    template.add(
        0x80,
        NEXT as u16,
        WS_TABSTOP | WS_DISABLED,
        0,
        [85, 205, 59, 16],
        "&Next page",
    );
    template.add(
        0x80,
        COPY as u16,
        WS_TABSTOP | WS_DISABLED | BS_DEFPUSHBUTTON as u32,
        0,
        [149, 205, 64, 16],
        "&Copy code",
    );
    template.add(
        0x80,
        COPY_LINK as u16,
        WS_TABSTOP | WS_DISABLED,
        0,
        [218, 205, 65, 16],
        "Copy &link",
    );
    template.add(
        0x80,
        IDCANCEL as u16,
        WS_TABSTOP,
        0,
        [288, 205, 44, 16],
        "Close",
    );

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
            let reply = endpoint.load(decode, &closed);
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

fn normalize(entries: impl Iterator<Item = (String, Option<EmoteLink>)>) -> Reply {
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
        .map(|(text, link)| {
            let lowercase = (!text.is_ascii()
                || text.bytes().any(|byte| byte.is_ascii_uppercase()))
            .then(|| text.to_lowercase().into_boxed_str());
            Code {
                text: text.into_boxed_str(),
                lowercase,
                link,
            }
        })
        .collect();
    if codes.is_empty() {
        return Err("The provider returned no usable emote codes.");
    }
    // Keep the first record for exact alias collisions (owned before shared for BetterTTV).
    codes.sort_by(|a, b| a.search_key().cmp(b.search_key()).then(a.text.cmp(&b.text)));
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
    EnableWindow(
        GetDlgItem(hwnd, COPY_LINK),
        code.is_some_and(|code| code.link.is_some()).into(),
    );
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
                    } else if let Some(link) = code.link {
                        copy_selection(hwnd, &link.page_url(&code.text), "Emote link copied.");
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
    fn betterttv_channel_input_selects_the_disclosed_provider_route() {
        let provider = TwitchProvider::BetterTtv;
        let numeric_endpoint = "https://api.betterttv.net/3/cached/users/twitch/42";
        for input in ["0042", numeric_endpoint] {
            assert!(matches!(
                Endpoint::twitch_channel(input, provider),
                Some(Endpoint::Direct(url)) if url == numeric_endpoint
            ));
        }
        for input in [
            "@Example_Channel",
            "https://www.twitch.tv/popout/Example_Channel/chat?popout=1",
        ] {
            assert!(matches!(
                Endpoint::twitch_channel(input, provider),
                Some(Endpoint::ViaFrankerFaceZ { room_url, provider: TwitchProvider::BetterTtv })
                    if room_url == "https://api.frankerfacez.com/v1/room/example_channel"
            ));
        }
        assert!(matches!(
            Endpoint::twitch_channel("@42", provider),
            Some(Endpoint::ViaFrankerFaceZ { room_url, provider: TwitchProvider::BetterTtv })
                if room_url == "https://api.frankerfacez.com/v1/room/42"
        ));
        for invalid in [
            "0",
            "18446744073709551616",
            "https://www.twitch.tv.example.com/example_channel",
            "https://api.betterttv.net/3/cached/users/twitch/42?login=example",
        ] {
            assert!(
                Endpoint::twitch_channel(invalid, provider).is_none(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn seventv_twitch_input_discloses_exactly_the_selected_lookup() {
        let provider = TwitchProvider::SevenTv;
        let numeric_url = "https://7tv.io/v3/users/twitch/42";
        let numeric = Endpoint::twitch_channel("00042", provider).unwrap();
        assert!(matches!(&numeric, Endpoint::Direct(url) if url == numeric_url));
        let consent = numeric.explanation(CHANNEL_DISCLOSURE);
        assert!(consent.contains(numeric_url));
        assert!(!consent.contains("FrankerFaceZ"));

        for input in [
            "Example_Channel",
            "@Example_Channel",
            "https://www.twitch.tv/popout/Example_Channel/chat?tracking=private#fragment",
        ] {
            let endpoint = Endpoint::twitch_channel(input, provider).unwrap();
            assert!(matches!(
                &endpoint,
                Endpoint::ViaFrankerFaceZ { room_url, provider: TwitchProvider::SevenTv }
                    if room_url == "https://api.frankerfacez.com/v1/room/example_channel"
            ));
            let consent = endpoint.explanation(CHANNEL_DISCLOSURE);
            assert!(consent.contains("https://api.frankerfacez.com/v1/room/example_channel"));
            assert!(consent.contains("https://7tv.io/v3/users/twitch/<numeric Twitch ID>"));
            assert!(consent
                .contains("FrankerFaceZ receives your network IP address and the Twitch login."));
            assert!(
                consent.contains("7TV receives your network IP address and the numeric Twitch ID.")
            );
            for excluded in ["BetterTTV", "tracking", "private", "fragment"] {
                assert!(!consent.contains(excluded));
            }
        }
        assert_eq!(
            Endpoint::twitch_channel("@42", provider).unwrap().url(),
            "https://api.frankerfacez.com/v1/room/42"
        );
        for input in [
            "0",
            "18446744073709551616",
            "http://twitch.tv/example_channel",
            "https://twitch.tv.example/example_channel",
            "https://user:secret@twitch.tv/example_channel",
            "https://twitch.tv:8443/example_channel",
        ] {
            assert!(
                Endpoint::twitch_channel(input, provider).is_none(),
                "{input}"
            );
        }
    }

    #[test]
    fn shared_room_resolution_routes_only_the_numeric_id_to_the_chosen_provider() {
        let room = br#"{"room":{"id":"Example_Channel","twitch_id":"00042"}}"#;
        for (provider, expected) in [
            (TwitchProvider::SevenTv, "https://7tv.io/v3/users/twitch/42"),
            (
                TwitchProvider::BetterTtv,
                "https://api.betterttv.net/3/cached/users/twitch/42",
            ),
        ] {
            assert_eq!(
                provider
                    .endpoint_from_ffz_room(room, "example_channel")
                    .unwrap()
                    .as_deref(),
                Some(expected)
            );
            assert!(provider
                .endpoint_from_ffz_room(room, "different_channel")
                .unwrap()
                .is_none());
        }
    }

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
        let codes = normalize(
            emotes
                .into_iter()
                .map(|emote| (emote.code, emote.id.map(EmoteLink::BetterTtv))),
        )
        .unwrap();
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0].text.as_ref(), "Another");
        assert!(codes[0].link.is_none());
        assert_eq!(codes[1].text.as_ref(), "ChatCode");
        assert_eq!(
            codes[1].link.unwrap().page_url(&codes[1].text),
            "https://betterttv.com/emotes/aaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn seventv_keeps_distinct_active_aliases_and_the_first_link_on_exact_collisions() {
        let emotes = seventv::emotes(
            br#"{"emotes":[
                {"name":"Zed","id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"},
                {"name":"Alias","id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","data":{"name":"Canonical"}},
                {"name":"Alias","id":"a0a115d3ae3bdf669d182b30"},
                {"name":"alias"},
                {"name":"/ban","id":"a0a115d3ae3bdf669d182b30"}
            ]}"#,
        )
        .unwrap();
        let codes = normalize(
            emotes
                .into_iter()
                .map(|emote| (emote.code, emote.id.map(EmoteLink::SevenTv))),
        )
        .unwrap();
        let names: Vec<_> = codes.iter().map(|row| row.text.as_ref()).collect();
        assert_eq!(names, ["Alias", "alias", "Zed"]);
        let expected = "https://7tv.app/emotes/01ARZ3NDEKTSV4RRFFQ69G5FAV";
        for row in [&codes[0], &codes[2]] {
            assert_eq!(row.link.unwrap().page_url(&row.text), expected);
        }
        assert!(codes[1].link.is_none());
    }

    #[test]
    fn frankerfacez_picker_keeps_declared_alias_order_and_optional_links() {
        let emotes = ffz::emotes(
            br#"{
                "default_sets":[8,3],
                "sets":{
                    "3":{"emoticons":[{"name":"Caster\\..\\%2F","id":91,"hidden":false}]},
                    "8":{"emoticons":[
                        {"name":"Caster\\..\\%2F","id":18446744073709551615,"hidden":false},
                        {"name":"CodeOnly","id":{"value":42},"hidden":false}
                    ]}
                }
            }"#,
        )
        .unwrap();
        let codes = normalize(
            emotes
                .into_iter()
                .map(|emote| (emote.code, emote.id.map(EmoteLink::FrankerFaceZ))),
        )
        .unwrap();

        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0].text.as_ref(), r"Caster\..\%2F");
        assert_eq!(
            codes[0].link.unwrap().page_url(&codes[0].text),
            "https://www.frankerfacez.com/emoticon/18446744073709551615-Caster%5C..%5C%252F"
        );
        assert_eq!(codes[1].text.as_ref(), "CodeOnly");
        assert!(codes[1].link.is_none());
    }
}
