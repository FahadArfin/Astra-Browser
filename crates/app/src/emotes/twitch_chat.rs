//! Per-document rendering of consented public emote catalogs in Twitch popouts.
use super::{bttv, ffz, request, valid_code};
use engine::DocumentStamp;
use std::{
    cell::Cell,
    collections::BTreeMap,
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use ui::dialog::{self, Template};
use url::Url;
use webview2_com::{ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2};
use windows::core::HSTRING;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::*,
};

const TITLE: &str = "Emote images in Twitch chat";
const CHAT_CHANGED: &str = "The Twitch chat page changed. Open Streaming tools again.";
const SCRIPT_FAILED: &str = "Could not update emote rendering in this Twitch chat.";
const MAX_ENTRIES: usize = 4_096;
const TIMER: usize = 1;
const DWLP_USER: i32 = (2 * size_of::<isize>()) as i32;
const RENDERER: &str = include_str!("twitch_chat/render.js");

type Catalog = Vec<(String, String)>;
type Reply<T> = Result<T, &'static str>;

struct Provider {
    name: &'static str,
    id: &'static str,
    network: &'static str,
    load: fn(&str, &AtomicBool) -> Reply<Catalog>,
}

const PROVIDERS: &[Provider] = &[Provider {
    name: "BetterTTV",
    id: "bttv",
    network: "FrankerFaceZ receives your IP address and the Twitch login to look up the channel ID. BetterTTV receives your IP address and that ID to load public catalogs. The BetterTTV image server receives your IP address and matched emote IDs. Your browser can include cookies for that image server. The image request omits the page address.",
    load: load_bttv,
}, Provider {
    name: "7TV",
    id: "seventv",
    network: "FrankerFaceZ receives your IP address and the Twitch login to look up the channel ID. 7TV receives your IP address and that ID to load public catalogs. The 7TV image server receives your IP address, the Twitch origin and matched emote IDs.",
    load: super::seventv_chat::load,
}];

struct Popout {
    path: String,
    login: String,
}

fn popout(address: &str) -> Option<Popout> {
    let url = Url::parse(address).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("www.twitch.tv")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let login = url.path().strip_prefix("/popout/")?.strip_suffix("/chat")?;
    if login.is_empty()
        || login.len() > 25
        || !login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    Some(Popout {
        path: url.path().to_owned(),
        login: login.to_ascii_lowercase(),
    })
}

pub(crate) fn available(address: &str) -> bool {
    popout(address).is_some()
}

pub(crate) fn open(owner: HWND, core: &ICoreWebView2, document: &DocumentStamp, address: &str) {
    let Some(chat) = popout(address) else {
        return;
    };
    let mut choices: Vec<_> = PROVIDERS
        .iter()
        .map(|provider| format!("Show still {} emotes in this popout", provider.name))
        .collect();
    choices.push("Turn off Astra emote images".to_owned());
    let Some(choice) = dialog::pick(owner, TITLE, &choices) else {
        return;
    };
    let update = match PROVIDERS.get(choice) {
        Some(provider) => {
            let disclosure = format!(
                "Show still {} emotes in #{} until you leave this chat page or restore plain text?\n\n{}",
                provider.name, chat.login, provider.network,
            );
            if !dialog::confirm(owner, TITLE, &disclosure) || !document.is_current() {
                return;
            }
            match load(owner, provider, document, chat.login) {
                Some(Ok(entries)) => Some((provider.id, entries)),
                Some(Err(error)) => {
                    dialog::info(owner, TITLE, error);
                    return;
                }
                None => return,
            }
        }
        None => None,
    };
    if let Some(result) = render(owner, core, document, &chat.path, update) {
        match result {
            Ok(message) | Err(message) => dialog::info(owner, TITLE, message),
        }
    }
}

fn load_bttv(login: &str, closed: &AtomicBool) -> Reply<Catalog> {
    let id = request::get_json(&ffz::login_endpoint(login), closed, |body| {
        ffz::twitch_id_from_room(body, login)
    })?
    .ok_or("FrankerFaceZ could not resolve this Twitch channel for BetterTTV.")?;
    let channel = request::get_optional_json(
        &format!("{}{id}", bttv::CHANNEL_API),
        closed,
        bttv::render_channel_emotes,
    )?
    .unwrap_or_default();
    let globals = request::get_json(bttv::API, closed, bttv::render_global_emotes)?;
    let mut unique = BTreeMap::new();
    for emote in channel.into_iter().chain(globals).take(MAX_ENTRIES) {
        if valid_code(&emote.code) {
            unique.entry(emote.code).or_insert(emote.id);
        }
    }
    let entries: Catalog = unique
        .into_iter()
        .filter_map(|(code, id)| Some((code, id?.image_url())))
        .collect();
    if entries.is_empty() {
        return Err("BetterTTV returned no still emotes for this chat.");
    }
    Ok(entries)
}

fn load(
    owner: HWND,
    provider: &Provider,
    document: &DocumentStamp,
    login: String,
) -> Option<Reply<Catalog>> {
    if super::ACTIVE.swap(true, Ordering::AcqRel) {
        return Some(Err("An emote list is already loading. Try again shortly."));
    }
    let slot = super::RequestSlot;
    let closed = Arc::new(AtomicBool::new(false));
    let worker_closed = closed.clone();
    let load = provider.load;
    let (sender, receiver) = mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("twitch-chat-emotes".into())
        .spawn(move || {
            let reply = load(&login, &worker_closed);
            drop(slot);
            let _ = sender.send(reply);
        })
        .is_err()
    {
        return Some(Err("Could not start loading the public emote catalog."));
    }
    let result = wait(
        owner,
        document,
        &receiver,
        "Loading the public emote catalog…",
        Duration::from_secs(50),
        true,
    );
    closed.store(true, Ordering::Release);
    result
}

fn render(
    owner: HWND,
    core: &ICoreWebView2,
    document: &DocumentStamp,
    path: &str,
    update: Option<(&str, Catalog)>,
) -> Option<Reply<&'static str>> {
    if !document.is_current() {
        return Some(Err(CHAT_CHANGED));
    }
    let args = serde_json::to_string(&(path, update)).ok()?;
    let script = HSTRING::from(format!("({RENDERER})({args})"));
    let (sender, receiver) = mpsc::sync_channel(1);
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
        let reply = match (status.is_ok(), result.as_str()) {
            (true, "\"enabled\"") => Ok("Emote images are on for this Twitch chat page."),
            (true, "\"disabled\"") => Ok("Astra emote images are off for this Twitch chat page."),
            (true, "\"unready\"") => Err("Wait for Twitch chat to load, then try again."),
            (true, "\"changed\"") => Err(CHAT_CHANGED),
            _ => Err(SCRIPT_FAILED),
        };
        let _ = sender.try_send(reply);
        Ok(())
    }));
    if unsafe { core.ExecuteScript(&script, &handler) }.is_err() {
        return Some(Err(SCRIPT_FAILED));
    }
    wait(
        owner,
        document,
        &receiver,
        "Updating this Twitch chat page…",
        Duration::from_secs(3),
        false,
    )
}

struct Pending<'a, T> {
    receiver: &'a Receiver<Reply<T>>,
    document: &'a DocumentStamp,
    result: Cell<Option<Reply<T>>>,
    started: Instant,
    timeout: Duration,
    cancelable: bool,
}

fn wait<T>(
    owner: HWND,
    document: &DocumentStamp,
    receiver: &Receiver<Reply<T>>,
    status: &str,
    timeout: Duration,
    cancelable: bool,
) -> Option<Reply<T>> {
    let pending = Pending {
        receiver,
        document,
        result: Cell::new(None),
        started: Instant::now(),
        timeout,
        cancelable,
    };
    let mut template = Template::with_point_size(TITLE, 232, if cancelable { 60 } else { 39 }, 10);
    template.add(0x82, u16::MAX, 0, 0, [12, 11, 208, 18], status);
    if cancelable {
        template.add(
            0x80,
            IDCANCEL as u16,
            WS_TABSTOP,
            0,
            [164, 32, 56, 18],
            "Cancel",
        );
    }
    // The modal call keeps pending and the borrowed receiver alive until the dialog closes.
    let shown = unsafe {
        template.show_custom(
            owner,
            Some(wait_proc::<T>),
            (&pending as *const Pending<'_, T>) as LPARAM,
        )
    };
    if shown == -1 {
        return Some(Err("Could not open the emote rendering progress window."));
    }
    pending.result.into_inner()
}

unsafe extern "system" fn wait_proc<T>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(window, DWLP_USER, lparam);
        ui::controls::install(window);
        if SetTimer(window, TIMER, 100, None) == 0 {
            EndDialog(window, -1);
        }
        return 1;
    }
    let Some(state) = (GetWindowLongPtrW(window, DWLP_USER) as *const Pending<'_, T>).as_ref()
    else {
        return 0;
    };
    match message {
        WM_CLOSE => {
            if state.cancelable {
                EndDialog(window, 0);
            }
        }
        WM_COMMAND if wparam as u16 == IDCANCEL as u16 => {
            if state.cancelable {
                EndDialog(window, 0);
            }
        }
        WM_TIMER if wparam == TIMER => {
            let result = if !state.document.is_current() {
                Err(CHAT_CHANGED)
            } else {
                match state.receiver.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Empty) if state.started.elapsed() < state.timeout => {
                        return 1
                    }
                    Err(TryRecvError::Empty) => Err("The Twitch chat update timed out."),
                    Err(TryRecvError::Disconnected) => Err(SCRIPT_FAILED),
                }
            };
            state.result.set(Some(result));
            EndDialog(window, 1);
        }
        WM_DESTROY => {
            KillTimer(window, TIMER);
        }
        _ => return 0,
    }
    1
}

#[cfg(test)]
mod tests {
    use super::popout;

    #[test]
    fn renderer_accepts_only_desktop_twitch_popouts() {
        let chat =
            popout("https://www.twitch.tv/popout/Example_1/chat?private=example#chat").unwrap();
        assert_eq!(chat.login, "example_1");
        assert_eq!(chat.path, "/popout/Example_1/chat");
        for address in [
            "https://www.twitch.tv.example/popout/example/chat",
            "https://user@www.twitch.tv/popout/example/chat",
            "https://www.twitch.tv:444/popout/example/chat",
            "http://www.twitch.tv/popout/example/chat",
            "https://www.twitch.tv/popout/ex%61mple/chat",
            "https://www.twitch.tv/popout/example/chat/extra",
            "https://www.twitch.tv/example",
            "https://www.twitch.tv/embed/example/chat",
        ] {
            assert!(popout(address).is_none(), "{address}");
        }
    }
}
