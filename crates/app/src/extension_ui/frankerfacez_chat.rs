use std::cell::RefCell;
use std::rc::Rc;

use engine::{DocumentStamp, View};
use model::player::{self, Target};
use url::Url;
use webview2_com::{ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2};
use windows::core::HSTRING;

use super::{
    dialog, extensions, offers_frankerfacez_control_center, reviewed_pages, Item, Manager,
};

const SCAN_SCRIPT: &str = include_str!("frankerfacez_chat.js");
pub(super) const CHOICE: &str = "Copy a FrankerFaceZ emote from this chat…";
const PICKER: &str = "Select a FrankerFaceZ chat emote to copy";
const TITLE: &str = "FrankerFaceZ chat emotes";
const MAX_CODES: usize = 48;

pub(crate) struct Chat {
    core: ICoreWebView2,
    document: DocumentStamp,
    origin: String,
    path: String,
}

impl Chat {
    pub(crate) fn capture(view: &View, address: &str) -> Option<Self> {
        let (origin, path) = route(address)?;
        Some(Self {
            core: view.core.clone(),
            document: view.document_stamp()?,
            origin,
            path,
        })
    }

    fn scan(&self, id: &str, done: impl FnOnce(Result<String, String>) + 'static) {
        let script = HSTRING::from(format!(
            "{SCAN_SCRIPT}({}, {}, {})",
            serde_json::json!(self.origin),
            serde_json::json!(self.path),
            serde_json::json!(id)
        ));
        let done = Rc::new(RefCell::new(Some(done)));
        let completed = Rc::clone(&done);
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
            if let Some(done) = completed.borrow_mut().take() {
                done(
                    status
                        .map(|()| result)
                        .map_err(|_| "Could not read Twitch chat.".into()),
                );
            }
            Ok(())
        }));
        // This one-shot read runs on the captured tab's STA. It verifies the
        // origin, route and selected extension bootstrap inside the document.
        if unsafe { self.core.ExecuteScript(&script, &handler) }.is_err() {
            if let Some(done) = done.borrow_mut().take() {
                done(Err("Could not read Twitch chat.".into()));
            }
        }
    }
}

fn route(address: &str) -> Option<(String, String)> {
    if address.len() > 8192 || address.contains('\\') {
        return None;
    }
    let mut url = Url::parse(address).ok()?;
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("www.twitch.tv" | "twitch.tv"))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().to_owned();
    let clean = path.strip_suffix('/').unwrap_or(&path);
    let channel = clean
        .strip_prefix("/popout/")
        .and_then(|value| value.strip_suffix("/chat"))
        .or_else(|| {
            clean
                .strip_prefix('/')
                .and_then(|value| value.strip_suffix("/chat"))
        })
        .unwrap_or(clean.strip_prefix('/')?);
    if !(1..=25).contains(&channel.len())
        || !channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    url.set_path(channel);
    if !matches!(player::from_site(url.as_str()), Some(Target::Twitch(_))) {
        return None;
    }
    Some((url.origin().ascii_serialization(), path))
}

fn codes(result: &str) -> Result<Vec<String>, &'static str> {
    const MAX_RESULT_BYTES: usize = MAX_CODES * 67 + 2;
    if result.len() > MAX_RESULT_BYTES {
        return Err("The Twitch chat response exceeded the emote list limit.");
    }
    if result == "null" {
        return Err("This tab has not loaded the selected FrankerFaceZ extension. Reload the Twitch chat and try again.");
    }
    let values: Vec<String> = serde_json::from_str(result)
        .map_err(|_| "Twitch chat did not return a readable emote list.")?;
    if values.len() > MAX_CODES || values.iter().any(|code| !valid_code(code)) {
        return Err("Twitch chat did not return a usable emote list.");
    }
    Ok(values)
}

fn valid_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'.' | b'-'))
}

impl Manager {
    pub(super) fn can_copy_frankerfacez_chat(&self, item: &Item) -> bool {
        self.frankerfacez_chat
            .as_ref()
            .is_some_and(|chat| chat.document.is_current())
            && offers_frankerfacez_control_center(&item.name, item.enabled)
            && reviewed_pages(item).is_some()
    }

    pub(super) fn copy_frankerfacez_chat(self: &Rc<Self>, id: String) {
        extensions::list(&self.core, self.defer(move |manager, result: Result<Vec<super::Item>, String>| {
            match result {
                Ok(items) if items.iter().any(|item| item.id == id && manager.can_copy_frankerfacez_chat(item)) => {
                    if let Some(chat) = &manager.frankerfacez_chat {
                        chat.scan(&id, manager.defer(Self::show_frankerfacez_chat_codes));
                    }
                }
                Ok(_) => dialog::info(manager.hwnd, TITLE, "The Twitch tab or extension state changed. Open the manager again from the Twitch tab."),
                Err(error) => dialog::info(manager.hwnd, "Could not check extensions", &error),
            }
        }));
    }

    fn show_frankerfacez_chat_codes(self: Rc<Self>, result: Result<String, String>) {
        let Some(chat) = self.frankerfacez_chat.as_ref() else {
            return;
        };
        if !chat.document.is_current() {
            dialog::info(
                self.hwnd,
                TITLE,
                "The Twitch tab changed. Open the extension manager from the new chat tab.",
            );
            return;
        }
        let codes = match result.and_then(|result| codes(&result).map_err(str::to_owned)) {
            Ok(codes) if !codes.is_empty() => codes,
            Ok(_) => {
                dialog::info(self.hwnd, TITLE, "No FrankerFaceZ emote images have loaded in recent chat messages. Try again after one appears.");
                return;
            }
            Err(error) => {
                dialog::info(self.hwnd, TITLE, &error);
                return;
            }
        };
        if let Some(code) =
            dialog::pick(self.hwnd, PICKER, &codes).and_then(|index| codes.get(index))
        {
            if !chat.document.is_current() {
                dialog::info(
                    self.hwnd,
                    TITLE,
                    "The Twitch tab changed. Open the extension manager from the new chat tab.",
                );
            } else if !crate::platform::copy(self.hwnd, code) {
                dialog::info(self.hwnd, TITLE, "The clipboard is unavailable. Try again.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frankerfacez_chat_only_accepts_desktop_twitch_channel_routes() {
        assert_eq!(
            route("https://www.twitch.tv/popout/Example/chat?x=secret#fragment"),
            Some((
                "https://www.twitch.tv".into(),
                "/popout/Example/chat".into()
            ))
        );
        assert!(route("https://twitch.tv/example").is_some());
        assert!(route("https://www.twitch.tv/example/chat/").is_some());
        for address in [
            "http://www.twitch.tv/example",
            "https://www.twitch.tv:9000/example",
            "https://user@www.twitch.tv/example",
            "https://www.twitch.tv.evil.test/example",
            "https://m.twitch.tv/example",
            "https://www.twitch.tv/embed/example/chat",
            "https://www.twitch.tv/popout/example/other",
            "https://www.twitch.tv/videos/1",
            "https://www.twitch.tv/%65xample",
            "https://www.twitch.tv/settings/chat",
        ] {
            assert!(route(address).is_none(), "{address}");
        }
    }

    #[test]
    fn frankerfacez_chat_rejects_unsafe_clipboard_results() {
        assert_eq!(
            codes(r#"["WideFFZ_2","Example-Name"]"#).unwrap(),
            ["WideFFZ_2", "Example-Name"]
        );
        assert!(codes("[]").unwrap().is_empty());
        for result in [
            "null",
            "{}",
            r#"["/ban"]"#,
            r#"[".timeout"]"#,
            r#"["a\u202e"]"#,
            r#"["hello world"]"#,
            r#"["a\n"]"#,
            r#"["東京"]"#,
        ] {
            assert!(codes(result).is_err(), "{result}");
        }
        assert!(codes(&serde_json::json!(vec!["ffz"; MAX_CODES + 1]).to_string()).is_err());
    }
}
