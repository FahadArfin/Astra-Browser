//! Apply site-specific media hints only to committed pages.

use model::Settings;
use std::cell::Cell;
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::core::HSTRING;

const ENABLE: &str = include_str!("lightweight_x.js");
const DISABLE: &str = "document[Symbol.for('astra.lightweightX')]?.();";
const DEALS: &str = include_str!("lightweight_slickdeals.js");
const STOP_DEALS: &str = "document[Symbol.for('astra.lightweightSlickdeals')]?.();";

fn deals_origin(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some("slickdeals.net" | "www.slickdeals.net")
        )
}

fn supported_origin(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some("x.com" | "www.x.com" | "twitter.com" | "www.twitter.com")
        )
}

pub fn is_timeline(url: &Url) -> bool {
    if !supported_origin(url) {
        return false;
    }
    let mut parts = url.path().trim_matches('/').split('/');
    let first = parts.next().unwrap_or_default();
    let second = parts.next();
    let third = parts.next();
    if parts.next().is_some() {
        return false;
    }
    match (first, second, third) {
        ("home" | "explore" | "search", None, None) | ("i", Some("bookmarks"), None) => true,
        ("i", Some("lists" | "communities"), Some(id)) => {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
        }
        (
            profile,
            None | Some("with_replies" | "media" | "likes" | "highlights" | "articles"),
            None,
        ) => is_profile(profile),
        _ => false,
    }
}

fn is_profile(name: &str) -> bool {
    const SECTIONS: &[&str] = &[
        "about",
        "account",
        "compose",
        "download",
        "explore",
        "hashtag",
        "help",
        "home",
        "i",
        "intent",
        "login",
        "logout",
        "messages",
        "notifications",
        "privacy",
        "search",
        "settings",
        "share",
        "signup",
        "tos",
    ];
    (1..=15).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !SECTIONS
            .iter()
            .any(|section| name.eq_ignore_ascii_case(section))
}

fn enabled(url: &Url, settings: &Settings) -> bool {
    settings.lightweight_x && is_timeline(url) && !settings.compatibility_mode(url.as_str())
}

#[derive(Default)]
pub(super) struct Mode {
    might_be_active: Cell<bool>,
}

impl Mode {
    pub(super) fn sync_document(&self, core: &ICoreWebView2, settings: &Settings) {
        if !settings.lightweight_x && !settings.compact_javascript && !self.might_be_active.get() {
            return;
        }
        if let Ok(source) =
            unsafe { super::read_page_text(|out| core.Source(out), String::from_utf16_lossy) }
        {
            self.sync_source(core, &source, settings);
        }
    }

    pub(super) fn sync_source(&self, core: &ICoreWebView2, source: &str, settings: &Settings) {
        if !settings.lightweight_x && !settings.compact_javascript && !self.might_be_active.get() {
            return;
        }
        let Some(url) = model::navigation::web_url(source)
            .filter(|url| supported_origin(url) || deals_origin(url))
        else {
            self.might_be_active.set(false);
            return;
        };
        let (active, start, stop) = if deals_origin(&url) {
            (
                settings.compact_javascript
                    && !settings.slickdeals_lite
                    && url.path() == "/"
                    && !settings.compatibility_mode(url.as_str()),
                DEALS,
                STOP_DEALS,
            )
        } else {
            (enabled(&url, settings), ENABLE, DISABLE)
        };
        if !active && !self.might_be_active.get() {
            return;
        }
        let origin = serde_json::Value::from(url.origin().ascii_serialization());
        let path = serde_json::Value::from(url.path());
        let smart = !settings.x_click_to_play;
        let body = if active { start } else { stop };
        let script = HSTRING::from(format!(
            "(() => {{ if (window !== window.top || location.origin !== {origin} || location.pathname !== {path}) return; const astraSmartAutoplay = {smart}; {body} }})()"
        ));
        // An optional optimization must not prevent navigation or preferences from applying.
        if unsafe { core.ExecuteScript(&script, None) }.is_ok() {
            self.might_be_active.set(active);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_deal_feed_to_official_origins() {
        assert!(deals_origin(
            &Url::parse("https://slickdeals.net/").unwrap()
        ));
        for uri in [
            "http://slickdeals.net/",
            "https://slickdeals.net:444/",
            "https://slickdeals.net.example.org/",
            "https://other.slickdeals.net/",
        ] {
            assert!(!deals_origin(&Url::parse(uri).unwrap()));
        }
    }

    #[test]
    fn limits_hints_to_x_timeline_routes() {
        for input in [
            "https://x.com/home",
            "https://www.x.com/search?q=video",
            "https://twitter.com/explore",
            "https://www.twitter.com/account_1",
            "https://x.com/account_1/media",
            "https://x.com/i/bookmarks",
            "https://x.com/i/lists/124356",
        ] {
            assert!(is_timeline(&Url::parse(input).unwrap()), "{input}");
        }
        for input in [
            "https://x.com/",
            "http://x.com/home",
            "https://x.com:444/home",
            "https://x.com.example.org/home",
            "https://video.twimg.com/home",
            "https://x.com.account.example.org/home",
            "https://x.com/account_1/status/4837",
            "https://x.com/i/web/status/4837",
            "https://x.com/account_1/status/4837/photo/1",
            "https://x.com/settings",
            "https://x.com/messages",
            "https://x.com/i/flow/login",
            "https://x.com/compose",
        ] {
            assert!(!is_timeline(&Url::parse(input).unwrap()), "{input}");
        }
    }

    #[test]
    fn compatibility_mode_exempts_the_configured_origin() {
        let x = Url::parse("https://x.com/home").unwrap();
        let twitter = Url::parse("https://twitter.com/home").unwrap();
        assert!(!enabled(&x, &Settings::default()));
        let settings = Settings {
            lightweight_x: true,
            compatibility_sites: ["https://x.com".into()].into(),
            ..Settings::default()
        };
        assert!(!enabled(&x, &settings));
        assert!(enabled(&twitter, &settings));
    }
}
