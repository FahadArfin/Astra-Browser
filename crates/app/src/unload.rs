//! Explicitly release a controller after moving playback or other work elsewhere.
//! The existing tab keeps its URL, title and position. Selecting it reloads the page.
use crate::{
    dialog, queue,
    webrust2_routes::{Engine, PlayerWindow, Request},
    App, Msg,
};
use engine::{downloads, DocumentStamp};
use model::{Session, Window};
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
    session
        .window(window)
        .is_some_and(|w| w.active == active && w.can_unload_tab(id))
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
    pub(super) fn can_unload_tab(&self, window: &Window, id: u64) -> bool {
        window.can_unload_tab(id)
            && self
                .live
                .get(&id)
                .is_some_and(|live| window.split.is_none() || !live.shown)
    }

    pub(super) fn request_unload(&mut self, window: u64, id: u64) -> Result<(), String> {
        let (Some(frame), Some(w), Some(live)) = (
            self.frames.get(&window),
            self.state.session.window(window),
            self.live.get(&id),
        ) else {
            return Ok(());
        };
        let active = w.active;
        if self.closing.is_some() || !self.can_unload_tab(w, id) {
            return Err("Wait for loading to finish, then remove pinning or Keep awake. To unload a split pane, close split view first.".into());
        }
        let Some(stamp) = self
            .state
            .session
            .tab(id)
            .and_then(|tab| live.view.document_stamp_for_source(&tab.url))
        else {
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
        // Executing JavaScript against a suspended document can leave the
        // callback pending until the next activation. Resume only this view
        // after consent and run a fresh edit check before releasing it.
        let Some(tab) = self.state.session.tab_mut(id) else {
            return Ok(());
        };
        let Some(live) = self.live.get_mut(&id) else {
            return Ok(());
        };
        if tab.sleeping {
            if live.shown || live.suspended_at.is_none() || live.view.capture_blocks_reclaim() {
                return Ok(());
            }
            live.cancel_sleep(tab);
            self.dirty = true;
            if !stamp.is_current() {
                return Ok(());
            }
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
        engine::security::edits(
            &live.view.core,
            !self.profile.private,
            move |risk, scroll| {
                queue(Msg::UnloadChecked(check, risk, scroll));
            },
        );
        Ok(())
    }

    pub(super) fn finish_unload(
        &mut self,
        check: Check,
        risk: bool,
        scroll: Option<i32>,
    ) -> Result<(), String> {
        let id = check.id;
        let issued = check.issued;
        let embedded = check.player.as_ref().is_some_and(PlayerWindow::embedded);
        let result = self.apply_unload(check, risk, scroll);
        if embedded {
            // A failed edit or transfer check must also release the hidden
            // player. Never retire a newer attempt from a late callback.
            self.native_players
                .retain(|p| p.tab != id || !p.pending || p.started > issued);
        }
        result
    }

    fn apply_unload(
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
        let (Some(w), Some(live)) = (self.state.session.window(window), self.live.get(&id)) else {
            return Ok(());
        };
        if self.closing.is_some()
            || w.active != active
            || live.epoch != epoch
            || live.suspended_at.is_some()
            || !stamp.is_current()
            || !self.can_unload_tab(w, id)
        {
            return Ok(());
        }
        downloads::refresh(&live.view.core);
        if risk || issued.elapsed() > Duration::from_secs(3) || downloads::active(id) {
            if self
                .native_players
                .iter()
                .any(|p| p.tab == id && p.pending && p.automatic && p.started <= issued)
            {
                if let Some(url) = self.state.session.tab(id).map(|tab| tab.url.clone()) {
                    self.stop_native_retry(id, &url);
                }
                return Ok(());
            }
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
            .is_some_and(|host| !host.ready_for_handoff() || live.view.capture_blocks_reclaim())
        {
            return Ok(());
        }
        if !stamp.is_current() {
            return Ok(());
        }
        if player.as_ref().is_some_and(PlayerWindow::embedded) {
            let Some(session) = self
                .native_players
                .iter_mut()
                .find(|p| p.tab == id && p.pending && p.started <= issued)
            else {
                return Ok(());
            };
            if session.automatic
                && self
                    .state
                    .session
                    .tab(id)
                    .is_none_or(|tab| !self.state.settings.auto_native_player_for(&tab.url))
            {
                return Ok(());
            }
            session.pending = false;
            if let Some(tab) = self.state.session.tab_mut(id) {
                if let Some(target) = model::player::local(&tab.url) {
                    tab.url = target.website();
                }
                tab.audio = false;
                tab.loading = false;
                tab.failed = false;
            }
        } else if !park(&mut self.state.session, window, id, active, scroll) {
            return Ok(());
        }
        if self
            .capture_pending
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            self.stop_capture();
        }
        self.eager.retain(|tab| *tab != id);
        self.live.remove(&id);
        if player.is_some() {
            ui::previews::clear(id);
        }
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
    automatic: bool,
}

impl App {
    /// Keep consent, the document stamp and all COM objects on the UI thread.
    /// The worker sends an owned handle to the selected player process.
    pub(super) fn move_video(
        &mut self,
        window: u64,
        id: u64,
        native: Option<crate::native_player::Source>,
    ) -> Result<(), String> {
        self.handoff_video(window, id, native, false)
    }

    pub(super) fn handoff_video(
        &mut self,
        window: u64,
        id: u64,
        native: Option<crate::native_player::Source>,
        automatic: bool,
    ) -> Result<(), String> {
        let Some(tab) = self.state.session.tab(id) else {
            return Ok(());
        };
        if self.profile.private
            || self.closing.is_some()
            || tab.sleeping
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
            .or_else(|| {
                native.as_ref().map(|s| match s {
                    crate::native_player::Source::Youtube(page)
                    | crate::native_player::Source::KickLive(page)
                    | crate::native_player::Source::KickVod(page)
                    | crate::native_player::Source::Twitch(page) => page.clone(),
                })
            })
            .ok_or("Use a direct public YouTube, Twitch or Kick link without a timestamp.")?;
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
        let prompt = if native.is_some() {
            format!("Play this public link signed out inside this tab?\n\n{target}\n\nAstra sends this link to an external helper. Once playback starts, Astra will try to unload this page to save memory. Save edits first. Chat and back history will close. Choose Play in native player again to return to the website.")
        } else {
            format!(
            "Open this public video in the experimental Servo player?\n\n{target}\n\n\
             This separate player runs outside the WebView2 sandbox. Avoid private links and sign-ins.\n\n\
             Bring the player window to the front within 20 seconds. Astra will check whether it can unload this page to release memory. \
             Playback may start over or require a click. Save any edits first. Chat and back history will close. Select the saved tab to reload it."
        )
        };
        let title = if native.is_some() {
            "Play in native player"
        } else {
            "Move video to WebRust2"
        };
        if (!automatic && !dialog::confirm(self.frames[&window].hwnd, title, &prompt))
            || !stamp.is_current()
        {
            return Ok(());
        }
        let (sender, launch) = std::sync::mpsc::sync_channel(1);
        let epoch = live.epoch;
        if let Some(source) = native {
            self.start_native(window, source, Some(sender), automatic)?;
        } else {
            Request::new(Engine::Mse, &target)?.open_tracked(Some(sender), tab.muted)?;
        }
        self.video_handoff = Some(Handoff {
            check: Box::new(Check {
                window,
                id,
                active: id,
                issued: Instant::now(),
                epoch,
                stamp,
                player: None,
            }),
            launch,
            source,
            automatic,
        });
        Ok(())
    }

    /// Use the shell's existing maintenance tick. A missing player, changed
    /// document or stale command leaves the page loaded.
    pub(super) fn pump_video_handoff(&mut self) {
        let Some(handoff) = self.video_handoff.take() else {
            return;
        };
        let id = handoff.check.id;
        if !self.advance_video_handoff(handoff) {
            // The receiver is gone. A muted worker can no longer attach to
            // this document and would otherwise block a retry for 24 seconds.
            self.native_players.retain(|p| p.tab != id || !p.pending);
        }
    }

    // True while waiting for playback or for the final edit check.
    fn advance_video_handoff(&mut self, mut handoff: Handoff) -> bool {
        let check = &mut handoff.check;
        let Some(live) = self.live.get(&check.id) else {
            return false;
        };
        if self.closing.is_some()
            || (handoff.automatic && !self.state.settings.auto_native_player_for(&handoff.source))
            || check.epoch != live.epoch
            || live.suspended_at.is_some()
            || !check.stamp.is_current()
            || !eligible(&self.state.session, check.window, check.id, check.active)
            || self
                .state
                .session
                .tab(check.id)
                .is_none_or(|tab| tab.url != handoff.source)
        {
            return false;
        }
        let disconnected = if check.player.is_none() {
            match handoff.launch.try_recv() {
                Ok(player) => {
                    check.player = Some(player);
                    false
                }
                Err(TryRecvError::Disconnected) => true,
                Err(TryRecvError::Empty) => false,
            }
        } else {
            false
        };
        if disconnected
            || check.issued.elapsed() > HANDOFF_WAIT
            || check.player.as_ref().is_some_and(|host| !host.running())
        {
            if handoff.automatic {
                self.stop_native_retry(check.id, &handoff.source);
            }
            return false;
        }
        if !check
            .player
            .as_ref()
            .is_some_and(PlayerWindow::ready_for_handoff)
        {
            self.video_handoff = Some(handoff);
            return true;
        }
        if live.view.capture_blocks_reclaim()
            || live
                .view
                .document_stamp_for_source(&handoff.source)
                .is_none()
            || !check.stamp.is_current()
        {
            return false;
        }
        let mut check = handoff.check;
        check.issued = Instant::now();
        engine::security::edits(
            &live.view.core,
            !self.profile.private,
            move |risk, scroll| {
                queue(Msg::UnloadChecked(check, risk, scroll));
            },
        );
        true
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

    #[test]
    fn unloading_a_background_sleeper_preserves_selection_and_saved_scroll() {
        let mut session = Session::default();
        let window = session.new_window(String::new());
        let active = session.window(window).unwrap().active;
        let id = session.new_tab(window, "https://example.org/".into(), false);
        let tab = session.tab_mut(id).unwrap();
        tab.sleeping = true;
        tab.scroll = 124;
        assert!(session.window(window).unwrap().can_unload_tab(id));
        assert!(park(&mut session, window, id, active, None));
        assert_eq!(session.window(window).unwrap().active, active);
        let tab = session.tab(id).unwrap();
        assert_eq!(tab.scroll, 124);
        assert!(tab.discarded);
        assert!(!park(&mut session, window, id, active, None));
    }

    #[test]
    fn unloading_a_background_stream_preserves_both_split_panes() {
        let mut session = Session::default();
        let window = session.new_window("https://example.org/left".into());
        let active = session.window(window).unwrap().active;
        let right = session.new_tab(window, "https://example.org/right".into(), false);
        let stream = session.new_tab(window, "https://www.twitch.tv/crittervision".into(), false);
        session.window_mut(window).unwrap().split = Some(stream);
        assert!(!park(&mut session, window, stream, active, None));

        session.window_mut(window).unwrap().split = Some(right);
        assert!(!park(&mut session, window, active, active, None));
        assert!(!park(&mut session, window, right, active, None));
        assert!(park(&mut session, window, stream, active, None));
        let w = session.window(window).unwrap();
        assert_eq!(w.active, active);
        assert_eq!(w.split, Some(right));
        assert!(session.tab(stream).unwrap().discarded);
    }
}
