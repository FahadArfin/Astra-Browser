//! A Servo surface is an external document. Only the original launch URL is known.
use super::{
    queue,
    servo_dock::Dock,
    site_ui,
    webrust2_routes::{self, ServoChild},
    App, Msg, HWND, RECT,
};
use model::settings::{site_engine_host, SiteEngine};
use std::{
    ptr::null_mut,
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use SiteEngine::{ForceServo, Servo};

use std::sync::atomic::{AtomicUsize, Ordering};

// The launcher and sandbox cleanup can outlive the last window.
static WORKERS: AtomicUsize = AtomicUsize::new(0);
pub(super) struct Lease;
impl Lease {
    pub(super) fn new() -> Self {
        WORKERS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::SeqCst);
    }
}
pub(super) fn drain() {
    let deadline = Instant::now() + Duration::from_secs(4);
    while WORKERS.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
}

pub(super) fn chosen(engine: SiteEngine) -> bool {
    matches!(engine, Servo | ForceServo)
}

enum Phase {
    Launch(Receiver<Result<ServoChild, String>>),
    Window(ServoChild, Option<Dock>),
    Failed,
    Fallback,
}

pub(super) struct Session {
    url: String,
    engine: SiteEngine,
    parent: HWND,
    started: Instant,
    ready: bool,
    phase: Phase,
}

fn diagnostic(message: std::fmt::Arguments<'_>) {
    if std::env::var_os("ASTRA_X_TAB_TRIAL").is_some() {
        use std::io::Write;
        let _ = writeln!(std::io::stdout().lock(), "Servo tab {message}");
    }
}
impl Session {
    fn start(url: &str, engine: SiteEngine, parent: HWND, allowed: bool) -> Self {
        let mut tab = Self {
            url: url.into(),
            engine,
            parent,
            started: Instant::now(),
            ready: false,
            phase: Phase::Failed,
        };
        if !allowed {
            tab.fail("policy");
            return tab;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let target = tab.url.clone();
        let pending = Lease::new();
        let spawned = std::thread::Builder::new()
            .name("servo-launch".into())
            .spawn(move || {
                let _pending = pending;
                let _ = tx.send(webrust2_routes::launch_tab(&target));
            });
        if spawned.is_ok() {
            tab.phase = Phase::Launch(rx);
        } else {
            tab.fail("launch");
        }
        tab
    }
    fn fail(&mut self, stage: &str) {
        diagnostic(format_args!("failed stage={stage}"));
        self.phase = if !self.ready && self.engine == Servo {
            Phase::Fallback
        } else {
            Phase::Failed
        };
        self.ready = false;
    }
    pub(super) fn attached(&self) -> bool {
        self.ready
    }
    pub(super) fn focus(&self) {
        if let Phase::Window(_, Some(d)) = &self.phase {
            d.focus();
        }
    }
    pub(super) fn present(&mut self, parent: HWND, bounds: Option<RECT>) -> HWND {
        self.parent = parent;
        if let Phase::Window(_, Some(d)) = &mut self.phase {
            if d.reparent(parent).is_err() {
                self.fail("attach");
                return null_mut();
            }
            d.layout(bounds.unwrap_or_default(), bounds.is_some());
            if self.ready {
                return d.handle();
            }
        }
        null_mut()
    }
    fn poll(&mut self) -> bool {
        if matches!(self.phase, Phase::Failed | Phase::Fallback) {
            return false;
        }
        if !self.ready && self.started.elapsed() > Duration::from_secs(25) {
            self.fail("timeout");
            return true;
        }
        if let Phase::Launch(rx) = &self.phase {
            match rx.try_recv() {
                Ok(Ok(child)) => self.phase = Phase::Window(child, None),
                Err(TryRecvError::Empty) => return false,
                _ => {
                    self.fail("launch");
                    return true;
                }
            }
        }
        let Phase::Window(child, dock) = &mut self.phase else {
            return false;
        };
        if !child.running() {
            self.fail("exit");
            return true;
        }
        if dock.is_none() {
            match Dock::attach(child.pid(), child.slot(), self.parent) {
                Ok(Some(d)) => {
                    *dock = Some(d);
                    return true;
                }
                Ok(None) => return false,
                Err(_) => {
                    self.fail("attach");
                    return true;
                }
            }
        }
        let d = dock.as_ref().unwrap();
        if !d.valid() || d.error().is_some() {
            diagnostic(format_args!("dock worker stopped: {:?}", d.error()));
            self.fail("attach");
            return true;
        }
        if !self.ready && d.ready() {
            self.ready = true;
            diagnostic(format_args!(
                "docked pid={} slot={}",
                child.pid(),
                child.slot()
            ));
            return true;
        }
        false
    }
}

impl App {
    pub(super) fn prepare_servo(&mut self) {
        let settings = &self.state.settings;
        let session = &mut self.state.session;
        self.servo_tabs.retain(|id, s| {
            session
                .tab(*id)
                .is_some_and(|t| t.url == s.url && settings.site_engine(&t.url) == s.engine)
        });
        for w in &mut session.windows {
            let parent = self.frames[&w.id].hwnd;
            for t in &mut w.tabs {
                let was = t.servo;
                t.servo = false;
                if !settings.site_engines.is_empty() && !self.profile.private && !t.url.is_empty() {
                    let visible = t.id == w.active || w.split == Some(t.id);
                    if visible || self.servo_tabs.contains_key(&t.id) || self.eager.contains(&t.id)
                    {
                        let engine = settings.site_engine(&t.url);
                        if chosen(engine) {
                            if !visible
                                && !self.servo_tabs.contains_key(&t.id)
                                && !self.eager_servo_trial
                            {
                                t.servo = true;
                                t.sleeping = true;
                                t.discarded = true;
                                t.loading = false;
                                continue;
                            }
                            let slot = self.servo_tabs.entry(t.id).or_insert_with(|| {
                                Session::start(
                                    &t.url,
                                    engine,
                                    parent,
                                    !self.signins.contains_key(&t.id)
                                        && webrust2_routes::tab_allowed(&t.url),
                                )
                            });
                            if !matches!(slot.phase, Phase::Fallback) {
                                t.servo = true;
                                t.sleeping = false;
                                t.discarded = false;
                                t.failed = matches!(slot.phase, Phase::Failed);
                                t.loading = !t.failed && !slot.ready;
                                t.audio = false;
                                let title = if t.failed {
                                    "Servo unavailable · Change engine in Site information"
                                } else if t.loading {
                                    "Starting WebRust2…"
                                } else {
                                    "WebRust2 · Public page"
                                };
                                if t.title != title {
                                    t.title = title.into();
                                }
                                continue;
                            }
                        }
                    }
                }
                if was {
                    t.failed = false;
                    t.loading = false;
                    t.title.clear();
                }
            }
        }
        self.native_players
            .retain(|p| !session.tab(p.tab).is_some_and(|t| t.servo));
    }
    pub(super) fn poll_servo(&mut self) -> Result<(), String> {
        let mut changed = false;
        for tab in self.servo_tabs.values_mut() {
            changed |= tab.poll();
        }
        if changed {
            self.sync()?;
        }
        Ok(())
    }
    pub(super) fn stop_servo(&mut self, id: u64) {
        if let Some(s) = self.servo_tabs.get_mut(&id).filter(|s| !s.ready) {
            s.phase = Phase::Failed;
            s.ready = false;
        }
    }
    pub(super) fn engine_preference(
        &self,
        id: u64,
        url: &str,
    ) -> Option<site_ui::EnginePreference> {
        if self.profile.private {
            return None;
        }
        site_engine_host(url)?;
        let target = url.to_owned();
        Some(site_ui::EnginePreference {
            current: self.state.settings.site_engine(url),
            servo_allowed: webrust2_routes::tab_allowed(url) && !self.signins.contains_key(&id),
            set: Rc::new(move |choice| queue(Msg::SetSiteEngine(id, target.clone(), choice))),
        })
    }
    pub(super) fn servo_site_info(&self, hwnd: HWND, id: u64, url: &str) {
        use site_ui::UnobservedSite::*;
        let state = match self.servo_tabs.get(&id) {
            Some(s) if s.ready => Servo,
            Some(s) if matches!(s.phase, Phase::Failed) => ServoFailed,
            Some(s) if !matches!(s.phase, Phase::Fallback) => ServoStarting,
            _ => WebView2Unavailable,
        };
        site_ui::show_without_webview(hwnd, url, state, self.engine_preference(id, url));
    }
    pub(super) fn apply_site_engine(
        &mut self,
        id: u64,
        url: &str,
        choice: SiteEngine,
    ) -> Result<(), String> {
        if self.closing.is_some()
            || self.profile.private
            || !self
                .state
                .session
                .windows
                .iter()
                .any(|w| w.active == id && w.active_tab().is_some_and(|t| t.url == url))
        {
            return Ok(());
        }
        if chosen(choice)
            && !self
                .engine_preference(id, url)
                .is_some_and(|p| p.servo_allowed)
        {
            return Err("Servo requires a public HTTPS page.".into());
        }
        let previous = self.state.settings.site_engine(url);
        if self.state.settings.set_site_engine(url, choice) {
            let dirty = self.dirty;
            self.dirty = true;
            if let Err(err) = self.save() {
                self.state.settings.set_site_engine(url, previous);
                self.dirty = dirty;
                return Err(err);
            }
            if let Some(env) = &self.env {
                env.refresh_preferences(false, &self.state.settings);
            }
        }
        self.servo_tabs.remove(&id);
        self.native_players.retain(|p| p.tab != id);
        if let Some(t) = self.state.session.tab_mut(id) {
            t.failed = false;
        }
        self.sync()
    }
}
