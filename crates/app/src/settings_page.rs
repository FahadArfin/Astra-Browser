//! The Settings address is handled entirely by the browser. It has no
//! renderer, web origin, navigation history entry or script bridge.
use super::*;
use std::collections::hash_map::Entry;

pub(super) struct Tab {
    pub(super) panel: settings::Panel,
    pub(super) wid: u64,
    opener: Option<u64>,
}

pub(super) fn is_address(text: &str) -> bool {
    let text = text.trim();
    text.strip_suffix('/')
        .unwrap_or(text)
        .eq_ignore_ascii_case(model::SETTINGS_URL)
}

pub(super) fn present(
    pages: &mut HashMap<u64, Tab>,
    parent: HWND,
    (wid, id): (u64, u64),
    prefs: &model::Settings,
    profile: &crate::profiles::Profile,
    bounds: RECT,
    visible: bool,
) -> Result<HWND, String> {
    let tab = match pages.entry(id) {
        Entry::Vacant(slot) => slot.insert(Tab {
            panel: settings::Panel::create(
                parent,
                wid,
                id,
                prefs,
                profile,
                settings::StartAt::Appearance,
            )?,
            wid,
            opener: None,
        }),
        Entry::Occupied(slot) => slot.into_mut(),
    };
    if tab.wid != wid || unsafe { GetParent(tab.panel.hwnd()) } != parent {
        if !tab.panel.reparent(parent, wid) {
            return Err("Windows could not move this Settings page.".into());
        }
        tab.wid = wid;
        tab.opener = None;
    }
    tab.panel.place(bounds, visible);
    tab.panel.sync(prefs);
    Ok(tab.panel.hwnd())
}

impl App {
    pub(super) fn open_settings(
        &mut self,
        wid: u64,
        section: settings::StartAt,
    ) -> Result<(), String> {
        let Some(window) = self.state.session.window(wid) else {
            return Ok(());
        };
        let active = window.active;
        let existing = window
            .tabs
            .iter()
            .find(|tab| tab.workspace == window.workspace && tab.url == model::SETTINGS_URL)
            .map(|tab| tab.id);
        self.popup.hide();
        let id = if let Some(id) = existing {
            self.state.session.select(id);
            id
        } else {
            let id = self
                .state
                .session
                .new_tab(wid, model::SETTINGS_URL.into(), true);
            if let Some(tab) = self.state.session.tab_mut(id) {
                tab.title = "Settings".into();
            }
            id
        };
        if let Some(window) = self.state.session.window_mut(wid) {
            window.split = None;
        }
        self.dirty = true;
        self.sync()?;
        if let Some(page) = self.settings_tabs.get_mut(&id) {
            if id != active {
                page.opener = Some(active);
            }
            if section != settings::StartAt::Appearance || existing.is_none() {
                page.panel.select(section);
            }
            page.panel.focus();
        }
        if let Some(frame) = self.frames.get(&wid) {
            frame.set_text(model::SETTINGS_URL);
        }
        Ok(())
    }

    pub(super) fn retire_settings_pages(&mut self) {
        let s = &mut self.state.session;
        self.settings_tabs.retain(|&id, page| {
            if let Some(tab) = s.tab(id) {
                return tab.url == model::SETTINGS_URL;
            }
            // Only closing the active page returns to its opener. A background
            // close must not steal selection or cross a workspace boundary.
            if let Some(opener) = page.opener {
                if self.frames.get(&page.wid).and_then(Frame::displayed_tab) == Some(id)
                    && s.window(page.wid).is_some_and(|w| {
                        w.tabs
                            .iter()
                            .any(|t| t.id == opener && t.workspace == w.workspace)
                    })
                {
                    s.select(opener);
                }
            }
            false
        });
    }

    pub(super) fn settings_target(&self, child: HWND) -> Option<&Tab> {
        self.settings_tabs.values().find(|page| {
            let root = page.panel.hwnd();
            !root.is_null() && (child == root || unsafe { IsChild(root, child) != 0 })
        })
    }

    pub(super) fn settings_dialog_message(&self, message: &MSG) -> bool {
        (WM_KEYFIRST..=WM_KEYLAST).contains(&message.message)
            && self
                .settings_target(message.hwnd)
                .is_some_and(|page| unsafe { IsDialogMessageW(page.panel.hwnd(), message) != 0 })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn internal_settings_is_an_exact_browser_route_only() {
        for route in [
            "astra://settings",
            "ASTRA://Settings/",
            "  astra://settings  ",
        ] {
            assert!(super::is_address(route));
            assert!(!model::navigation::allowed(route));
        }
        for other in [
            "https://settings/",
            "astra://settings.example/",
            "astra://settings@malicious.test",
            "astra://settings/?clear=true",
            "astra://settings//",
            "astra://settings#privacy",
            "astra://settings\\stream",
        ] {
            assert!(!super::is_address(other));
        }
    }
}
