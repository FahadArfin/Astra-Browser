//! Explicitly release a controller after moving playback or other work elsewhere.
//! The existing tab keeps its URL, title and position. Selecting it reloads the page.
use crate::{
    dialog, queue,
    webrust2_routes::{Engine, PlayerWindow, Request},
    App, Msg,
};
use engine::{downloads, DocumentStamp};
use model::Session;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

const TITLE: &str = "Unload tab";

pub(super) struct Check {
    window: u64,
    id: u64,
    active: u64,
    issued: Instant,
    epoch: u64,
    stamp: DocumentStamp,
    player: Option<PlayerWindow>,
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
            player: None,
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
            player,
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
        if player
            .as_ref()
            .is_some_and(|host| !host.foreground() || live.view.capture_blocks_reclaim())
        {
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
        if active == id && player.is_none() {
            if let Some(frame) = self.frames.get(&window) {
                frame.focus_address();
            }
        }
        Ok(())
    }
}

const HANDOFF_WAIT: Duration = Duration::from_secs(20);

pub(super) struct Handoff {
    check: Box<Check>,
    launch: Receiver<PlayerWindow>,
    source: String,
}

impl App {
    /// Keep consent, the document stamp and all COM objects on the UI thread.
    /// The worker only sends an owned handle to the verified Servo child.
    pub(super) fn move_video(&mut self, window: u64, id: u64) -> Result<(), String> {
        let Some(tab) = self.state.session.tab(id) else {
            return Ok(());
        };
        if self.profile.private
            || self.closing.is_some()
            || !eligible(&self.state.session, window, id, id)
        {
            return Err(
                "Use an unpinned video tab in a regular window without split view or Keep awake."
                    .into(),
            );
        }
        if self.video_handoff.is_some() {
            return Err("Another video handoff is still waiting for its player window.".into());
        }
        let source = tab.url.clone();
        let target = model::player::local(&source)
            .map(|video| video.website())
            .or_else(|| model::player::focused_website(&source))
            .ok_or("Use a direct public YouTube or Twitch link without a playlist or timestamp.")?;
        let request = Request::new(Engine::Mse, &target)?;
        let Some(live) = self.live.get(&id) else {
            return Ok(());
        };
        let Some(stamp) = live.view.document_stamp_for_source(&source) else {
            return Err("Wait for the video page to finish loading.".into());
        };
        downloads::refresh(&live.view.core);
        if downloads::active(id) || live.view.capture_blocks_reclaim() {
            return Err(
                "Finish downloads, calls and screen sharing before moving this video.".into(),
            );
        }
        let prompt = format!(
            "Open this public video in the experimental Servo player?\n\n{target}\n\n\
             This separate player runs outside the WebView2 sandbox. Avoid private links and sign-ins.\n\n\
             When its window comes to the front within 20 seconds, Astra will unload this page to release memory. \
             Playback may start over or require a click. Save any edits first. Chat and back history will close. Select the saved tab to reload it."
        );
        if !dialog::confirm(self.frames[&window].hwnd, "Move video to WebRust2", &prompt)
            || !stamp.is_current()
        {
            return Ok(());
        }
        let (sender, launch) = std::sync::mpsc::sync_channel(1);
        request.open_tracked(Some(sender), tab.muted)?;
        self.video_handoff = Some(Handoff {
            check: Box::new(Check {
                window,
                id,
                active: id,
                issued: Instant::now(),
                epoch: live.epoch,
                stamp,
                player: None,
            }),
            launch,
            source,
        });
        Ok(())
    }

    /// Use the shell's existing maintenance tick. A missing player, changed
    /// document, stale command or a focus change leaves the page loaded.
    pub(super) fn pump_video_handoff(&mut self) {
        let Some(mut handoff) = self.video_handoff.take() else {
            return;
        };
        let check = &mut handoff.check;
        let Some(live) = self.live.get(&check.id) else {
            return;
        };
        if self.closing.is_some()
            || check.issued.elapsed() > HANDOFF_WAIT
            || check.epoch != live.epoch
            || !check.stamp.is_current()
            || !eligible(&self.state.session, check.window, check.id, check.active)
            || self
                .state
                .session
                .tab(check.id)
                .is_none_or(|tab| tab.url != handoff.source)
        {
            return;
        }
        if check.player.is_none() {
            match handoff.launch.try_recv() {
                Ok(player) => check.player = Some(player),
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
        }
        if check.player.as_ref().is_some_and(|host| !host.running()) {
            return;
        }
        if !check.player.as_ref().is_some_and(PlayerWindow::foreground) {
            self.video_handoff = Some(handoff);
            return;
        }
        if live.view.capture_blocks_reclaim()
            || live
                .view
                .document_stamp_for_source(&handoff.source)
                .is_none()
            || !check.stamp.is_current()
        {
            return;
        }
        let mut check = handoff.check;
        check.issued = Instant::now();
        engine::security::edits(&live.view.core, move |risk, scroll| {
            queue(Msg::UnloadChecked(check, risk, scroll));
        });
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
