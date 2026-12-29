//! Public links only. The UI thread never receives signed playback URLs.
mod mpv;
mod resolver;
mod source;
mod tools;

use crate::{webrust2_routes::PlayerWindow, App};
pub(crate) use source::Source;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
        Arc,
    },
    thread::{self, JoinHandle},
};
use tools::Tools;
use ui::dialog;

pub(super) struct Session {
    owner: u64,
    source: Source,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl App {
    pub(super) fn native_menu(&mut self, wid: u64, id: u64, url: &str) -> Result<(), String> {
        let page = model::player::local(url).map(|p| p.website());
        if let Some(source) = Source::parse(page.as_deref().unwrap_or(url)) {
            return self.move_video(wid, id, Some(source));
        }
        let Some(input) = dialog::ask(
            self.frames[&wid].hwnd,
            "Play in native player",
            "Paste a public YouTube video or live Twitch channel link. Opens signed out in mpv.",
            "",
        ) else {
            return Ok(());
        };
        let source = Source::parse(&input)
            .ok_or("Use a direct public YouTube video or live Twitch channel link.")?;
        self.open_native(wid, source, None)
    }

    pub(super) fn open_native(
        &mut self,
        owner: u64,
        source: Source,
        launch: Option<SyncSender<PlayerWindow>>,
    ) -> Result<(), String> {
        if self.profile.private || self.closing.is_some() {
            return Err("Open the native player in a regular Astra window.".into());
        }
        if self.native_players.iter().any(|p| p.source == source) {
            return Err("This stream is already opening or playing in mpv.".into());
        }
        let page = match &source {
            Source::Youtube(page) | Source::Twitch(page) => page,
        };
        let muted = self
            .state
            .settings
            .muted_sites
            .contains(&model::navigation::origin(page))
            || (launch.is_some()
                && self
                    .state
                    .session
                    .window(owner)
                    .and_then(|w| w.active_tab())
                    .is_some_and(|t| t.muted));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let selected = source.clone();
        let worker = thread::Builder::new()
            .name("astra-native-player".into())
            .spawn(move || {
                let tools = Tools::discover(&selected)?;
                let urls = resolver::resolve(&tools, &selected, &stop)?;
                mpv::play(&tools, &selected, &urls, &stop, launch, muted)
            })
            .map_err(|_| "Could not start the native player worker.")?;
        self.native_players.push(Session {
            owner,
            source,
            cancel,
            worker: Some(worker),
        });
        Ok(())
    }

    pub(super) fn poll_native(&mut self) {
        self.native_players.retain_mut(|p| {
            if !p.worker.as_ref().is_some_and(JoinHandle::is_finished) {
                return true;
            }
            if let Some(worker) = p.worker.take() {
                let result = worker
                    .join()
                    .unwrap_or_else(|_| Err("The native player stopped unexpectedly.".into()));
                if let (Err(error), Some(frame), None) =
                    (result, self.frames.get(&p.owner), &self.closing)
                {
                    dialog::info(
                        frame.hwnd,
                        "Native player",
                        &format!(
                            "{error}\n\nTry again or open the link in Astra’s lightweight player."
                        ),
                    );
                }
            }
            false
        });
    }
}
