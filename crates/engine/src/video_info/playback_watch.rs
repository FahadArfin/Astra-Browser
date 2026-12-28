use super::{batch, Request, MAX_EVENT, MAX_PLAYERS};
use serde::{de, Deserialize, Deserializer};
use std::{
    cell::{Cell, RefCell},
    fmt,
    rc::Rc,
    time::Instant,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ContentLoadingEventHandler,
    DevToolsProtocolEventReceivedEventHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2DevToolsProtocolEventReceiver, ICoreWebView2_3,
    },
    ProcessFailedEventHandler, SourceChangedEventHandler,
};
use windows::core::{w, Interface, BOOL, HSTRING};

#[derive(Default)]
struct ActivePlayers {
    ids: Vec<Box<str>>,
    incomplete: bool,
    seen: bool,
}

impl ActivePlayers {
    fn invalidate(&mut self) {
        self.ids = Vec::new();
        self.incomplete = true;
    }

    fn accept(&mut self, json: &str) -> Result<Option<bool>, ()> {
        let (id, events) = batch::parse(json, "events", 256)?;
        // Deserialize the whole sequence with one decoder so escaped values
        // in a replay share a scratch buffer across records.
        let mut input = serde_json::Deserializer::from_str(events.get());
        let transition = input.deserialize_seq(LastTransition).map_err(|_| ())?;
        input.end().map_err(|_| ())?;

        // Each batch describes one player. Apply its final transition once,
        // including when the initial replay contains both starts and stops.
        let Some(playing) = transition else {
            return Ok(None);
        };
        let index = self
            .ids
            .iter()
            .position(|known| known.as_ref() == id.as_ref());
        match (playing, index) {
            (true, None) => {
                if self.ids.len() == MAX_PLAYERS {
                    return Err(());
                }
                self.ids.push(id.into_owned().into_boxed_str());
            }
            (false, Some(index)) => {
                self.ids.swap_remove(index);
            }
            _ => {}
        }
        self.seen = true;
        Ok(transition)
    }
}

#[derive(Deserialize)]
struct PlayerEvent {
    #[serde(rename = "value", deserialize_with = "deserialize_transition")]
    playing: Option<bool>,
}

struct LastTransition;

impl<'de> de::Visitor<'de> for LastTransition {
    type Value = Option<bool>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of Media events")
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut events: A) -> Result<Self::Value, A::Error> {
        let mut transition = None;
        while let Some(event) = events.next_element::<PlayerEvent>()? {
            if event.playing.is_some() {
                transition = event.playing;
            }
        }
        Ok(transition)
    }
}

fn deserialize_transition<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    struct Transition;

    impl de::Visitor<'_> for Transition {
        type Value = Option<bool>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON-encoded Media event")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            #[derive(Deserialize)]
            struct Event<'a> {
                #[serde(borrow)]
                event: Option<&'a str>,
            }

            let event: Event<'_> = serde_json::from_str(value).map_err(E::custom)?;
            Ok(match event.event {
                Some("kPlay") => Some(true),
                Some("kPause" | "kEnded" | "kSuspended" | "kWebMediaPlayerDestroyed" | "kLoad") => {
                    Some(false)
                }
                _ => None,
            })
        }
    }

    deserializer.deserialize_str(Transition)
}

#[derive(Clone, Copy)]
enum Sample {
    Unrequested,
    Pending(Instant),
    Complete(Option<bool>),
}

#[derive(Clone, Copy)]
enum Phase {
    Enabling(Instant),
    Enabled,
    Closed,
}

struct Session {
    core: ICoreWebView2_3,
    phase: Cell<Phase>,
    request: Cell<Option<Request>>,
    players: RefCell<ActivePlayers>,
    sample: Cell<Sample>,
    sample_revision: Cell<u64>,
}

fn is_awake(core: &ICoreWebView2_3) -> bool {
    let mut suspended = BOOL::default();
    (unsafe { core.IsSuspended(&mut suspended) }).is_ok() && !suspended.as_bool()
}

impl Session {
    fn reset_sample(&self, sample: Sample) {
        self.sample_revision
            .set(self.sample_revision.get().wrapping_add(1));
        self.sample.set(sample);
    }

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
    source_changed: Option<i64>,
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
            sample_revision: Cell::new(0),
        });
        let mut watch = Self {
            session: session.clone(),
            receiver,
            events: None,
            loading: None,
            source_changed: None,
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
            let transition = json
                .as_deref()
                .ok_or(())
                .and_then(|payload| players.accept(payload));
            let reconcile = match transition {
                Err(()) => {
                    players.invalidate();
                    true
                }
                Ok(Some(playing)) => playing || players.ids.is_empty(),
                Ok(None) => false,
            };
            if reconcile && !matches!(session.sample.get(), Sample::Unrequested) {
                session.reset_sample(Sample::Unrequested);
            }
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
                session.reset_sample(Sample::Unrequested);
            }
            Ok(())
        }));
        unsafe { core.add_ContentLoading(&loading, &mut token) }.ok()?;
        watch.loading = Some(token);

        let weak = Rc::downgrade(&session);
        let source_changed = SourceChangedEventHandler::create(Box::new(move |_, args| {
            let (Some(session), Some(args)) = (weak.upgrade(), args) else {
                return Ok(());
            };
            let mut new_document = BOOL::default();
            unsafe { args.IsNewDocument(&mut new_document)? };
            if !new_document.as_bool() {
                // YouTube and Twitch can switch players through the History
                // API. Refresh the DOM fallback while retaining native player
                // IDs that may still be playing in this document.
                session.reset_sample(Sample::Unrequested);
            }
            Ok(())
        }));
        unsafe { core.add_SourceChanged(&source_changed, &mut token) }.ok()?;
        watch.source_changed = Some(token);

        let weak = Rc::downgrade(&session);
        let failed = ProcessFailedEventHandler::create(Box::new(move |_, _| {
            if let Some(session) = weak.upgrade() {
                session.players.borrow_mut().invalidate();
                session.reset_sample(Sample::Complete(None));
            }
            Ok(())
        }));
        unsafe { core.add_ProcessFailed(&failed, &mut token) }.ok()?;
        watch.failed = Some(token);

        session.phase.set(Phase::Enabling(Instant::now()));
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
        // A native active player already answers the playback question. Seed
        // the fallback only when the protocol cannot establish playback.
        if !self.session.players.borrow().ids.is_empty() {
            return Some(true);
        }
        if matches!(self.session.sample.get(), Sample::Unrequested) && !self.awaiting_replay() {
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
        self.awaiting_replay()
            || matches!(self.session.sample.get(), Sample::Pending(since) if since.elapsed().as_secs() < 3)
    }

    fn awaiting_replay(&self) -> bool {
        // Give the initial Media replay a chance to answer before dispatching
        // a script. A slow enable callback cannot hold the fallback forever.
        matches!(self.session.phase.get(), Phase::Enabling(since) if since.elapsed().as_secs() < 1)
    }

    pub fn failed(&self) -> bool {
        matches!(self.session.phase.get(), Phase::Closed)
    }

    fn read_document(&self) {
        // Seed the document and reconcile native lifecycle transitions. No timer
        // requests a new scan while the same observation remains current.
        static SCRIPT: std::sync::LazyLock<HSTRING> = std::sync::LazyLock::new(|| {
            // Indexed reads can stop at the first playing element without
            // asking for the full size of either live HTMLCollection.
            HSTRING::from(
                "(()=>{let remaining=64;for(const tag of ['video','audio']){\
                 const media=document.getElementsByTagName(tag);for(let i=0;;i++){\
                 const el=media.item(i);if(el===null)break;if(remaining--===0)return null;\
                 if(!el.paused&&!el.ended)return true;}}return false;})()",
            )
        });
        let session = &self.session;
        let revision = session.sample_revision.get();
        let weak = Rc::downgrade(session);
        session.sample.set(Sample::Pending(Instant::now()));
        let done = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
            if let Some(session) = weak.upgrade() {
                if session.sample_revision.get() == revision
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
        if crate::player_frame::execute(&session.core, &SCRIPT, &done).is_err() {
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
            if let Some(token) = self.source_changed {
                let _ = self.session.core.remove_SourceChanged(token);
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
