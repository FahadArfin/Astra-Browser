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
use windows::core::HSTRING;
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
    playback: Option<Playback>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Playback {
    Playing,
    Paused,
    Inactive,
}

pub(super) struct Request {
    wid: u64,
    selection: (u64, Option<u64>),
    command: media::Command,
    issued: Instant,
    panes: [Option<Pane>; 2],
    audible: Option<Target>,
    recent: Option<Target>,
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
        let track = is_track_command(command);
        let panes = visible_tabs.map(|tab| {
            let tab = tab?;
            if track && !supports_track_page(&tab.url) {
                return None;
            }
            let live = self.media_live(tab)?;
            live.shown.then_some(Pane {
                target: target(wid, tab, live),
                stamp: live.view.document_stamp()?,
                playback: None,
            })
        });
        let audible = if track {
            None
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
        };
        let recent = self
            .media_key_target
            .filter(|target| !track && target.receiving_window == wid);

        self.media_key_ready(Request {
            wid,
            selection: (window.active, window.split),
            command,
            issued: Instant::now(),
            panes,
            audible,
            recent,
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
        let mut chosen = None;
        let mut paused = None;
        let allow_resume = matches!(
            request.command,
            media::Command::Play | media::Command::PlayPause
        );
        let audible = request
            .audible
            .filter(|target| self.media_target(*target).is_some_and(|(tab, _)| tab.audio));
        let recent = request
            .recent
            .filter(|target| self.media_target(*target).is_some());
        let fallback = audible.or(recent);
        // Ask only when routing could select another tab. A single visible
        // player can receive transport immediately, including while muted.
        let first_visible = request
            .panes
            .iter()
            .flatten()
            .next()
            .map(|pane| pane.target);
        let ambiguous = request.panes.iter().flatten().count() > 1
            || (first_visible.is_some() && fallback.is_some() && first_visible != fallback);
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
            if tab.audio || pane.playback == Some(Playback::Playing) {
                chosen = Some(pane.target);
                break;
            }
            if pane.playback == Some(Playback::Paused) && paused.is_none() {
                paused = Some(pane.target);
            }
            if ambiguous && pane.playback.is_none() {
                let lightweight = model::player::local(&tab.url).is_some();
                let core = live.view.core.clone();
                let pending = Rc::new(Cell::new(Some(request)));
                let complete = pending.clone();
                let handler =
                    ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
                        let playback = match (status.is_ok(), json.as_str()) {
                            (true, "1") => Playback::Playing,
                            (true, "2") => Playback::Paused,
                            _ => Playback::Inactive,
                        };
                        finish_probe(&complete, index, playback);
                        Ok(())
                    }));
                if engine::player_frame::execute(
                    &core,
                    &media_session_probe_script(lightweight, allow_resume),
                    &handler,
                )
                .is_err()
                {
                    finish_probe(&pending, index, Playback::Inactive);
                }
                return;
            }
        }
        // Play can resume a confirmed visible player in preference to an old
        // paused target. Keep live background audio ahead of both.
        let fallback = if allow_resume {
            audible.or(paused).or(recent)
        } else {
            fallback.or(paused)
        };
        let Some(target) = chosen.or(fallback).or(first_visible) else {
            return;
        };
        let Some((tab, live)) = self.media_target(target) else {
            return;
        };
        if is_track_command(request.command) && (!live.shown || !supports_track_page(&tab.url)) {
            return;
        }
        let remember = tab.audio
            || (allow_resume && paused == Some(target))
            || request
                .panes
                .iter()
                .flatten()
                .any(|pane| pane.target == target && pane.playback == Some(Playback::Playing));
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

fn media_session_probe_script(lightweight: bool, allow_resume: bool) -> HSTRING {
    // A single ready player can be identified without a layout query.
    // Prior playback distinguishes a resumable player from untouched media.
    const QUICK_PROBE: &str = r#"
        const videos = document.getElementsByTagName('video');
        const audios = document.getElementsByTagName('audio');
        const video = videos.item(0);
        const audio = audios.item(0);
        let only = null;
        if (video && !audio && !videos.item(1)) only = video;
        if (audio && !video && !audios.item(1)) only = audio;
        const pip = document.pictureInPictureElement;
        const ready = only instanceof HTMLMediaElement && (!pip || pip === only)
            && !only.ended && !only.error
            && only.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA
            && !(only.loop && (only.muted || only.volume === 0));
        if (ready) {
            if (!only.paused) return 1;
            if (allowResume && ((lightweight && only instanceof HTMLVideoElement
                && only.videoWidth > 0) || only.played.length > 0)) return 2;
        }
    "#;
    let playing = media::hardware_probe_script();
    HSTRING::from(format!(
        "(() => {{
            const lightweight = {lightweight};
            const allowResume = {allow_resume};
            {QUICK_PROBE}
            if (!ready && (video || audio || pip) && ({playing})) return 1;
            const session = navigator.mediaSession;
            return session?.playbackState === 'paused' && !!session.metadata ? 2 : 0;
        }})()"
    ))
}

fn finish_probe(pending: &Cell<Option<Request>>, index: usize, playback: Playback) {
    if let Some(mut request) = pending.take() {
        if let Some(pane) = &mut request.panes[index] {
            pane.playback = Some(playback);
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
