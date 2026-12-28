//! Windows controls are attached only by an explicit action on a particular
//! playing tab. No background discovery, private tabs or cross-navigation reuse.
mod os;

use crate::{dialog, media, queue, App, Msg};
use engine::{transport::Snapshot, DocumentStamp};
use std::time::{Duration, Instant};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::WM_APP};

pub(super) const BUTTON: u32 = WM_APP + 74;
const TIMEOUT: Duration = Duration::from_secs(4);

pub(super) struct Session {
    window: u64,
    hwnd: HWND,
    tab: u64,
    generation: u64,
    epoch: u64,
    url: String,
    document: DocumentStamp,
    cookie: usize,
    controls: Option<os::Controls>,
    last: Option<Snapshot>,
    pending: Option<Instant>,
}

impl Session {
    fn current(&self, app: &App) -> bool {
        !app.profile.private
            && self.document.is_current()
            && app
                .frames
                .get(&self.window)
                .is_some_and(|f| f.hwnd == self.hwnd)
            && app.state.session.window_for_tab(self.tab) == Some(self.window)
            && app.state.session.tab(self.tab).is_some_and(|tab| {
                !tab.loading
                    && !tab.failed
                    && !tab.discarded
                    && !tab.sleeping
                    && tab.url == self.url
            })
            && app.live.get(&self.tab).is_some_and(|live| {
                live.generation == self.generation
                    && live.epoch == self.epoch
                    && live.suspended_at.is_none()
            })
    }

    fn publish(&mut self, snapshot: Snapshot) -> windows::core::Result<()> {
        if self.last.as_ref() == Some(&snapshot) {
            return Ok(());
        }
        if self.controls.is_none() {
            self.controls = Some(os::Controls::new(self.hwnd, self.cookie)?);
        }
        if let Some(controls) = &self.controls {
            controls.update(&snapshot.title, &snapshot.artist, snapshot.playing)?;
            self.last = Some(snapshot);
        }
        Ok(())
    }
}

impl App {
    pub(super) fn has_transport(&self, id: u64) -> bool {
        self.transport
            .as_ref()
            .is_some_and(|s| s.tab == id && s.current(self))
    }

    pub(super) fn toggle_transport(&mut self, id: u64) {
        let disconnect = self.has_transport(id);
        self.transport = None;
        if disconnect || self.profile.private {
            return;
        }
        let Some(window) = self.state.session.window_for_tab(id) else {
            return;
        };
        let (Some(frame), Some(tab), Some(live)) = (
            self.frames.get(&window),
            self.state.session.tab(id),
            self.live.get(&id),
        ) else {
            return;
        };
        let Some(document) = live.view.document_stamp() else {
            return;
        };
        self.serial += 1;
        self.transport = Some(Session {
            window,
            hwnd: frame.hwnd,
            tab: id,
            url: tab.url.clone(),
            generation: live.generation,
            epoch: live.epoch,
            document,
            cookie: self.serial as usize,
            controls: None,
            last: None,
            pending: None,
        });
        self.poll_transport();
    }

    // Runs on the existing UI timer, with at most one observation in flight.
    pub(super) fn poll_transport(&mut self) {
        let Some(s) = self.transport.as_ref() else {
            return;
        };
        if !s.current(self) {
            self.transport = None;
            return;
        }
        let cookie = s.cookie;
        if let Some(started) = s.pending {
            if started.elapsed() >= TIMEOUT {
                self.accept_transport_snapshot(cookie, None);
            }
            return;
        }
        let core = &self.live[&s.tab].view.core;
        let scheduled = engine::transport::observe(core, &s.url, move |snapshot| {
            queue(Msg::TransportSnapshot(cookie, snapshot));
        });
        if scheduled.is_err() {
            self.accept_transport_snapshot(cookie, None);
        } else if let Some(s) = self.transport.as_mut() {
            s.pending = Some(Instant::now());
        }
    }

    pub(super) fn accept_transport_snapshot(&mut self, cookie: usize, result: Option<Snapshot>) {
        let Some(session) = self.transport.as_ref().filter(|s| s.cookie == cookie) else {
            return;
        };
        if !session.current(self) {
            self.transport = None;
            return;
        }
        let Some(mut session) = self.transport.take() else {
            return;
        };
        let first = session.last.is_none();
        if session
            .pending
            .take()
            .is_some_and(|start| start.elapsed() >= TIMEOUT)
            || result.is_none()
        {
            if first {
                dialog::info(
                    session.hwnd,
                    "Windows media controls",
                    "Start playback on this page, then choose Share playback with Windows again.",
                );
            }
            return;
        }
        if let Some(snapshot) = result {
            if let Err(error) = session.publish(snapshot) {
                if first {
                    dialog::info(
                        session.hwnd,
                        "Windows media controls",
                        &format!(
                            "Windows could not connect playback controls ({:#x}).",
                            error.code().0
                        ),
                    );
                }
                return;
            }
            self.transport = Some(session);
        }
    }

    pub(super) fn transport_button(&mut self, window: u64, cookie: usize, command: media::Command) {
        let Some(session) = self
            .transport
            .as_ref()
            .filter(|s| s.cookie == cookie && s.window == window && s.controls.is_some())
        else {
            return;
        };
        if !session.current(self) {
            self.transport = None;
            return;
        }
        // This owner was selected explicitly. A foreground tab change must
        // not reroute a queued Windows command to unrelated content.
        media::hardware_command(&self.live[&session.tab].view.core, &session.url, command);
    }
}
