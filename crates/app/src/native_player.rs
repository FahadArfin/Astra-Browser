//! Public links only. The UI thread never receives signed playback URLs.
mod job;
mod mpv;
mod preview;
mod resolver;
mod source;
mod tools;

use crate::{webrust2_routes::PlayerWindow, App};
pub(crate) use source::Source;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
};
use tools::Tools;
use ui::dialog;
use windows_sys::Win32::System::SystemServices::{SS_BLACKRECT, SS_NOTIFY};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::MapWindowPoints,
    UI::{
        Controls::WM_MOUSELEAVE,
        Input::KeyboardAndMouse::{
            GetCapture, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
            TRACKMOUSEEVENT,
        },
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

struct Host(HWND);

// mpv uses WS_DISABLED for its --wid video child. Hit-test the host as a
// client area and relay mouse input to the embedded surface in its own coordinates.
unsafe extern "system" fn player_input(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => return HTCLIENT as LRESULT,
            WM_MOUSELEAVE | WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP
            | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if msg == WM_MOUSEMOVE {
                    TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    });
                }
                let child = FindWindowExW(
                    hwnd,
                    std::ptr::null_mut(),
                    windows_sys::w!("mpv"),
                    std::ptr::null(),
                );
                if !child.is_null() {
                    // mpv tracks leave on its disabled child, which can fire even
                    // while the pointer is over the host. Only the host knows
                    // when to clear the hover target.
                    if msg == WM_MOUSELEAVE {
                        if GetCapture() != hwnd {
                            PostMessageW(child, WM_MOUSEMOVE, 0, 0);
                        }
                        return 0;
                    }
                    let mut pos = POINT {
                        x: lp as i16 as i32,
                        y: (lp >> 16) as i16 as i32,
                    };
                    if !matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
                        MapWindowPoints(hwnd, child, &mut pos, 1);
                    }
                    let coords = (pos.x as u16 as usize | ((pos.y as u16 as usize) << 16)) as isize;
                    if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
                        SetFocus(GetParent(hwnd));
                        SetCapture(hwnd);
                    }
                    if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP) {
                        PostMessageW(child, WM_MOUSEMOVE, wp, coords);
                    }
                    // Windows replaces the second down with DBLCLK on STATIC.
                    // mpv detects double clicks itself and needs a balanced pair.
                    let input = if msg == WM_LBUTTONDBLCLK {
                        WM_LBUTTONDOWN
                    } else {
                        msg
                    };
                    PostMessageW(child, input, wp, coords);
                }
                if msg == WM_LBUTTONUP && GetCapture() == hwnd {
                    ReleaseCapture();
                }
                return 0;
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

impl Host {
    fn new(parent: HWND) -> Result<Self, String> {
        // A stable, tab-owned parent keeps mpv below the toolbar and clips the
        // decoder surface even during a resize or a cross-window tab move.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!("Opening video…"),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | SS_BLACKRECT | SS_NOTIFY,
                0,
                0,
                640,
                360,
                parent,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            Err("Could not create the playback area.".into())
        } else {
            let host = Self(hwnd);
            if unsafe { SetWindowSubclass(hwnd, Some(player_input), 1, 0) } == 0 {
                return Err("Could not initialize player input.".into());
            }
            Ok(host)
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

pub(super) struct Control {
    pub hwnd: usize,
    pub muted: bool,
    pub fullscreen: Arc<AtomicBool>,
    pub commands: mpsc::Receiver<&'static str>,
}

// Bound retries per tab and canonical video. A manual return to the web
// must survive the site's playlist and tracking-parameter rewrites.
pub(super) struct Attempt {
    source: Source,
    pub(super) retry_at: Option<std::time::Instant>,
}

impl Attempt {
    fn manual_return(auto_native: bool, url: &str) -> Option<Self> {
        if !auto_native {
            return None;
        }
        Source::parse(url).map(Self::stay_on_web)
    }

    fn stay_on_web(source: Source) -> Self {
        Self {
            source,
            retry_at: None,
        }
    }

    fn next(previous: Option<&Self>, source: Source, now: std::time::Instant) -> Option<Self> {
        if let Some(attempt) = previous.filter(|a| a.source == source) {
            return (now >= attempt.retry_at?).then(|| Self::stay_on_web(source));
        }
        Some(Self {
            source,
            retry_at: Some(now + std::time::Duration::from_secs(5)),
        })
    }
}

pub(super) struct Session {
    owner: u64,
    pub(super) tab: u64,
    pub(super) pending: bool,
    pub(super) automatic: bool,
    pub(super) started: std::time::Instant,
    host: Host,
    fullscreen: Arc<AtomicBool>,
    commands: mpsc::SyncSender<&'static str>,
    muted: bool,
    source: Source,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl Session {
    pub(super) fn handle(&self) -> HWND {
        self.host.0
    }

    fn send(&self, command: &'static str) {
        let _ = self.commands.try_send(command);
    }

    pub(super) fn present(&mut self, owner: u64, parent: HWND, rect: Option<RECT>, muted: bool) {
        self.owner = owner;
        if self.muted != muted {
            self.muted = muted;
            self.send(if muted { "set mute yes" } else { "set mute no" });
        }
        let h = self.host.0;
        unsafe {
            if GetParent(h) != parent {
                SetParent(h, parent);
            }
            if let Some(r) = rect {
                SetWindowPos(
                    h,
                    HWND_TOP,
                    r.left,
                    r.top,
                    (r.right - r.left).max(1),
                    (r.bottom - r.top).max(1),
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else {
                ShowWindow(h, SW_HIDE);
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        // Never wait on a foreign child window from its parent UI thread.
        // The worker observes cancellation and reaps mpv on its own thread.
    }
}

pub(super) struct Hold {
    timer: usize,
    tab: u64,
    key: u16,
    next: std::time::Instant,
}
impl Drop for Hold {
    fn drop(&mut self) {
        unsafe {
            KillTimer(std::ptr::null_mut(), self.timer);
        }
    }
}
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP, VK_XBUTTON1, VK_XBUTTON2,
};
fn step(player: &Session, key: u16, repeat: bool) {
    player.send(match key {
        VK_UP if repeat => "script-message astra-volume 1",
        VK_DOWN if repeat => "script-message astra-volume -1",
        VK_UP => "script-message astra-volume 3",
        VK_DOWN => "script-message astra-volume -3",
        VK_LEFT | VK_XBUTTON1 => "script-message astra-seek -10",
        VK_RIGHT | VK_XBUTTON2 => "script-message astra-seek 10",
        _ => return,
    });
}
impl Hold {
    fn start(player: &Session, key: u16) -> Option<Self> {
        step(player, key, false);
        let timer = unsafe { SetTimer(std::ptr::null_mut(), 0, 40, None) };
        (timer != 0).then(|| Self {
            timer,
            tab: player.tab,
            key,
            next: std::time::Instant::now() + std::time::Duration::from_millis(300),
        })
    }
}
impl App {
    pub(super) fn player_input_message(&mut self, m: &MSG) -> bool {
        if let Some(hold) = self.player_hold.get_mut() {
            if m.message == WM_TIMER && m.hwnd.is_null() && m.wParam == hold.timer {
                let player = self
                    .native_players
                    .iter()
                    .find(|p| p.tab == hold.tab && !p.pending);
                if let Some(p) = player.filter(|p| unsafe {
                    let parent = GetParent(p.handle());
                    GetForegroundWindow() == parent
                        && GetFocus() == parent
                        && IsWindowVisible(p.handle()) != 0
                        && GetAsyncKeyState(hold.key as i32) < 0
                }) {
                    let now = std::time::Instant::now();
                    if now >= hold.next {
                        step(p, hold.key, true);
                        let delay = if matches!(hold.key, VK_UP | VK_DOWN) {
                            40
                        } else {
                            250
                        };
                        hold.next = now + std::time::Duration::from_millis(delay);
                    }
                } else {
                    self.player_hold.set(None);
                }
                return true;
            }
            if (m.message == WM_KEYUP && m.wParam as u16 == hold.key)
                || (m.message == WM_XBUTTONUP && matches!(hold.key, VK_XBUTTON1 | VK_XBUTTON2))
            {
                self.player_hold.set(None);
                return true;
            }
        }
        if self.native_players.is_empty()
            || !matches!(
                m.message,
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP
            )
        {
            return false;
        }
        let wheel = matches!(m.message, WM_MOUSEWHEEL | WM_MOUSEHWHEEL);
        let target = if wheel {
            unsafe {
                WindowFromPoint(POINT {
                    x: m.lParam as i16 as i32,
                    y: (m.lParam >> 16) as i16 as i32,
                })
            }
        } else {
            m.hwnd
        };
        let Some(player) = self
            .native_players
            .iter()
            .find(|p| !p.pending && p.handle() == target)
        else {
            return false;
        };
        let delta = (m.wParam >> 16) as i16;
        if wheel {
            if delta != 0 {
                let key = match (m.message, delta > 0) {
                    (WM_MOUSEWHEEL, true) => VK_UP,
                    (WM_MOUSEWHEEL, false) => VK_DOWN,
                    (_, true) => VK_RIGHT,
                    (_, false) => VK_LEFT,
                };
                for _ in 0..(delta.unsigned_abs() / 120).clamp(1, 8) {
                    step(player, key, false);
                }
            }
        } else if m.message != WM_XBUTTONUP {
            unsafe {
                SetFocus(GetParent(target));
            }
            let key = if delta as u16 == XBUTTON1 {
                VK_XBUTTON1
            } else {
                VK_XBUTTON2
            };
            self.player_hold.set(Hold::start(player, key));
        }
        true
    }
    pub(super) fn native_key(&self, wid: u64, key: u16, repeat: bool) -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        let Some(w) = self.state.session.window(wid) else {
            return false;
        };
        let Some(player) = self
            .native_players
            .iter()
            .find(|p| p.tab == w.active && !p.pending)
        else {
            return false;
        };
        match key {
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                if !repeat {
                    self.player_hold.set(Hold::start(player, key));
                }
            }
            VK_SPACE | 0x4b if !repeat => player.send("cycle pause"),
            0x46 if !repeat => crate::queue(crate::Msg::Act(wid, model::Action::Fullscreen)),
            0x4d if !repeat => crate::queue(crate::Msg::Act(wid, model::Action::Mute)),
            _ => return false,
        }
        true
    }

    // An explicit return stays on the site for this video.
    fn go_website(&mut self, wid: u64, id: u64, url: &str) -> Result<(), String> {
        if let Some(attempt) = Attempt::manual_return(self.state.settings.auto_native_player, url) {
            self.native_attempts.insert(id, attempt);
        }
        self.go_inner(wid, url)
    }

    pub(super) fn auto_native(&mut self, live_page: bool) {
        if !self.state.settings.auto_native_player || self.profile.private || self.closing.is_some()
        {
            return;
        }
        if !live_page {
            self.native_attempts.retain(|id, attempt| {
                self.state
                    .session
                    .tab(*id)
                    .is_some_and(|t| Source::parse(&t.url).as_ref() == Some(&attempt.source))
            });
        }
        for index in 0..self.state.session.windows.len() {
            let w = &self.state.session.windows[index];
            let Some(t) = w.active_tab() else { continue };
            let (wid, id) = (w.id, t.id);
            if t.url.is_empty()
                || t.pinned
                || t.keep_awake
                || t.failed
                || t.sleeping
                || w.split.is_some()
                || self.live.contains_key(&id) != live_page
                || self.creating.contains_key(&id)
                || self.native_players.iter().any(|p| p.tab == id)
                || !self.frames.contains_key(&wid)
                || unsafe { IsIconic(self.frames[&wid].hwnd) } != 0
            {
                continue;
            }
            let Some(source) = Source::parse(&t.url) else {
                self.native_attempts.remove(&id);
                continue;
            };
            if !self.state.settings.auto_native_player_for(&t.url) {
                continue;
            }
            let Some(attempt) = Attempt::next(
                self.native_attempts.get(&id),
                source,
                std::time::Instant::now(),
            ) else {
                continue;
            };
            if self
                .native_players
                .iter()
                .any(|p| p.source == attempt.source)
            {
                continue;
            }
            if live_page
                && (self.video_handoff.is_some()
                    || !w.can_unload_tab(id)
                    || self.live[&id]
                        .view
                        .document_stamp_for_source(&t.url)
                        .is_none())
            {
                continue;
            }
            let source = attempt.source.clone();
            self.native_attempts.insert(id, attempt);
            if live_page {
                let _ = self.handoff_video(wid, id, Some(source), true);
            } else if self.start_native(wid, source, None, true).is_ok() {
                self.eager.retain(|tab| *tab != id);
            }
        }
    }

    pub(super) fn toggle_auto_native_site(&mut self, url: &str) -> Result<(), String> {
        if self.profile.private
            || !self.state.settings.auto_native_player
            || self.state.settings.compatibility_mode(url)
            || !model::player::supports_site(url)
        {
            return Ok(());
        }
        let origin = model::navigation::origin(url);
        let exceptions = &mut self.state.settings.auto_native_player_exceptions;
        let enabling = exceptions.remove(&origin);
        if !enabling {
            exceptions.insert(origin.clone());
        }
        self.dirty = true;
        if let Err(error) = self.save() {
            let exceptions = &mut self.state.settings.auto_native_player_exceptions;
            if enabling {
                exceptions.insert(origin);
            } else {
                exceptions.remove(&origin);
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn native_menu(&mut self, wid: u64, id: u64, url: &str) -> Result<(), String> {
        if self
            .native_players
            .iter()
            .any(|p| p.tab == id && !p.pending)
        {
            return self.go_website(wid, id, url);
        }
        let page = model::player::local(url).map(|p| p.website());
        if let Some(source) = Source::parse(page.as_deref().unwrap_or(url)) {
            return self.move_video(wid, id, Some(source));
        }
        let Some(input) = dialog::ask(
            self.frames[&wid].hwnd,
            "Play in native player",
            "Public YouTube video or live Twitch channel",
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
        self.start_native(owner, source, launch, false)
    }

    pub(super) fn start_native(
        &mut self,
        owner: u64,
        source: Source,
        launch: Option<SyncSender<PlayerWindow>>,
        automatic: bool,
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
            || ((automatic || launch.is_some())
                && self
                    .state
                    .session
                    .window(owner)
                    .and_then(|w| w.active_tab())
                    .is_some_and(|t| t.muted));
        let pending = launch.is_some();
        let host = Host::new(self.frames[&owner].hwnd)?;
        let (commands, receiver) = mpsc::sync_channel(16);
        let fullscreen = Arc::new(AtomicBool::new(false));
        let control = Control {
            fullscreen: fullscreen.clone(),
            hwnd: host.0 as usize,
            muted: pending || muted,
            commands: receiver,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let selected = source.clone();
        let worker = thread::Builder::new()
            .name("astra-native-player".into())
            .spawn(move || {
                let tools = Tools::discover(&selected)?;
                let urls = resolver::resolve(&tools, &selected, &stop)?;
                mpv::play(&tools, &selected, urls, &stop, launch, control)
            })
            .map_err(|_| "Could not start the native player worker.")?;
        let active = self.state.session.window(owner).unwrap().active;
        let tab = if !automatic
            && !pending
            && self
                .state
                .session
                .tab(active)
                .is_some_and(|t| !t.url.is_empty())
        {
            self.state.session.new_tab(owner, String::new(), true)
        } else {
            active
        };
        if !pending {
            let t = self.state.session.tab_mut(tab).unwrap();
            if !automatic {
                t.url = page.clone();
            }
            t.title = match source {
                Source::Youtube(_) => "YouTube · Native player",
                Source::Twitch(_) => "Twitch · Native player",
            }
            .into();
            t.loading = false;
            t.failed = false;
            self.dirty = true;
        }
        self.native_players.push(Session {
            tab,
            pending,
            automatic,
            host,
            fullscreen,
            commands,
            started: std::time::Instant::now(),
            muted: pending || muted,
            owner,
            source,
            cancel,
            worker: Some(worker),
        });
        if !automatic && !pending {
            self.sync()?;
            self.focus_view(owner);
        }
        Ok(())
    }

    pub(super) fn poll_native(&mut self) {
        let mut changed = false;
        self.native_players.retain_mut(|p| {
            if p.pending && p.started.elapsed().as_secs() >= 24 {
                return false;
            }
            if p.fullscreen.swap(false, Ordering::Relaxed)
                && !p.pending
                && self
                    .state
                    .session
                    .window(p.owner)
                    .is_some_and(|w| w.active == p.tab)
            {
                crate::queue(crate::Msg::Act(p.owner, model::Action::Fullscreen));
            }
            if !p.worker.as_ref().is_some_and(JoinHandle::is_finished) {
                return true;
            }
            if !p.pending {
                if let Some(t) = self.state.session.tab_mut(p.tab) {
                    t.audio = false;
                    t.failed = true;
                    t.loading = false;
                    t.title = "Native playback ended".into();
                    changed = true;
                }
            }
            if let Some(worker) = p.worker.take() {
                let result = worker
                    .join()
                    .unwrap_or_else(|_| Err("The native player stopped unexpectedly.".into()));
                if p.automatic && result.is_err() {
                    if !p.pending {
                        if let Some(t) = self.state.session.tab_mut(p.tab) {
                            t.failed = false;
                            t.title.clear();
                        }
                    }
                    return false;
                }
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
        if changed {
            self.dirty = true;
            let _ = self.sync();
        }
    }
}

#[cfg(test)]
mod auto_tests {
    use super::{Attempt, Source};
    use std::time::{Duration, Instant};

    #[test]
    fn interrupted_radio_link_retries_once_and_manual_return_sticks() {
        let video = Source::parse(
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ&list=RDaqz-KE-bpKQ&start_radio=1",
        )
        .unwrap();
        let canonical = Source::parse("https://www.youtube.com/watch?v=aqz-KE-bpKQ").unwrap();
        assert_eq!(video, canonical);
        let now = Instant::now();
        let later = now + Duration::from_secs(5);
        let first = Attempt::next(None, video.clone(), now).unwrap();
        assert!(Attempt::next(Some(&first), canonical.clone(), now).is_none());
        let second = Attempt::next(Some(&first), canonical.clone(), later).unwrap();
        assert!(Attempt::next(
            Some(&second),
            video.clone(),
            later + Duration::from_secs(60)
        )
        .is_none());
        let manual_url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        assert!(Attempt::manual_return(false, manual_url).is_none());
        let manual = Attempt::manual_return(true, manual_url).unwrap();
        assert!(Attempt::next(Some(&manual), canonical, later).is_none());
        let channel = Source::parse("https://www.twitch.tv/eslcs").unwrap();
        assert!(Attempt::next(Some(&manual), channel, now).is_some());
    }
}
