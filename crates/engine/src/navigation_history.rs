//! A short-lived view of the WebView2 tab's own back and forward stack.

use crate::{DocumentStamp, ProfilePreferences, View};
use model::{navigation, player};
use serde::Deserialize;
use std::{cell::Cell, rc::Rc};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, HistoryChangedEventHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::{
    core::{w, Result, HSTRING},
    Win32::Foundation::E_ACCESSDENIED,
};

const MAX_ENTRIES: usize = 8;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_LABEL_CHARS: usize = 120;

pub struct Entry {
    id: i32,
    pub label: String,
    pub origin: String,
    allowed_in_https_only: bool,
}

pub struct Watch {
    core: ICoreWebView2,
    document: DocumentStamp,
    preferences: Rc<ProfilePreferences>,
    changed: Rc<Cell<bool>>,
    token: i64,
}

impl Watch {
    pub fn start(view: &View) -> Option<Self> {
        let document = view
            .document_stamp()
            .or_else(|| view.navigation.stamp(true))?;
        let changed = Rc::new(Cell::new(false));
        let flag = changed.clone();
        let listener = HistoryChangedEventHandler::create(Box::new(move |_, _| {
            // This also catches history changes that leave the source URL unchanged.
            flag.set(true);
            Ok(())
        }));
        let mut token = 0;
        unsafe { view.core.add_HistoryChanged(&listener, &mut token) }.ok()?;
        Some(Self {
            core: view.core.clone(),
            document,
            preferences: view.preferences.profile.clone(),
            changed,
            token,
        })
    }

    pub fn current(&self) -> bool {
        !self.changed.get() && self.document.is_current()
    }

    /// The callback must enqueue its result and return to the WebView2 message pump.
    pub fn read(
        &self,
        back: bool,
        complete: impl FnOnce(Option<Vec<Entry>>) + 'static,
    ) -> Result<()> {
        let https_only = self.preferences.https_only.get();
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
                complete(status.ok().and_then(|_| parse(&body, back, https_only)));
                Ok(())
            }));
        unsafe {
            self.core.CallDevToolsProtocolMethod(
                w!("Page.getNavigationHistory"),
                w!("{}"),
                &handler,
            )
        }
    }

    pub fn navigate(&self, entry: &Entry) -> Result<()> {
        if !self.current() || (self.preferences.https_only.get() && !entry.allowed_in_https_only) {
            return Err(E_ACCESSDENIED.into());
        }
        let params = HSTRING::from(format!(r#"{{"entryId":{}}}"#, entry.id));
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|status, _| status));
        // Chromium traverses the existing entry, preserving forward history and normal
        // navigation event handling for Astra's policy checks.
        unsafe {
            self.core.CallDevToolsProtocolMethod(
                w!("Page.navigateToHistoryEntry"),
                &params,
                &handler,
            )
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = unsafe { self.core.remove_HistoryChanged(self.token) };
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    current_index: usize,
    entries: Vec<ProtocolEntry>,
}

#[derive(Deserialize)]
struct ProtocolEntry {
    id: i32,
    url: String,
    title: String,
}

impl ProtocolEntry {
    fn display(self, https_only: bool) -> Option<Entry> {
        let url = navigation::web_url(&self.url)?;
        let allowed_in_https_only = navigation::allowed_in_https_only(&self.url);
        if https_only && !allowed_in_https_only {
            return None;
        }
        let origin = url.origin().ascii_serialization();
        let fallback = if url.host_str() == Some(player::HOST) {
            player::local(&self.url)?;
            "Lightweight player"
        } else {
            &origin
        };
        let title = if navigation::storable_url(&self.url).is_some()
            && !navigation::credentials::sensitive_title(&self.title)
        {
            clean_label(&self.title)
        } else {
            String::new()
        };
        Some(Entry {
            id: self.id,
            label: if title.is_empty() {
                clean_label(fallback)
            } else {
                title
            },
            origin,
            allowed_in_https_only,
        })
    }
}

fn parse(body: &str, back: bool, https_only: bool) -> Option<Vec<Entry>> {
    if body.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let history: History = serde_json::from_str(body).ok()?;
    let mut entries = history.entries.into_iter();
    let index = history.current_index;
    if index >= entries.len() {
        return None;
    }
    let display = |entry: ProtocolEntry| entry.display(https_only);
    let mut displayed = Vec::new();
    if back {
        // Consume the newer entries and the current entry before walking back.
        let _ = entries.nth_back(entries.len() - index - 1);
        displayed.extend(entries.rev().filter_map(display).take(MAX_ENTRIES));
    } else {
        displayed.extend(
            entries
                .skip(index + 1)
                .filter_map(display)
                .take(MAX_ENTRIES),
        );
    }
    Some(displayed)
}

fn clean_label(value: &str) -> String {
    let mut chars = value
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c });
    let mut label: String = chars.by_ref().take(MAX_LABEL_CHARS).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(id: i32) -> serde_json::Value {
        json!({"id": id, "url": format!("https://example.test/p/{id}"), "title": format!("Page {id}")})
    }

    #[test]
    fn history_starts_at_the_nearest_neighbor_and_limits_each_direction() {
        let source = json!({
            "currentIndex": 10,
            "entries": (0..21).map(page).collect::<Vec<_>>(),
        })
        .to_string();
        for (back, step) in [(true, -1), (false, 1)] {
            let rows = parse(&source, back, false).unwrap();
            assert_eq!(rows.len(), MAX_ENTRIES);
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(row.id, 10 + step * (i as i32 + 1));
                assert_eq!(row.origin, "https://example.test");
            }
        }
    }

    #[test]
    fn menu_keeps_titles_literal_and_hides_sensitive_redirect_text() {
        let mut entry = page(1);
        entry["title"] = json!("  Sun\t&\nMoon\u{202e} ");
        let mut redirect = page(2);
        redirect["url"] = json!("https://accounts.example.test:8443/login?access_token=example");
        redirect["title"] = json!("Sign-in result");
        let source = json!({"currentIndex":0, "entries":[page(0),entry,redirect]}).to_string();
        let rows = parse(&source, false, true).unwrap();
        assert_eq!(rows[0].label, "Sun & Moon");
        assert_eq!(rows[1].label, "https://accounts.example.test:8443");
        assert_eq!(rows[1].origin, rows[1].label);
    }

    #[test]
    fn history_filters_internal_and_disallowed_destinations() {
        let mut plain = page(1);
        plain["url"] = json!("http://example.test/news");
        let mut internal = page(2);
        internal["url"] = json!("astra://settings");
        let source =
            json!({"currentIndex":0, "entries":[page(0),plain,internal,page(3)]}).to_string();
        let all = parse(&source, false, false).unwrap();
        assert_eq!(all.len(), 2);
        assert!(!all[0].allowed_in_https_only);
        let secure = parse(&source, false, true).unwrap();
        assert_eq!(secure.len(), 1);
        assert_eq!(secure[0].id, 3);
        assert!(parse(&source, true, true).unwrap().is_empty());
        assert!(parse(r#"{"currentIndex":0,"entries":[]}"#, true, false).is_none());
    }
}
