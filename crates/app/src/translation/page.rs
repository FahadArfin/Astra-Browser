//! Google Translate's website mode fetches a public address in its own tab.
//! A local language check can offer the command but cannot start the handoff.
mod address;
mod consent;

use crate::{queue, App, Msg};
use engine::DocumentStamp;
use url::Url;
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;
use windows_sys::Win32::{
    Foundation::HWND, Globalization::GetUserDefaultLocaleName,
    System::SystemServices::LOCALE_NAME_MAX_LENGTH, UI::WindowsAndMessaging::GetForegroundWindow,
};

const TITLE: &str = "Translate page";
const PAGE_CHECK: &str = r#"(() => {
    if (document.contentType !== 'text/html' || !document.documentElement ||
        document.querySelector('input[type=password], input[autocomplete~="one-time-code"], input[autocomplete*="cc-"]')) {
        return null;
    }
    return document.documentElement.lang.slice(0, 32);
})()"#;

pub(crate) struct Probe {
    window: u64,
    tab: u64,
    hwnd: HWND,
    address: Url,
    document: DocumentStamp,
    automatic: bool,
}

impl Probe {
    fn current(&self, app: &App) -> bool {
        if app.profile.private || app.closing.is_some() || !self.document.is_current() {
            return false;
        }
        let (Some(frame), Some(window)) = (
            app.frames.get(&self.window),
            app.state.session.window(self.window),
        ) else {
            return false;
        };
        if frame.hwnd != self.hwnd
            || (self.automatic && !app.state.settings.offer_page_translation)
            || (window.active != self.tab
                && (self.automatic || frame.fullscreen || window.split != Some(self.tab)))
        {
            return false;
        }
        app.live.get(&self.tab).is_some_and(|live| {
            live.shown
                && live.parent == self.hwnd
                && live
                    .view
                    .document_stamp_for_source(self.address.as_str())
                    .is_some()
        })
    }
}

impl App {
    pub(crate) fn check_page_translation_offer(&self, tab: u64) {
        if !self.state.settings.offer_page_translation || self.profile.private {
            return;
        }
        if let Some(window) = self.state.session.window_for_tab(tab) {
            self.request_page_translation(window, tab, true);
        }
    }

    pub(crate) fn request_page_translation(&self, window: u64, tab: u64, automatic: bool) {
        if self.profile.private || self.closing.is_some() {
            return;
        }
        let Some(frame) = self.frames.get(&window) else {
            return;
        };
        let hwnd = frame.hwnd;
        if automatic && unsafe { GetForegroundWindow() } != hwnd {
            return;
        }
        let start = self.live.get(&tab).and_then(|live| {
            let (source, document) = live.view.committed_document_source()?;
            let address = address::eligible(&source)?;
            let probe = Probe {
                window,
                tab,
                hwnd,
                address,
                document,
                automatic,
            };
            if !probe.current(self) {
                return None;
            }
            let callback = ExecuteScriptCompletedHandler::create(Box::new(move |status, body| {
                let language = (status.is_ok() && body.len() <= 256)
                    .then(|| serde_json::from_str::<String>(&body).ok())
                    .flatten();
                queue(Msg::PageTranslation(probe, language));
                Ok(())
            }));
            unsafe {
                live.view
                    .core
                    .ExecuteScript(&HSTRING::from(PAGE_CHECK), &callback)
            }
            .ok()
        });
        if start.is_none() && !automatic {
            ui::dialog::info(
                hwnd,
                TITLE,
                "Open a fully loaded public HTTPS page without account information, query parameters or a fragment.",
            );
        }
    }

    pub(crate) fn finish_page_translation(
        &mut self,
        probe: Probe,
        language: Option<String>,
    ) -> Result<(), String> {
        if !probe.current(self) {
            return Ok(());
        }
        let Some(language) = language else {
            if !probe.automatic {
                ui::dialog::info(
                    probe.hwnd,
                    TITLE,
                    "This command is available on public HTML pages. Pages with sign-in or payment fields are ineligible.",
                );
            }
            return Ok(());
        };
        let (name, code) = target_language();
        if probe.automatic
            && (!foreign_language(&language, code)
                || unsafe { GetForegroundWindow() } != probe.hwnd)
        {
            return Ok(());
        }
        if !consent::review(probe.hwnd, &probe.address, name, &probe.document)
            || !probe.current(self)
        {
            return Ok(());
        }
        let target = address::destination(&probe.address, code);
        self.handle(Msg::DroppedLink(probe.window, target))
    }
}

fn base_language(tag: &str) -> Option<&str> {
    let base = tag.split('-').next()?;
    ((2..=3).contains(&base.len()) && base.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .then_some(base)
}

fn foreign_language(tag: &str, target: &str) -> bool {
    base_language(tag).is_some_and(|base| {
        super::LANGS
            .iter()
            .any(|(_, code)| code.eq_ignore_ascii_case(base))
            && !base_language(target).is_some_and(|code| code.eq_ignore_ascii_case(base))
    })
}

fn target_language() -> (&'static str, &'static str) {
    let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
    let count = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
    let locale = if count > 1 {
        String::from_utf16_lossy(&buffer[..count as usize - 1])
    } else {
        String::new()
    };
    let base = base_language(&locale).unwrap_or_default();
    let (name, code) = super::LANGS
        .iter()
        .copied()
        .find(|(_, code)| code.eq_ignore_ascii_case(base))
        .unwrap_or(super::LANGS[0]);
    match code {
        "zh" if locale.starts_with("zh-TW")
            || locale.starts_with("zh-HK")
            || locale.starts_with("zh-MO")
            || locale.starts_with("zh-Hant") =>
        {
            ("Traditional Chinese", "zh-TW")
        }
        "zh" => ("Simplified Chinese", "zh-CN"),
        _ => (name, code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_offer_requires_a_supported_foreign_language_tag() {
        assert!(foreign_language("fr-CA", "en"));
        assert!(!foreign_language("EN-US", "en"));
        assert!(!foreign_language("zh-Hans", "zh-TW"));
        assert!(!foreign_language("", "en"));
        assert!(!foreign_language("not-a-language", "en"));
    }
}
