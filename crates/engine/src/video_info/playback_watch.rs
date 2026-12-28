use super::{batch, Request, MAX_EVENT, MAX_PLAYERS};
use serde::Deserialize;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
    time::Instant,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ContentLoadingEventHandler,
    DevToolsProtocolEventReceivedEventHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2DevToolsProtocolEventReceiver, ICoreWebView2_3,
    },
    ProcessFailedEventHandler,
};
use windows::core::{w, Interface, BOOL};

#[derive(Default)]
struct ActivePlayers {
    ids: BTreeSet<Box<str>>,
    incomplete: bool,
    seen: bool,
}

impl ActivePlayers {
    fn invalidate(&mut self) {
        self.ids.clear();
        self.incomplete = true;
    }

    fn accept(&mut self, json: &str) -> Result<(), ()> {
        if self.incomplete {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct PlayerEvent {
            value: String,
        }
        #[derive(Deserialize)]
        struct Event<'a> {
            #[serde(borrow)]
            event: Option<&'a str>,
        }

        let (id, events) = batch::parse(json, "events", 256)?;
        let player_id: &str = &id;
        batch::visit(events, |record| {
            let item: PlayerEvent = serde_json::from_str(record).map_err(|_| ())?;
            let event: Event<'_> = serde_json::from_str(&item.value).map_err(|_| ())?;
            match event.event {
                Some("kPlay") => {
                    self.seen = true;
                    if !self.ids.contains(player_id) {
                        if self.ids.len() == MAX_PLAYERS {
                            return Err(());
                        }
                        self.ids.insert(player_id.into());
                    }
                }
                Some("kPause" | "kEnded" | "kSuspended" | "kWebMediaPlayerDestroyed" | "kLoad") => {
                    self.seen = true;
                    self.ids.remove(player_id);
                }
                _ => {}
            }
            Ok(())
        })
    }
}

#[derive(Clone, Copy)]
enum Sample {
    Unrequested,
    Pending(Instant),
    Complete(Option<bool>),
}

#[derive(Clone, Copy)]
enum Phase {
    Enabling,
    Enabled,
    Closed,
}

struct Session {
    core: ICoreWebView2_3,
    phase: Cell<Phase>,
    request: Cell<Option<Request>>,
    players: RefCell<ActivePlayers>,
    sample: Cell<Sample>,
    document: Cell<u64>,
}

fn is_awake(core: &ICoreWebView2_3) -> bool {
    let mut suspended = BOOL::default();
    (unsafe { core.IsSuspended(&mut suspended) }).is_ok() && !suspended.as_bool()
}

impl Session {
    fn disable(&self) {
        let request = self.request.take();
        if !is_awake(&self.core) {
            return;
        }
        // Hold the shared Media-domain lease until this command finishes so
        // a playback details snapshot cannot race the disable request.
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_, _| {
            drop(request);
            Ok(())
        }));
        let _ = unsafe {
            self.core
                .CallDevToolsProtocolMethod(w!("Media.disable"), w!("{}"), &done)
        };
    }
}

/// Read renderer-reported player transitions for as long as the native
/// Task Manager observes this view. A single DOM reading seeds each document.
pub struct PlaybackWatch {
    session: Rc<Session>,
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    events: Option<i64>,
    loading: Option<i64>,
    failed: Option<i64>,
}

impl PlaybackWatch {
    pub fn start(core: &ICoreWebView2) -> Option<Self> {
        let request = Request::reserve(core.as_raw() as usize)?;
        let core = core.cast::<ICoreWebView2_3>().ok()?;
        if !is_awake(&core) {
            return None;
        }
        let receiver =
            unsafe { core.GetDevToolsProtocolEventReceiver(w!("Media.playerEventsAdded")) }.ok()?;
        let session = Rc::new(Session {
            core: core.clone(),
            phase: Cell::new(Phase::Closed),
            request: Cell::new(Some(request)),
            players: RefCell::default(),
            sample: Cell::new(Sample::Unrequested),
            document: Cell::new(0),
        });
        let mut watch = Self {
            session: session.clone(),
            receiver,
            events: None,
            loading: None,
            failed: None,
        };

        let weak = Rc::downgrade(&session);
        let events = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
            let Some(session) = weak.upgrade() else {
                return Ok(());
            };
            if matches!(session.phase.get(), Phase::Closed) || session.players.borrow().incomplete {
                return Ok(());
            }
            let json = batch::read(args, MAX_EVENT);
            let mut players = session.players.borrow_mut();
            let tracked_before = players.ids.len();
            let seen_before = players.seen;
            players.seen = false;
            if json.is_none_or(|payload| players.accept(&payload).is_err()) {
                players.invalidate();
            }
            if players.seen
                && matches!(session.phase.get(), Phase::Enabled)
                && (tracked_before != players.ids.len() || players.ids.is_empty())
            {
                session.document.set(session.document.get().wrapping_add(1));
                session.sample.set(Sample::Unrequested);
            }
            players.seen |= seen_before;
            Ok(())
        }));
        let mut token = 0;
        unsafe {
            watch
                .receiver
                .add_DevToolsProtocolEventReceived(&events, &mut token)
        }
        .ok()?;
        watch.events = Some(token);

        let weak = Rc::downgrade(&session);
        let loading = ContentLoadingEventHandler::create(Box::new(move |_, _| {
            if let Some(session) = weak.upgrade() {
                *session.players.borrow_mut() = ActivePlayers::default();
                session.document.set(session.document.get().wrapping_add(1));
                session.sample.set(Sample::Unrequested);
            }
            Ok(())
        }));
        unsafe { core.add_ContentLoading(&loading, &mut token) }.ok()?;
        watch.loading = Some(token);

        let weak = Rc::downgrade(&session);
        let failed = ProcessFailedEventHandler::create(Box::new(move |_, _| {
            if let Some(session) = weak.upgrade() {
                session.players.borrow_mut().invalidate();
                session.document.set(session.document.get().wrapping_add(1));
                session.sample.set(Sample::Complete(None));
            }
            Ok(())
        }));
        unsafe { core.add_ProcessFailed(&failed, &mut token) }.ok()?;
        watch.failed = Some(token);

        session.phase.set(Phase::Enabling);
        let enabling = session.clone();
        let enabled =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
                if status.is_err() {
                    enabling.phase.set(Phase::Closed);
                    drop(enabling.request.take());
                } else if matches!(enabling.phase.replace(Phase::Enabled), Phase::Closed) {
                    enabling.phase.set(Phase::Closed);
                    enabling.disable();
                }
                Ok(())
            }));
        if unsafe { core.CallDevToolsProtocolMethod(w!("Media.enable"), w!("{}"), &enabled) }
            .is_err()
        {
            session.phase.set(Phase::Closed);
            return None;
        }
        Some(watch)
    }

    pub fn playing(&self) -> Option<bool> {
        if self.failed() || !is_awake(&self.session.core) {
            return None;
        }
        if matches!(self.session.sample.get(), Sample::Unrequested) {
            self.read_document();
        }
        let players = self.session.players.borrow();
        if !players.ids.is_empty() {
            return Some(true);
        }
        if let Sample::Complete(Some(playing)) = self.session.sample.get() {
            return Some(playing);
        }
        if self.loading() {
            return None;
        }
        (matches!(self.session.phase.get(), Phase::Enabled) && players.seen && !players.incomplete)
            .then_some(false)
    }

    pub fn loading(&self) -> bool {
        matches!(self.session.sample.get(), Sample::Pending(since) if since.elapsed().as_secs() < 3)
    }

    pub fn failed(&self) -> bool {
        matches!(self.session.phase.get(), Phase::Closed)
    }

    fn read_document(&self) {
        // Seed the document and reconcile native lifecycle transitions. No timer
        // requests a new scan while the same observation remains current.
        let script = w!("(()=>{let remaining=64,incomplete=false;for(const tag of ['video','audio']){const media=document.getElementsByTagName(tag);let i=0;for(;i<media.length&&remaining>0;i++,remaining--){const el=media[i];if(!el.paused&&!el.ended)return true;}incomplete||=i<media.length;}return incomplete?null:false;})()");
        let session = &self.session;
        let document = session.document.get();
        let weak = Rc::downgrade(session);
        session.sample.set(Sample::Pending(Instant::now()));
        let done = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
            if let Some(session) = weak.upgrade() {
                if session.document.get() == document
                    && matches!(session.sample.get(), Sample::Pending(_))
                {
                    let observed = match (status.is_ok(), result.as_str()) {
                        (true, "true") => Some(true),
                        (true, "false") => Some(false),
                        _ => None,
                    };
                    session.sample.set(Sample::Complete(observed));
                }
            }
            Ok(())
        }));
        if unsafe { session.core.ExecuteScript(script, &done) }.is_err() {
            session.sample.set(Sample::Complete(None));
        }
    }
}

impl Drop for PlaybackWatch {
    fn drop(&mut self) {
        let previous = self.session.phase.replace(Phase::Closed);
        unsafe {
            if let Some(token) = self.events {
                let _ = self.receiver.remove_DevToolsProtocolEventReceived(token);
            }
            if let Some(token) = self.loading {
                let _ = self.session.core.remove_ContentLoading(token);
            }
            if let Some(token) = self.failed {
                let _ = self.session.core.remove_ProcessFailed(token);
            }
        }
        if matches!(previous, Phase::Enabled) {
            self.session.disable();
        }
        // If enable is still pending, its completion disables the domain.
    }
}
