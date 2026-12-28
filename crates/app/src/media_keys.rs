//! Foreground fallback for media commands that reach Astra's frame.
use crate::{media, queue, App, Live, Msg};
use engine::DocumentStamp;
use model::{navigation, Tab, Window};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    receiving_window: u64,
    id: u64,
    generation: u64,
    epoch: u64,
}

struct Pane {
    target: Target,
    stamp: DocumentStamp,
    playing: Option<bool>,
}

pub(super) struct Request {
    wid: u64,
    selection: (u64, Option<u64>),
    command: media::Command,
    issued: Instant,
    panes: [Option<Pane>; 2],
    fallback: Option<Target>,
}

fn live_media(tab: &Tab) -> bool {
    !tab.loading && !tab.sleeping && !tab.discarded && !tab.failed && navigation::allowed(&tab.url)
}

pub(super) fn accepts_track_command(window: &Window) -> bool {
    window.tabs.iter().any(|tab| {
        (tab.id == window.active || window.split == Some(tab.id))
            && live_media(tab)
            && supports_track_page(&tab.url)
    })
}

impl App {
    pub(super) fn media_key(&mut self, wid: u64, command: media::Command) {
        self.route_media_key(wid, None, command);
    }

    pub(super) fn media_key_from_pane(&mut self, wid: u64, id: u64) {
        self.route_media_key(wid, Some(id), media::Command::PlayPause);
    }

    fn route_media_key(&mut self, wid: u64, source: Option<u64>, command: media::Command) {
        let Some(window) = self.state.session.window(wid) else {
            return;
        };
        if source.is_some_and(|id| id != window.active && Some(id) != window.split) {
            return;
        }
        let split = window
            .split
            .filter(|id| *id != window.active)
            .and_then(|id| window.tabs.iter().find(|tab| tab.id == id));
        let mut visible_tabs = [window.active_tab(), split];
        if source.is_some() && source == window.split {
            visible_tabs.swap(0, 1);
        }
        let panes = visible_tabs.map(|tab| {
            let tab = tab?;
            let live = self.media_live(tab)?;
            live.shown.then_some(Pane {
                target: target(wid, tab, live),
                stamp: live.view.document_stamp()?,
                playing: None,
            })
        });
        let fallback = if is_track_command(command) {
            visible_tabs
                .into_iter()
                .zip(&panes)
                .find_map(|(tab, pane)| {
                    supports_track_page(&tab?.url).then_some(pane.as_ref()?.target)
                })
        } else {
            let audible = |tab: &Tab| {
                if !tab.audio {
                    return None;
                }
                self.media_live(tab).map(|live| target(wid, tab, live))
            };
            visible_tabs
                .iter()
                .zip(&panes)
                .find_map(|(tab, pane)| {
                    pane.as_ref()
                        .filter(|_| tab.is_some_and(|tab| tab.audio))
                        .map(|pane| pane.target)
                })
                .or_else(|| only_one(window.tabs.iter().filter_map(audible)))
                .or_else(|| {
                    only_one(
                        self.state
                            .session
                            .windows
                            .iter()
                            .flat_map(|window| &window.tabs)
                            .filter_map(audible),
                    )
                })
                .or_else(|| {
                    self.media_key_target
                        .filter(|target| target.receiving_window == wid)
                        .filter(|target| self.media_target(*target).is_some())
                })
                .or_else(|| panes.iter().flatten().next().map(|pane| pane.target))
        };

        self.media_key_ready(Request {
            wid,
            selection: (window.active, window.split),
            command,
            issued: Instant::now(),
            panes,
            fallback,
        });
    }

    pub(super) fn media_key_ready(&mut self, request: Request) {
        let Some(window) = self.state.session.window(request.wid) else {
            return;
        };
        if request.selection != (window.active, window.split)
            || request.issued.elapsed() > Duration::from_secs(1)
            || self
                .frames
                .get(&request.wid)
                .is_none_or(|frame| (unsafe { GetForegroundWindow() }) != frame.hwnd)
        {
            return;
        }
        let mut chosen = request.fallback;
        // Ask only when routing could select another tab. A single visible
        // player can receive transport immediately, including while muted.
        let ambiguous = request.panes.iter().flatten().count() > 1
            || request
                .panes
                .iter()
                .flatten()
                .any(|pane| Some(pane.target) != request.fallback);
        for index in 0..request.panes.len() {
            let Some(pane) = &request.panes[index] else {
                continue;
            };
            let Some((tab, live)) = self.media_target(pane.target) else {
                return;
            };
            if !pane.stamp.is_current() || !live.shown {
                return;
            }
            if tab.audio || pane.playing == Some(true) {
                chosen = Some(pane.target);
                break;
            }
            if ambiguous && pane.playing.is_none() {
                let core = live.view.core.clone();
                let pending = Rc::new(Cell::new(Some(request)));
                let complete = pending.clone();
                let handler =
                    ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
                        finish_probe(&complete, index, status.is_ok() && json == "true");
                        Ok(())
                    }));
                if unsafe { core.ExecuteScript(&media::hardware_probe_script(), &handler) }.is_err()
                {
                    finish_probe(&pending, index, false);
                }
                return;
            }
        }
        let Some(target) = chosen else {
            return;
        };
        let Some((tab, live)) = self.media_target(target) else {
            return;
        };
        if is_track_command(request.command) && (!live.shown || !supports_track_page(&tab.url)) {
            return;
        }
        let remember = tab.audio
            || request
                .panes
                .iter()
                .flatten()
                .any(|pane| pane.target == target && pane.playing == Some(true));
        media::hardware_command(&live.view.core, &tab.url, request.command);
        if remember {
            self.media_key_target = Some(target);
        }
    }

    fn media_live(&self, tab: &Tab) -> Option<&Live> {
        self.live.get(&tab.id).filter(|live| {
            live_media(tab) && live.suspended_at.is_none() && live.view.document_stamp().is_some()
        })
    }

    fn media_target(&self, target: Target) -> Option<(&Tab, &Live)> {
        let tab = self.state.session.tab(target.id)?;
        let live = self.media_live(tab)?;
        (live.generation == target.generation && live.epoch == target.epoch).then_some((tab, live))
    }
}

fn finish_probe(pending: &Cell<Option<Request>>, index: usize, playing: bool) {
    if let Some(mut request) = pending.take() {
        if let Some(pane) = &mut request.panes[index] {
            pane.playing = Some(playing);
        }
        queue(Msg::MediaKeyReady(request));
    }
}

fn target(wid: u64, tab: &Tab, live: &Live) -> Target {
    Target {
        receiving_window: wid,
        id: tab.id,
        generation: live.generation,
        epoch: live.epoch,
    }
}

fn is_track_command(command: media::Command) -> bool {
    matches!(
        command,
        media::Command::NextTrack | media::Command::PreviousTrack
    )
}

fn supports_track_page(address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else {
        return false;
    };
    url.scheme() == "https"
        && matches!(url.host_str(), Some("youtube.com" | "www.youtube.com"))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/watch"
        && ["v", "list"].into_iter().all(|name| {
            only_one(url.query_pairs().filter(|(key, _)| key.as_ref() == name))
                .is_some_and(|(_, value)| !value.is_empty())
        })
}

fn only_one<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}
