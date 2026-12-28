//! Opt-in floating video on explicit tab switches. Media checks only queue a
//! result. The app validates that the same document and switch are still current.

use super::{media, navigation, queue, App, Frame, Live, Msg};
use engine::DocumentStamp;
use std::cell::Cell;
use std::ptr::null_mut;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;
use windows::Win32::Foundation::HWND as Parent;
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

const CHECK_TIMEOUT: Duration = Duration::from_secs(1);
static PLAYBACK_SCRIPT: LazyLock<HSTRING> = LazyLock::new(media::auto_float_script);

thread_local! {
    static PLAYBACK_DEADLINE: Cell<Option<(usize, Check)>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Check {
    window: u64,
    video: u64,
    epoch: u64,
    token: u64,
    issued: Instant,
}

impl Check {
    fn is_fresh(self, now: Instant) -> bool {
        now.duration_since(self.issued) < CHECK_TIMEOUT
    }
}

struct PlaybackDeadline(usize);

impl PlaybackDeadline {
    fn arm(check: Check) -> Self {
        // Use the existing maintenance deadline if timer registration fails.
        let remaining = CHECK_TIMEOUT.saturating_sub(check.issued.elapsed());
        let delay = remaining.as_millis() as u32 + 1;
        let timer = unsafe { SetTimer(null_mut(), 0, delay, Some(playback_deadline)) };
        if timer != 0 {
            PLAYBACK_DEADLINE.set(Some((timer, check)));
        }
        Self(timer)
    }
}

impl Drop for PlaybackDeadline {
    fn drop(&mut self) {
        if PLAYBACK_DEADLINE
            .get()
            .is_some_and(|(timer, _)| timer == self.0)
        {
            PLAYBACK_DEADLINE.set(None);
            unsafe { KillTimer(null_mut(), self.0) };
        }
    }
}

unsafe extern "system" fn playback_deadline(_: HWND, _: u32, timer: usize, _: u32) {
    let Some((_, check)) = PLAYBACK_DEADLINE
        .get()
        .filter(|(active, check)| *active == timer && !check.is_fresh(Instant::now()))
    else {
        return;
    };
    PLAYBACK_DEADLINE.set(None);
    unsafe { KillTimer(null_mut(), timer) };
    queue(Msg::AutoFloat(check, false));
}

struct Floating {
    window: u64,
    source: u64,
    video: u64,
    index: usize,
    original_group: Option<u64>,
    floating_group: Option<u64>,
}

struct Flight {
    check: Check,
    started: Instant,
    generation: u64,
    document: DocumentStamp,
    _deadline: PlaybackDeadline,
}

#[derive(Default)]
pub(super) struct AutoFloat {
    // One candidate may keep its outgoing surface visible offscreen. An
    // obsolete script holds the slot until completion, timeout or teardown.
    pending: Option<Check>,
    in_flight: Option<Flight>,
    floating: Option<Floating>,
}

impl AutoFloat {
    pub(super) fn inspecting(&self, id: u64, epoch: u64) -> bool {
        self.pending
            .is_some_and(|p| p.video == id && p.epoch == epoch && p.is_fresh(Instant::now()))
    }
}

impl App {
    pub(super) fn expire_auto_float(&mut self) -> Result<(), String> {
        let candidate = self.auto_float.pending;
        if candidate.is_none() && self.auto_float.in_flight.is_none() {
            return Ok(());
        }
        self.start_auto_float_check();
        if let Some(check) = candidate.filter(|_| self.auto_float.pending.is_none()) {
            return self.release_auto_float_surface(check);
        }
        Ok(())
    }

    /// Begin the check after selecting the next tab and before hiding the video.
    pub(super) fn maybe_auto_float(&mut self, wid: u64, previously_active: u64) {
        if !self.state.settings.auto_float_video
            || self
                .state
                .session
                .window(wid)
                .is_none_or(|window| window.active == previously_active)
        {
            return;
        }
        // A window can outlive the player if the tab is closed or moved out.
        if self.auto_float.floating.as_ref().is_some_and(|floating| {
            self.state
                .session
                .window(floating.window)
                .is_none_or(|window| !window.tabs.iter().any(|tab| tab.id == floating.video))
        }) {
            self.auto_float.floating = None;
        }
        let issued = Instant::now();
        // Keep inspecting the original outgoing player across fast A → B → C
        // switches. Returning to A or changing its document invalidates it.
        if self.auto_float.pending.is_some_and(|check| {
            check.window == wid && self.current_auto_float_check(check, issued).is_some()
        }) {
            self.start_auto_float_check();
            return;
        }
        self.auto_float.pending = None;
        let Some(live) = self.auto_float_source(wid, previously_active) else {
            return;
        };
        let epoch = live.epoch;
        self.serial += 1;
        self.auto_float.pending = Some(Check {
            window: wid,
            video: previously_active,
            epoch,
            token: self.serial,
            issued,
        });
        self.start_auto_float_check();
    }

    fn current_auto_float_check(&self, check: Check, now: Instant) -> Option<&Live> {
        if !check.is_fresh(now) {
            return None;
        }
        self.auto_float_source(check.window, check.video)
            .filter(|live| live.epoch == check.epoch)
    }

    fn start_auto_float_check(&mut self) {
        let now = Instant::now();
        if self.auto_float.in_flight.as_ref().is_some_and(|flight| {
            now.duration_since(flight.started) >= CHECK_TIMEOUT
                || self
                    .live
                    .get(&flight.check.video)
                    .is_none_or(|live| live.generation != flight.generation)
        }) {
            self.auto_float.in_flight = None;
        }
        let Some(check) = self.auto_float.pending else {
            return;
        };
        if self
            .auto_float
            .in_flight
            .as_ref()
            .is_some_and(|flight| flight.check == check && !flight.document.is_current())
        {
            self.auto_float.pending = None;
            return;
        }
        let Some(live) = self.current_auto_float_check(check, now) else {
            self.auto_float.pending = None;
            return;
        };
        if self.auto_float.in_flight.is_some() {
            return;
        }
        let Some(document) = live.view.document_stamp() else {
            self.auto_float.pending = None;
            return;
        };
        let generation = live.generation;
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
            queue(Msg::AutoFloat(check, status.is_ok() && result == "true"));
            Ok(())
        }));
        if engine::player_frame::execute(&live.view.core, &PLAYBACK_SCRIPT, &handler).is_ok() {
            self.auto_float.in_flight = Some(Flight {
                check,
                started: now,
                generation,
                document,
                _deadline: PlaybackDeadline::arm(check),
            });
        } else {
            self.auto_float.pending = None;
        }
    }

    pub(super) fn finish_auto_float(&mut self, check: Check, playing: bool) -> Result<(), String> {
        if self
            .auto_float
            .in_flight
            .as_ref()
            .is_none_or(|flight| flight.check != check)
        {
            return Ok(());
        }
        let document = self.auto_float.in_flight.take().unwrap().document;
        if self.auto_float.pending != Some(check) {
            return self.expire_auto_float();
        }
        self.auto_float.pending = None;
        if playing
            && document.is_current()
            && self
                .current_auto_float_check(check, Instant::now())
                .is_some()
        {
            return self.float_tab(check.window, check.video, true);
        }
        self.release_auto_float_surface(check)
    }

    fn release_auto_float_surface(&mut self, check: Check) -> Result<(), String> {
        let Some(live) = self.live.get_mut(&check.video).filter(|live| live.shown) else {
            return Ok(());
        };
        let Some(frame) = self.frames.get(&check.window) else {
            return self.sync();
        };
        let Some(tab) = self.state.session.window(check.window).and_then(|window| {
            if window.active == check.video || window.split == Some(check.video) {
                return None;
            }
            window.tabs.iter().find(|tab| tab.id == check.video)
        }) else {
            return self.sync();
        };
        if live.epoch != check.epoch || live.parent != frame.hwnd {
            return self.sync();
        }
        if self
            .capture_pending
            .as_ref()
            .is_some_and(|capture| capture.id == check.video && capture.timer != 0)
        {
            return Ok(());
        }
        // A preview still uses the ordinary transition. Otherwise this switch
        // was already laid out and only the outgoing controller needs hiding.
        if self.state.settings.tab_previews
            && !self.profile.private
            && !tab.audio
            && !tab.keep_awake
            && !tab.url.starts_with(model::player::ROOT)
            && ui::previews::should_capture(tab.id)
        {
            return self.sync();
        }
        if unsafe { live.view.controller.SetIsVisible(false) }.is_err() {
            return self.sync();
        }
        live.shown = false;
        live.hidden.get_or_insert_with(Instant::now);
        Ok(())
    }

    fn auto_float_source(&self, wid: u64, id: u64) -> Option<&Live> {
        if !self.state.settings.auto_float_video
            || self.closing.is_some()
            || self.auto_float.floating.is_some()
        {
            return None;
        }
        let window = self.state.session.window(wid)?;
        let frame = self.frames.get(&wid)?;
        if window.active == id
            || window.tabs.len() < 2
            || window.active_tab().is_none()
            || window.split.is_some()
            || frame.fullscreen
        {
            return None;
        }
        let live = self.live.get(&id)?;
        if !live.shown || live.parent != frame.hwnd || live.suspended_at.is_some() {
            return None;
        }
        let tab = window.tabs.iter().find(|tab| tab.id == id)?;
        if tab.loading
            || tab.failed
            || tab.sleeping
            || tab.discarded
            || !navigation::allowed(&tab.url)
        {
            return None;
        }
        if unsafe {
            GetForegroundWindow() != frame.hwnd
                || IsIconic(frame.hwnd) != 0
                || (GetWindowLongW(frame.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST) != 0
        } {
            return None;
        }
        Some(live)
    }

    pub(super) fn float_tab(&mut self, wid: u64, id: u64, automatic: bool) -> Result<(), String> {
        let Some(source) = self.frames.get(&wid) else {
            return Ok(());
        };
        let Some(window) = self.state.session.window(wid).filter(|window| {
            window
                .tabs
                .iter()
                .any(|tab| tab.id == id && navigation::allowed(&tab.url))
        }) else {
            return Ok(());
        };

        if window.tabs.len() == 1 {
            if automatic {
                return self.sync();
            }
            source.float_existing();
            self.dirty = true;
            return self.sync();
        }

        let bounds = source.floating_bounds();
        // Save only the fields changed by detach so a large source window's
        // tab records and history are never copied into a rollback snapshot.
        let index = window.tabs.iter().position(|tab| tab.id == id).unwrap();
        let original_group = window.tabs[index].group;
        let original_selection = (window.active, window.split, window.workspace.clone());
        let next_id = self.state.session.next_id;
        let Some(destination) = self.state.session.detach(id) else {
            return self.sync();
        };
        let window = self.state.session.window_mut(destination).unwrap();
        window.bounds = bounds;
        let floating_group = window.tabs[0].group;
        let frame = Frame::new_floating(
            window,
            &self.state.settings,
            self.profile.private,
            automatic,
        )
        .and_then(|frame| {
            if automatic {
                let live = self.live.get_mut(&id).ok_or("The player is unavailable.")?;
                reparent_player(live, frame.hwnd)?;
            }
            Ok(frame)
        });
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                // detach appended this window and moved exactly one tab.
                let mut detached = self.state.session.windows.pop().unwrap();
                let mut tab = detached.tabs.pop().unwrap();
                tab.group = original_group;
                let source = self.state.session.window_mut(wid).unwrap();
                source.tabs.insert(index, tab);
                (source.active, source.split, source.workspace) = original_selection;
                self.state.session.next_id = next_id;
                self.sync()?;
                if automatic {
                    return Ok(());
                }
                return Err(error);
            }
        };
        self.frames.insert(destination, frame);
        self.dirty = true;
        if automatic {
            self.auto_float.floating = Some(Floating {
                window: destination,
                source: wid,
                video: id,
                index,
                original_group,
                floating_group,
            });
        }
        self.sync()
    }

    /// Closing a standalone automatic float sends its tab back to the browser.
    pub(super) fn return_auto_float(&mut self, wid: u64) -> Result<bool, String> {
        let Some(id) = self
            .auto_float
            .floating
            .as_ref()
            .filter(|float| float.window == wid)
            .map(|float| float.video)
        else {
            return Ok(false);
        };
        self.return_auto_float_tab(wid, id)
    }

    pub(super) fn return_auto_float_tab(&mut self, wid: u64, id: u64) -> Result<bool, String> {
        let Some(floating) = self
            .auto_float
            .floating
            .as_ref()
            .filter(|float| float.window == wid && float.video == id)
        else {
            return Ok(false);
        };
        let session = &mut self.state.session;
        let Some(index) = session.windows.iter().position(|window| {
            window.id == wid && window.tabs.len() == 1 && window.tabs[0].id == id
        }) else {
            return Ok(false);
        };
        let source = floating.source;
        let Some(floating_hwnd) = self.frames.get(&wid).map(|frame| frame.hwnd) else {
            return Ok(false);
        };
        let Some(parent) = self.frames.get(&source).map(|frame| frame.hwnd) else {
            return Ok(false);
        };
        if session.window(source).is_none() || self.closing.is_some() {
            return Ok(false);
        }

        let was_foreground = unsafe { GetForegroundWindow() == floating_hwnd };
        // Reparent before removing the floating frame. On failure it still owns
        // the controller and the window can remain open for another attempt.
        if let Some(live) = self.live.get_mut(&id) {
            reparent_player(live, parent)?;
        }

        let floating = self.auto_float.floating.take().unwrap();
        let mut detached = session.windows.remove(index);
        let mut tab = detached.tabs.pop().unwrap();
        let window = session.window_mut(source).unwrap();
        let original_group_exists = window
            .groups
            .iter()
            .any(|group| Some(group.id) == floating.original_group);
        if tab.group == floating.floating_group && original_group_exists {
            tab.group = floating.original_group;
        } else {
            let group = detached
                .groups
                .into_iter()
                .find(|group| Some(group.id) == tab.group);
            tab.group = group.as_ref().map(|group| group.id);
            window.groups.extend(group);
        }
        let pinned = window.tabs.iter().take_while(|tab| tab.pinned).count();
        let index = if tab.pinned {
            floating.index.min(pinned)
        } else {
            floating.index.clamp(pinned, window.tabs.len())
        };
        window.tabs.insert(index, tab);

        // Activation can change during the controller call. Respect any new
        // foreground window and only select the returned tab if focus came back.
        if was_foreground {
            unsafe {
                if GetForegroundWindow() == floating_hwnd {
                    if IsIconic(parent) != 0 {
                        ShowWindow(parent, SW_RESTORE);
                    }
                    SetForegroundWindow(parent);
                }
            }
            if unsafe { GetForegroundWindow() == parent } {
                session.select(id);
            }
        }
        self.dirty = true;
        self.sync()?;
        if was_foreground && unsafe { GetForegroundWindow() == parent } {
            self.focus_view(source);
        }
        Ok(true)
    }
}

fn reparent_player(live: &mut Live, parent: HWND) -> Result<(), String> {
    if live.parent != parent {
        unsafe { live.view.controller.SetParentWindow(Parent(parent)) }
            .map_err(|error| format!("Could not move the live player. {error}"))?;
        live.parent = parent;
        live.bounds = None;
        let _ = unsafe { live.view.controller.NotifyParentWindowPositionChanged() };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_checks_are_bounded_to_the_outgoing_view_epoch() {
        let issued = Instant::now();
        let check = Check {
            window: 1,
            video: 3,
            epoch: 4,
            token: 1,
            issued,
        };
        let state = AutoFloat {
            pending: Some(check),
            ..AutoFloat::default()
        };
        assert!(check.is_fresh(issued + Duration::from_millis(999)));
        assert!(!check.is_fresh(issued + CHECK_TIMEOUT));
        assert!(state.inspecting(3, 4));
        assert!(!state.inspecting(2, 4));
        assert!(!state.inspecting(3, 5));
    }
}
