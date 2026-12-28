//! Explicitly release a controller after moving playback or other work elsewhere.
//! The existing tab keeps its URL, title and position. Selecting it reloads the page.
use crate::{dialog, queue, App, Msg};
use engine::{downloads, DocumentStamp};
use model::Session;
use std::time::{Duration, Instant};

const TITLE: &str = "Unload tab";

pub(super) struct Check {
    window: u64,
    id: u64,
    active: u64,
    issued: Instant,
    epoch: u64,
    stamp: DocumentStamp,
}

fn eligible(session: &Session, window: u64, id: u64, active: u64) -> bool {
    session.window(window).is_some_and(|w| {
        w.active == active
            && w.split.is_none()
            && w.tabs.iter().any(|t| t.id == id && t.can_unload())
    })
}

fn park(session: &mut Session, window: u64, id: u64, active: u64, scroll: Option<i32>) -> bool {
    if !eligible(session, window, id, active) {
        return false;
    }
    // Keep the old tab hidden. A visible tab would immediately create another
    // WebView2 controller. A native new tab needs no web document.
    if id == active {
        session.new_tab(window, String::new(), true);
    }
    let tab = session
        .tab_mut(id)
        .expect("checked tab stays in the session");
    if let Some(offset) = scroll.filter(|value| *value >= 0) {
        tab.scroll = offset;
    }
    tab.sleeping = true;
    tab.discarded = true;
    tab.audio = false;
    true
}

impl App {
    pub(super) fn request_unload(&self, window: u64, id: u64) -> Result<(), String> {
        let (Some(frame), Some(w), Some(live)) = (
            self.frames.get(&window),
            self.state.session.window(window),
            self.live.get(&id),
        ) else {
            return Ok(());
        };
        let active = w.active;
        if self.closing.is_some() || !eligible(&self.state.session, window, id, active) {
            return Err("Wait for loading to finish and remove split view, pinning or Keep awake before unloading.".into());
        }
        let Some(stamp) = live.view.document_stamp() else {
            return Err("Wait for navigation to finish before unloading.".into());
        };
        downloads::refresh(&live.view.core);
        if downloads::active(id) {
            return Err("Finish or cancel downloads in this tab before unloading.".into());
        }
        let prompt = if id == active {
            "Stop this page and open a blank tab? The original tab will keep its link and reload when selected."
        } else {
            "Stop this page? The tab will keep its link and reload when selected."
        };
        let prompt = format!("{prompt}\n\nThis stops playback, chat and calls in this tab and clears its back history. Save any edits first. A separate WebRust2 player will stay open.");
        if !dialog::confirm(frame.hwnd, TITLE, &prompt) || !stamp.is_current() {
            return Ok(());
        }
        let check = Box::new(Check {
            window,
            id,
            active,
            issued: Instant::now(),
            epoch: live.epoch,
            stamp,
        });
        engine::security::edits(&live.view.core, move |risk, scroll| {
            queue(Msg::UnloadChecked(check, risk, scroll));
        });
        Ok(())
    }

    pub(super) fn finish_unload(
        &mut self,
        check: Check,
        risk: bool,
        scroll: Option<i32>,
    ) -> Result<(), String> {
        let Check {
            window,
            id,
            active,
            issued,
            epoch,
            stamp,
        } = check;
        let Some(live) = self.live.get(&id) else {
            return Ok(());
        };
        if self.closing.is_some()
            || live.epoch != epoch
            || !stamp.is_current()
            || !eligible(&self.state.session, window, id, active)
        {
            return Ok(());
        }
        downloads::refresh(&live.view.core);
        if risk || issued.elapsed() > Duration::from_secs(3) || downloads::active(id) {
            if let Some(frame) = self.frames.get(&window) {
                dialog::info(
                    frame.hwnd,
                    TITLE,
                    "Astra could not rule out unsaved edits or a transfer. The tab stayed open.",
                );
            }
            return Ok(());
        }
        if !stamp.is_current() || !park(&mut self.state.session, window, id, active, scroll) {
            return Ok(());
        }
        self.stop_capture();
        self.eager.retain(|tab| *tab != id);
        self.live.remove(&id);
        ui::previews::clear(id);
        self.dirty = true;
        self.sync()?;
        if active == id {
            if let Some(frame) = self.frames.get(&window) {
                frame.focus_address();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::Tab;

    #[test]
    fn active_unload_keeps_one_reloadable_link_and_disables_audio() {
        let mut session = Session::default();
        let url = "https://www.twitch.tv/crittervision";
        let window = session.new_window(url.into());
        let id = session.window(window).unwrap().active;
        session.tab_mut(id).unwrap().audio = true;
        assert!(park(&mut session, window, id, id, Some(124)));
        let w = session.window(window).unwrap();
        assert_eq!(w.tabs.len(), 2);
        assert!(w.active_tab().unwrap().url.is_empty());
        let t = session.tab(id).unwrap();
        assert_eq!(t.url, url);
        assert!(t.discarded && t.sleeping && !t.audio);
        assert_eq!(t.scroll, 124);
        assert!(!park(&mut session, window, id, id, None));
    }

    #[test]
    fn protected_or_changed_tab_remains_live_and_background_unload_keeps_focus() {
        let mut session = Session::default();
        let window = session.new_window(String::new());
        let active = session.window(window).unwrap().active;
        let id = session.new_tab(window, "https://example.org/".into(), false);
        let flags: [fn(&mut Tab); 4] = [
            |tab| tab.loading = true,
            |tab| tab.pinned = true,
            |tab| tab.keep_awake = true,
            |tab| tab.failed = true,
        ];
        for flag in flags {
            let mut copy = session.clone();
            flag(copy.tab_mut(id).unwrap());
            assert!(!park(&mut copy, window, id, active, None));
        }
        assert!(!park(&mut session, window, id, id, None));
        session.window_mut(window).unwrap().split = Some(id);
        assert!(!park(&mut session, window, id, active, None));
        session.window_mut(window).unwrap().split = None;
        assert!(park(&mut session, window, id, active, None));
        let w = session.window(window).unwrap();
        assert_eq!(w.active, active);
        assert_eq!(w.tabs.len(), 2);
    }
}
