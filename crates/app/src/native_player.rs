//! Public links only. The UI thread never receives signed playback URLs.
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

pub(super) struct Session {
    owner: u64,
    pub(super) tab: u64,
    pub(super) pending: bool,
    automatic: bool,
    started: std::time::Instant,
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

impl App {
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
            VK_SPACE | 0x4b if !repeat => player.send("cycle pause"),
            VK_LEFT => player.send("seek -5"),
            VK_RIGHT => player.send("seek 5"),
            VK_UP => player.send("add volume 5"),
            VK_DOWN => player.send("add volume -5"),
            0x46 if !repeat => crate::queue(crate::Msg::Act(wid, model::Action::Fullscreen)),
            0x4d if !repeat => crate::queue(crate::Msg::Act(wid, model::Action::Mute)),
            _ => return false,
        }
        true
    }

    // A manual return or a failed resolver stays on the site for this video.
    fn go_website(&mut self, wid: u64, id: u64, url: &str) -> Result<(), String> {
        if let Some(source) = Source::parse(url) {
            self.native_attempts.insert(id, source);
        }
        self.go_inner(wid, url)
    }

    pub(super) fn auto_native(&mut self, live_page: bool) {
        if !self.state.settings.auto_native_player || self.profile.private || self.closing.is_some()
        {
            return;
        }
        if !live_page {
            self.native_attempts.retain(|id, source| {
                self.state
                    .session
                    .tab(*id)
                    .is_some_and(|t| Source::parse(&t.url).as_ref() == Some(source))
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
            if self.native_attempts.get(&id) == Some(&source)
                || self.native_players.iter().any(|p| p.source == source)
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
            self.native_attempts.insert(id, source.clone());
            if live_page {
                let _ = self.handoff_video(wid, id, Some(source), true);
            } else if self.start_native(wid, source, None, true).is_ok() {
                self.eager.retain(|tab| *tab != id);
            }
        }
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
