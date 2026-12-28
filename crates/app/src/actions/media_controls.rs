use super::*;
use engine::DocumentStamp;
use std::cell::Cell;
use std::collections::BinaryHeap;
use std::time::Duration;
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;

const TITLE: &str = "Media controls";
const DISCOVERY_LIMIT: usize = 12;
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(600);

struct Target {
    id: u64,
    epoch: u64,
    document: DocumentStamp,
    audio: bool,
    lightweight: bool,
    player: Player,
    segments_only: Option<crate::segments::Video>,
}

impl Target {
    fn capture(tab: &model::Tab, live: &Live, document: DocumentStamp) -> Self {
        Self {
            id: tab.id,
            epoch: live.epoch,
            document,
            // Browser audio-change events already maintain the native audio indicator.
            audio: tab.audio && !tab.muted && !live.muted,
            lightweight: model::player::local(&tab.url).is_some(),
            player: Player::Unknown,
            segments_only: None,
        }
    }

    fn for_committed_video(tab: &model::Tab, live: &Live) -> Option<Self> {
        let (source, document) = live.view.committed_document_source()?;
        let mut target = Self::capture(tab, live, document);
        target.segments_only = Some(crate::segments::video_at_source(&source)?);
        Some(target)
    }

    fn eligible(tab: &model::Tab, live: &Live) -> bool {
        !tab.sleeping && !tab.discarded && !tab.failed && live.suspended_at.is_none()
    }

    fn core<'a>(&self, app: &'a App) -> Option<&'a ICoreWebView2> {
        if self.segments_only.is_some() {
            return None;
        }
        self.current(app).map(|(_, live)| &live.view.core)
    }

    fn current<'a>(&self, app: &'a App) -> Option<(&'a model::Tab, &'a Live)> {
        let live = app.live.get(&self.id)?;
        let tab = app.state.session.tab(self.id)?;
        self.is_current(tab, live).then_some((tab, live))
    }

    fn is_current(&self, tab: &model::Tab, live: &Live) -> bool {
        live.epoch == self.epoch && self.document.is_current() && Self::eligible(tab, live)
    }

    fn detected_playback(&self, tab: &model::Tab) -> bool {
        tab.audio || self.player >= Player::Quiet
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Player {
    #[default]
    Unknown,
    Ready,
    Quiet,
    Muted,
    Playing,
}

pub(crate) struct MediaControlsReady {
    window: u64,
    hwnd: HWND,
    selected: u64,
    sequence: u64,
    require_foreground: bool,
    selected_generation: Option<u64>,
    waited_for_document: bool,
    targets: Vec<Target>,
}

struct Discovery {
    timer: usize,
    started: Instant,
    pending: Cell<usize>,
    result: RefCell<Option<MediaControlsReady>>,
}

thread_local! {
    static DISCOVERY: RefCell<Option<Rc<Discovery>>> = const { RefCell::new(None) };
    static SEQUENCE: Cell<u64> = const { Cell::new(0) };
}

impl Discovery {
    fn start(result: MediaControlsReady, pending: usize) -> Result<Rc<Self>, MediaControlsReady> {
        let started = Instant::now();
        let timer = unsafe { SetTimer(null_mut(), 0, 100, Some(discovery_expired)) };
        if timer == 0 {
            return Err(result);
        }
        let check = Rc::new(Self {
            timer,
            started,
            pending: Cell::new(pending),
            result: RefCell::new(Some(result)),
        });
        DISCOVERY.with(|active| active.replace(Some(check.clone())));
        Ok(check)
    }

    fn observe(&self, index: usize, player: Player) {
        if let Some(result) = self.result.borrow_mut().as_mut() {
            result.targets[index].player = player;
        }
        self.pending.set(self.pending.get() - 1);
        if self.pending.get() == 0 {
            self.finish();
        }
    }

    fn finish(&self) {
        if let Some(result) = self.result.borrow_mut().take() {
            queue(Msg::MediaControlsReady(result));
        }
        DISCOVERY.with(|active| {
            let mut active = active.borrow_mut();
            if active
                .as_ref()
                .is_some_and(|check| std::ptr::eq(check.as_ref(), self))
            {
                active.take();
            }
        });
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        unsafe { KillTimer(null_mut(), self.timer) };
    }
}

unsafe extern "system" fn discovery_expired(_: HWND, _: u32, timer: usize, _: u32) {
    let active = DISCOVERY.with(|active| active.borrow().clone());
    let active =
        active.filter(|check| check.timer == timer && check.started.elapsed() >= DISCOVERY_TIMEOUT);
    if let Some(check) = active {
        check.finish();
    }
}

fn probe_player(core: &ICoreWebView2, complete: impl FnOnce(Player) + 'static) {
    // Sample the controlled document without layout, codec queries or listeners.
    static SCRIPT: std::sync::LazyLock<HSTRING> = std::sync::LazyLock::new(|| {
        HSTRING::from(
            r#"(() => {
        let state = 0;
        let remaining = 40;
        for (const tag of ['video', 'audio']) {
            const elements = document.getElementsByTagName(tag);
            for (let i = 0; i < elements.length && remaining > 0; ++i, --remaining) {
                const player = elements[i];
                if (!(player.readyState || player.currentSrc || player.srcObject
                    || player.hasAttribute('src') || player.querySelector('source[src]'))) continue;
                if (player.paused || player.ended) state = Math.max(state, 1);
                else if (player.muted) state = Math.max(state, 3);
                else if (player.volume === 0) state = Math.max(state, 2);
                else return 4;
            }
        }
        return state;
    })()"#,
        )
    });
    let done = Rc::new(Cell::new(Some(complete)));
    let finish = done.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
        if let Some(complete) = finish.take() {
            let player = match (status.is_ok(), result.as_str()) {
                (true, "1") => Player::Ready,
                (true, "2") => Player::Quiet,
                (true, "3") => Player::Muted,
                (true, "4") => Player::Playing,
                _ => Player::Unknown,
            };
            complete(player);
        }
        Ok(())
    }));
    if engine::player_frame::execute(core, &SCRIPT, &handler).is_err() {
        if let Some(complete) = done.take() {
            complete(Player::Unknown);
        }
    }
}

#[derive(Clone, Copy)]
enum GlobalControl {
    Pause(PauseScope),
    MuteAudible,
    ClearMute,
}

#[derive(Clone, Copy)]
enum PauseScope {
    Detected,
    All,
    Except(u64),
}

#[derive(Clone, Copy)]
enum Control {
    WindowsTransport,
    Transport(media::Command),
    Pip,
    Float,
    Statistics,
    SetVolume,
    ShowTab,
    PauseOtherTabs,
    EncryptedCapabilities,
    EncryptedComponent,
    StreamingTools,
    PauseTab,
    SetTabMute(bool),
    MuteOtherTabs,
}

#[derive(Clone, Copy)]
enum StreamingTool {
    Segments,
    Dislikes(crate::dislikes::VideoId),
    Emotes,
    TwitchChatEmotes,
    TwitchChat,
}

fn twitch_chat_url(address: &str) -> Option<String> {
    use model::player::{self, Target};

    let Target::Twitch(login) = player::local(address).or_else(|| player::from_site(address))?
    else {
        return None;
    };
    Some(format!("https://www.twitch.tv/popout/{login}/chat"))
}

fn pick<T: Copy>(hwnd: HWND, title: &str, choices: &[(&str, T)]) -> Option<T> {
    let labels: Vec<_> = choices
        .iter()
        .map(|(label, _)| (*label).to_owned())
        .collect();
    dialog::pick(hwnd, title, &labels).and_then(|i| choices.get(i).map(|(_, action)| *action))
}

impl App {
    pub(super) fn media_controls(&mut self, wid: u64, hwnd: HWND, id: u64) -> Result<(), String> {
        DISCOVERY.with(|active| active.borrow_mut().take());
        let sequence = SEQUENCE.with(|last| {
            let next = last.get().wrapping_add(1);
            last.set(next);
            next
        });
        let mut result = MediaControlsReady {
            window: wid,
            hwnd,
            selected: id,
            sequence,
            require_foreground: unsafe { GetForegroundWindow() } == hwnd,
            selected_generation: None,
            waited_for_document: false,
            targets: Vec::with_capacity(self.live.len()),
        };
        let mut probes = BinaryHeap::with_capacity(DISCOVERY_LIMIT);
        let tabs = self.state.session.windows.iter().flat_map(|window| {
            window
                .tabs
                .iter()
                .map(move |tab| (tab, tab.id == window.active || Some(tab.id) == window.split))
        });
        for (tab, active_pane) in tabs {
            let Some(live) = self.live.get(&tab.id) else {
                continue;
            };
            if !Target::eligible(tab, live) {
                continue;
            }
            if tab.id == id {
                result.selected_generation = Some(live.generation);
            }
            let Some(document) = live.view.document_stamp() else {
                continue;
            };
            let target = Target::capture(tab, live, document);
            let lightweight = target.lightweight;
            let visible = active_pane && live.shown;
            // A background lightweight route is already selectable. Sample its
            // provider frame only when it is selected or visible.
            if !target.audio && (!lightweight || visible || tab.id == id) {
                let priority = if tab.id == id {
                    Some(0)
                } else if lightweight || tab.muted || live.muted || tab.audio {
                    Some(1)
                } else if matches!(
                    live.origin.as_str(),
                    "https://youtube.com"
                        | "https://www.youtube.com"
                        | "https://m.youtube.com"
                        | "https://twitch.tv"
                        | "https://www.twitch.tv"
                        | "https://m.twitch.tv"
                        | "https://kick.com"
                        | "https://www.kick.com"
                ) {
                    Some(2)
                } else if visible {
                    Some(3)
                } else {
                    None
                };
                if let Some(priority) = priority {
                    let candidate = (priority, result.targets.len());
                    if probes.len() < DISCOVERY_LIMIT {
                        probes.push(candidate);
                    } else if probes.peek().is_some_and(|worst| candidate < *worst) {
                        probes.pop();
                        probes.push(candidate);
                    }
                }
            }
            result.targets.push(target);
        }
        if probes.is_empty() {
            return self.finish_media_controls(result);
        }
        let check = match Discovery::start(result, probes.len()) {
            Ok(check) => check,
            Err(result) => return self.finish_media_controls(result),
        };
        for (_, index) in probes.into_sorted_vec() {
            let core = check
                .result
                .borrow()
                .as_ref()
                .and_then(|result| result.targets[index].core(self))
                .cloned();
            let Some(core) = core else {
                check.observe(index, Player::Unknown);
                continue;
            };
            let weak = Rc::downgrade(&check);
            probe_player(&core, move |player| {
                if let Some(check) = weak.upgrade() {
                    check.observe(index, player);
                }
            });
        }
        Ok(())
    }

    pub(crate) fn finish_media_controls(
        &mut self,
        mut result: MediaControlsReady,
    ) -> Result<(), String> {
        let wid = result.window;
        let hwnd = result.hwnd;
        let id = result.selected;
        if result.sequence != SEQUENCE.with(Cell::get)
            || self.frames.get(&wid).is_none_or(|frame| frame.hwnd != hwnd)
            || (result.require_foreground && unsafe { GetForegroundWindow() } != hwnd)
        {
            return Ok(());
        }
        let windows = &self.state.session.windows;
        let loaded: HashMap<_, _> = windows
            .iter()
            .enumerate()
            .flat_map(|(window, w)| w.tabs.iter().map(move |tab| (tab.id, (window + 1, tab))))
            .filter_map(|(id, (window, tab))| {
                let live = self.live.get(&id)?;
                Some((id, (window, tab, live)))
            })
            .collect();
        result.targets.retain_mut(|target| {
            let Some(&(_, tab, live)) = loaded.get(&target.id) else {
                return false;
            };
            target.audio = tab.audio && !tab.muted && !live.muted;
            target.is_current(tab, live)
        });
        let selected = loaded.get(&id).filter(|(_, tab, live)| {
            result.selected_generation == Some(live.generation)
                && Target::eligible(tab, live)
                && self.state.session.window_for_tab(id) == Some(wid)
        });
        if let Some(&(_, tab, live)) = selected {
            let selected_is_visible = live.shown
                && self
                    .state
                    .session
                    .window(wid)
                    .is_some_and(|w| w.active == id);
            let selected_missing = !result.targets.iter().any(|target| target.id == id);
            if selected_missing && (selected_is_visible || result.targets.is_empty()) {
                // Refresh the selected target even when other tabs survived discovery.
                if let Some(document) = live.view.document_stamp_for_source(&tab.url) {
                    result.targets.push(Target::capture(tab, live, document));
                } else {
                    // Only the public segment lookup can use a committed video
                    // while the rest of the document loads.
                    let committed_video = if selected_is_visible && !self.profile.private {
                        Target::for_committed_video(tab, live)
                    } else {
                        None
                    };
                    if let Some(target) = committed_video {
                        result.targets.push(target);
                    } else if !result.waited_for_document {
                        // Give the selected navigation one bounded interval to settle.
                        result.waited_for_document = true;
                        let Err(retry) = Discovery::start(result, 0) else {
                            return Ok(());
                        };
                        result = retry;
                    }
                }
            }
        }
        let mut targets = result.targets;
        targets.sort_unstable_by_key(|target| {
            (
                !target.audio,
                std::cmp::Reverse(target.player),
                target.id != id,
                !target.lightweight,
                target.id,
            )
        });
        if targets.is_empty() {
            dialog::info(hwnd, TITLE, "No loaded pages are ready for media controls.");
            return Ok(());
        }
        let label = |target: &Target| {
            let (window, tab, live) = loaded[&target.id];
            let title = if tab.title.is_empty() {
                &tab.url
            } else {
                &tab.title
            };
            let muted = tab.muted || live.muted;
            let prefix = match (target.audio, target.player, muted) {
                (_, Player::Playing | Player::Muted | Player::Quiet, true)
                | (_, Player::Muted, false) => "Playing muted  ·  ",
                (true, _, _) => "Audio playing  ·  ",
                (_, Player::Playing, false) => "Playing media  ·  ",
                (_, Player::Quiet, false) => "Playing at zero volume  ·  ",
                (_, Player::Ready, _) => "Player ready  ·  ",
                (_, Player::Unknown, true) => "Muted tab  ·  ",
                (_, Player::Unknown, false) => "",
            };
            if windows.len() > 1 {
                format!("{prefix}{title}  ·  Window {window}")
            } else {
                format!("{prefix}{title}")
            }
        };
        let loaded_targets = || {
            targets
                .iter()
                .filter(|target| target.segments_only.is_none())
        };
        let mut global = Vec::with_capacity(4);
        if loaded_targets().count() > 1 {
            if loaded_targets().any(|target| target.detected_playback(loaded[&target.id].1)) {
                global.push((
                    "Pause detected playback",
                    GlobalControl::Pause(PauseScope::Detected),
                ));
            }
            global.push((
                "Pause playback in all loaded tabs",
                GlobalControl::Pause(PauseScope::All),
            ));
            if loaded_targets().any(|target| target.audio) {
                global.push(("Mute loaded tabs with audio", GlobalControl::MuteAudible));
            }
            if loaded_targets().any(|target| loaded[&target.id].1.muted) {
                global.push((
                    "Clear individual mute on loaded tabs",
                    GlobalControl::ClearMute,
                ));
            }
        }
        let primary = if targets.len() == 1 {
            1
        } else {
            targets.partition_point(|target| {
                target.audio
                    || target.player != Player::Unknown
                    || target.id == id
                    || target.lightweight
            })
        };
        let (primary, other) = targets.split_at(primary);
        let mut labels: Vec<_> = primary.iter().map(label).collect();
        labels.extend(global.iter().map(|(label, _)| (*label).to_owned()));
        if !other.is_empty() {
            labels.push("Find another loaded tab…".to_owned());
        }
        let Some(index) = dialog::pick(hwnd, "Control media on a tab", &labels) else {
            return Ok(());
        };
        if let Some(target) = primary.get(index) {
            return self.control_media_tab(hwnd, &targets, target);
        }
        let action = index - primary.len();
        if action == global.len() && !other.is_empty() {
            let labels: Vec<_> = other.iter().map(label).collect();
            if let Some(target) =
                dialog::pick(hwnd, "Find a loaded tab", &labels).and_then(|index| other.get(index))
            {
                return self.control_media_tab(hwnd, &targets, target);
            }
            return Ok(());
        }
        match global.get(action).map(|(_, control)| control) {
            Some(GlobalControl::Pause(scope)) => self.pause_tabs(hwnd, &targets, *scope),
            Some(GlobalControl::MuteAudible) => {
                return self.mute_media_tabs(&targets, true, |target, core| {
                    target.audio && media::playing_audio(core).unwrap_or(true)
                });
            }
            Some(GlobalControl::ClearMute) => {
                return self.mute_media_tabs(&targets, false, |_, _| true);
            }
            None => {}
        }
        Ok(())
    }

    fn control_media_tab(
        &mut self,
        hwnd: HWND,
        targets: &[Target],
        target: &Target,
    ) -> Result<(), String> {
        use media::Command;
        if let Some(video) = &target.segments_only {
            if pick(hwnd, TITLE, &[("Streaming tools…", ())]).is_some()
                && pick(hwnd, "Streaming tools", &[("SponsorBlock segments…", ())]).is_some()
            {
                if let Some((_, live)) = target.current(self) {
                    crate::segments::open(
                        hwnd,
                        &live.view.core,
                        target.document.clone(),
                        video.clone(),
                    );
                } else {
                    dialog::info(
                        hwnd,
                        TITLE,
                        "The selected page changed. Open media controls again.",
                    );
                }
            }
            return Ok(());
        }

        let has_other_loaded_target = targets
            .iter()
            .any(|other| other.id != target.id && other.segments_only.is_none());
        let mut choices = vec![
            ("Play or pause", Control::Transport(Command::PlayPause)),
            ("Pause playback in this tab", Control::PauseTab),
            if target.lightweight {
                ("Float player above other windows", Control::Float)
            } else {
                ("Picture in picture", Control::Pip)
            },
            ("Increase volume", Control::Transport(Command::VolumeUp)),
            ("Decrease volume", Control::Transport(Command::VolumeDown)),
            ("Playback statistics", Control::Statistics),
            ("Back 10 seconds", Control::Transport(Command::SeekBack)),
            (
                "Forward 10 seconds",
                Control::Transport(Command::SeekForward),
            ),
            ("Set volume…", Control::SetVolume),
            ("Go to tab", Control::ShowTab),
        ];
        if !target.lightweight {
            choices.extend([
                (
                    "Encrypted media capabilities…",
                    Control::EncryptedCapabilities,
                ),
                (
                    "Encrypted media component check…",
                    Control::EncryptedComponent,
                ),
            ]);
        }
        if has_other_loaded_target {
            choices.push((
                "Pause playback in other loaded tabs",
                Control::PauseOtherTabs,
            ));
        }
        if !self.profile.private {
            choices.push(("Streaming tools…", Control::StreamingTools));
        }
        if let Some(tab) = self.state.session.tab(target.id) {
            choices.push(if tab.muted {
                ("Clear individual tab mute", Control::SetTabMute(false))
            } else {
                ("Mute this tab", Control::SetTabMute(true))
            });
        }
        if has_other_loaded_target {
            choices.push(("Mute other loaded tabs", Control::MuteOtherTabs));
        }
        if !self.profile.private {
            let caption = if self.has_transport(target.id) {
                "Disconnect Windows controls"
            } else {
                "Share playback with Windows"
            };
            choices.push((caption, Control::WindowsTransport));
        }
        let Some(control) = pick(hwnd, TITLE, &choices) else {
            return Ok(());
        };
        let Some((_, live)) = target.current(self) else {
            dialog::info(
                hwnd,
                TITLE,
                "The selected page changed. Open media controls again.",
            );
            return Ok(());
        };
        let core = &live.view.core;

        match control {
            Control::Transport(command) => media::command(core, command),
            Control::WindowsTransport => self.toggle_transport(target.id),
            Control::Pip => toggle_page_pip(hwnd, core, target.document.clone()),
            Control::Float => {
                if let Some(window) = self.state.session.window_for_tab(target.id) {
                    return self.float_tab(window, target.id);
                }
            }
            Control::Statistics => playback_statistics(hwnd, &live.view, target.document.clone()),
            Control::SetVolume => {
                let Some(percent) = volume(hwnd) else {
                    return Ok(());
                };
                if target.document.is_current() {
                    media::command(core, Command::SetVolume(percent));
                } else {
                    dialog::info(
                        hwnd,
                        TITLE,
                        "The selected page changed. Open media controls again.",
                    );
                }
            }
            Control::ShowTab => {
                if let Some(dest) = self.state.session.window_for_tab(target.id) {
                    if let Some(frame) = self.frames.get(&dest) {
                        unsafe {
                            if IsIconic(frame.hwnd) != 0 {
                                ShowWindow(frame.hwnd, SW_RESTORE);
                            }
                            SetForegroundWindow(frame.hwnd);
                        }
                    }
                    return self.action(dest, Action::Select(target.id), Some(target.id), None);
                }
            }
            Control::PauseOtherTabs => {
                self.pause_tabs(hwnd, targets, PauseScope::Except(target.id));
            }
            Control::PauseTab => {
                self.pause_tabs(hwnd, std::slice::from_ref(target), PauseScope::All);
            }
            Control::SetTabMute(mute) => {
                return self.mute_media_tabs(std::slice::from_ref(target), mute, |_, _| true);
            }
            Control::MuteOtherTabs => {
                return self.mute_media_tabs(targets, true, |other, _| other.id != target.id);
            }
            Control::EncryptedCapabilities => {
                let document = target.document.clone();
                engine::eme::inspect(core, move |summary| {
                    document_note(hwnd, "Encrypted media capabilities", summary, document);
                });
            }
            Control::EncryptedComponent => {
                use engine::eme::Component;
                let Some((component, report_title)) = pick(
                    hwnd,
                    "Check an encrypted media component",
                    &[
                        (
                            "Widevine",
                            (Component::Widevine, "Widevine component check"),
                        ),
                        (
                            "PlayReady (recommendation)",
                            (Component::PlayReady, "PlayReady component check"),
                        ),
                        (
                            "Clear Key",
                            (Component::ClearKey, "Clear Key component check"),
                        ),
                    ],
                ) else {
                    return Ok(());
                };
                let Some(core) = target.core(self) else {
                    dialog::info(
                        hwnd,
                        TITLE,
                        "The selected page changed. Open media controls again.",
                    );
                    return Ok(());
                };
                let document = target.document.clone();
                engine::eme::inspect_component(core, document.clone(), component, move |summary| {
                    document_note(hwnd, report_title, summary, document);
                });
            }
            Control::StreamingTools => {
                if let Some((window, url)) = self.streaming_tools(hwnd, target, core) {
                    return self.handle(Msg::DroppedLink(window, url));
                }
            }
        }
        Ok(())
    }

    fn pause_tabs(&self, hwnd: HWND, targets: &[Target], scope: PauseScope) {
        let players: Vec<_> = targets
            .iter()
            .filter(|target| !matches!(scope, PauseScope::Except(id) if target.id == id))
            .filter_map(|target| {
                if target.segments_only.is_some() {
                    return None;
                }
                let (tab, live) = target.current(self)?;
                if matches!(scope, PauseScope::Detected) && !target.detected_playback(tab) {
                    return None;
                }
                Some((target, &live.view.core, tab.audio))
            })
            .collect();
        if players.is_empty() {
            dialog::info(
                hwnd,
                TITLE,
                if matches!(scope, PauseScope::Detected) {
                    "No detected players are ready to pause."
                } else {
                    "No loaded pages are ready for this pause action."
                },
            );
            return;
        }

        let remaining = Rc::new(Cell::new((players.len(), false, 0)));
        for (target, core, audio) in players {
            let remaining = remaining.clone();
            let audio = media::playing_audio(core).unwrap_or(audio);
            let document = target.document.clone();
            let complete = move |paused: bool| {
                let (pending, any_paused, unavailable) = remaining.get();
                let current = document.is_current();
                let any_paused = any_paused || (current && paused);
                let unavailable = unavailable + usize::from(current && audio && !paused);
                remaining.set((pending - 1, any_paused, unavailable));
                if pending == 1 && unavailable > 0 {
                    note(
                        hwnd,
                        TITLE,
                        "Astra could not pause playback in some tabs that were reporting audio. Use the player's controls or mute the tab.".into(),
                    );
                } else if pending == 1 && !any_paused {
                    note(hwnd, TITLE, "No active players were paused.".into());
                }
            };
            if target.document.is_current() {
                media::pause_document_players(core, complete);
            } else {
                complete(false);
            }
        }
    }

    fn mute_media_tabs(
        &mut self,
        targets: &[Target],
        mute: bool,
        include: impl Fn(&Target, &ICoreWebView2) -> bool,
    ) -> Result<(), String> {
        let ids: HashSet<_> = targets
            .iter()
            .filter_map(|target| {
                let core = target.core(self)?;
                (include(target, core) && target.document.is_current()).then_some(target.id)
            })
            .collect();
        let mut changed = false;
        for tab in self
            .state
            .session
            .windows
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
        {
            if ids.contains(&tab.id) && tab.muted != mute {
                tab.muted = mute;
                changed = true;
            }
        }
        if changed {
            // Use the shell's tab-wide WebView2 mute and normal persistence path.
            self.dirty = true;
            self.sync()?;
        }
        Ok(())
    }

    fn streaming_tools(
        &self,
        hwnd: HWND,
        target: &Target,
        core: &ICoreWebView2,
    ) -> Option<(u64, String)> {
        let tab = self.state.session.tab(target.id)?;
        let twitch_chat = self
            .state
            .session
            .window_for_tab(target.id)
            .zip(twitch_chat_url(&tab.url));
        let mut choices = Vec::with_capacity(5);
        let video = crate::segments::current_video(core);
        if video.is_some() {
            choices.push(("SponsorBlock segments…", StreamingTool::Segments));
        }
        if let Some(video) = crate::dislikes::video_id(&tab.url) {
            choices.push((
                "Estimated YouTube dislikes…",
                StreamingTool::Dislikes(video),
            ));
        }
        choices.push(("Chat emote codes…", StreamingTool::Emotes));
        if crate::emotes::twitch_chat::available(&tab.url) {
            choices.push((
                "Show emote images in Twitch chat…",
                StreamingTool::TwitchChatEmotes,
            ));
        }
        if twitch_chat.is_some() {
            choices.push(("Open Twitch chat in a new tab", StreamingTool::TwitchChat));
        }
        let tool = pick(hwnd, "Streaming tools", &choices)?;
        if target.current(self).is_none() {
            dialog::info(
                hwnd,
                TITLE,
                "The selected page changed. Open media controls again.",
            );
            return None;
        }
        match tool {
            StreamingTool::Segments => {
                crate::segments::open(hwnd, core, target.document.clone(), video?);
            }
            StreamingTool::Dislikes(video) => {
                // The media picker can target a tab in another window.
                if let Some(window) = self.state.session.window_for_tab(target.id) {
                    if let Some(frame) = self.frames.get(&window) {
                        crate::dislikes::open(
                            frame.hwnd,
                            window,
                            target.id,
                            video,
                            &frame.dislike_cache,
                            &target.document,
                        );
                    }
                }
            }
            StreamingTool::Emotes => crate::emotes::open(hwnd, &tab.url),
            StreamingTool::TwitchChatEmotes => {
                crate::emotes::twitch_chat::open(hwnd, core, &target.document, &tab.url);
            }
            StreamingTool::TwitchChat => {
                let (window, url) = twitch_chat?;
                // Media controls can target a tab in another window.
                return (self.state.session.window_for_tab(target.id) == Some(window)
                    && self.frames.contains_key(&window))
                .then_some((window, url));
            }
        }
        None
    }
}

fn volume(hwnd: HWND) -> Option<u8> {
    let input = dialog::ask(hwnd, "Set volume", "Player volume from 0 to 100%.", "")?;
    let input = input.trim();
    let percent = input
        .strip_suffix('%')
        .unwrap_or(input)
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|value| *value <= 100);
    if percent.is_none() {
        dialog::info(hwnd, "Set volume", "Enter a whole number from 0 to 100.");
    }
    percent
}

#[cfg(test)]
mod tests {
    use super::twitch_chat_url;

    #[test]
    fn twitch_chat_uses_only_the_validated_channel_name() {
        let local = format!("{}twitch/example_stream", model::player::ROOT);
        for address in [
            local.as_str(),
            "https://www.twitch.tv/Example_Stream?token=private#chat",
            "https://m.twitch.tv/Example_Stream/",
        ] {
            assert_eq!(
                twitch_chat_url(address).as_deref(),
                Some("https://www.twitch.tv/popout/example_stream/chat")
            );
        }
    }

    #[test]
    fn twitch_chat_rejects_other_origins_and_non_channel_routes() {
        for address in [
            "https://www.twitch.tv.example/Example_Stream",
            "https://user@www.twitch.tv/Example_Stream",
            "https://www.twitch.tv:123/Example_Stream",
            "http://www.twitch.tv/Example_Stream",
            "https://www.twitch.tv/%2Fexample_stream",
            "https://www.twitch.tv/directory",
            "https://www.twitch.tv/videos/42",
            "https://www.twitch.tv/popout/example_stream/chat",
            "https://dashboard.twitch.tv/popout/u/example_stream/stream-manager/chat",
            "https://youtu.be/8aGhZQkoFbQ",
        ] {
            assert_eq!(twitch_chat_url(address), None, "{address}");
        }
        let modified_local = format!("{}twitch/example_stream?private=1", model::player::ROOT);
        assert_eq!(twitch_chat_url(&modified_local), None);
    }
}
