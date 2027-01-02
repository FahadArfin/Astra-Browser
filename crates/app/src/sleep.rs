//! WebView2 lifecycle operations run on the UI apartment. Completions only
//! enqueue messages. Selection, navigation and profile settings can all change
//! while a request is in flight.

use super::{metrics, queue, App, Live, Msg};
use engine::{downloads, media, privacy, DocumentStamp};
use model::{
    lifecycle::{self, Pressure, Risk, State},
    navigation, Settings, Tab,
};
use std::{
    collections::{HashMap, VecDeque},
    ptr::null_mut,
    rc::Rc,
    time::{Duration, Instant},
};
use ui::dialog;
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

const MAX_PROBE_AGE: Duration = Duration::from_secs(5);
const RECHECK_DELAY: Duration = Duration::from_secs(120);
const PUMP_SLICE: Duration = Duration::from_millis(3);
const WARM_TAB_LIMIT: usize = 3;
const WARM_GRACE: Duration = Duration::from_secs(5 * 60);
const SLICKDEALS_SLEEP_AFTER: Duration = Duration::from_secs(90);
const RECLAIM_SETTLE_MS: u32 = 750;

#[derive(Default)]
pub(super) struct Reclaim {
    queue: VecDeque<Candidate>,
    automatic: VecDeque<Candidate>,
    sleepers: VecDeque<Candidate>,
    warm_sleepers: [Option<u64>; WARM_TAB_LIMIT],
    recent_checks: HashMap<u64, RecentCheck>,
    discard_pressure: Pressure,
    automatic_released: usize,
    checked: usize,
    softened: usize,
    suspended: usize,
    released: usize,
    pressure_since: Option<Instant>,
    running: bool,
    before: Option<metrics::reclaim::ResidentRam>,
    after: Option<metrics::reclaim::ResidentRam>,
    settle: Option<ReclaimSettle>,
}

struct ReclaimSettle(usize);

impl Drop for ReclaimSettle {
    fn drop(&mut self) {
        unsafe { KillTimer(null_mut(), self.0) };
    }
}

struct Candidate {
    id: u64,
    epoch: u64,
    hidden: Instant,
}

fn pop_candidate(queue: &mut VecDeque<Candidate>) -> Option<Candidate> {
    let candidate = queue.pop_front()?;
    if queue.is_empty() {
        *queue = VecDeque::new();
    }
    Some(candidate)
}

// Remember only when to retry, never a page's contents or clearance to sleep.
struct RecentCheck {
    epoch: u64,
    hidden: Instant,
    checked: Instant,
    // A budget deferral can be probed again when a slot opens. It confers
    // no permission to suspend or discard, even on the same document.
    budget_deferred: bool,
}

impl RecentCheck {
    fn applies(&self, epoch: u64, hidden: Instant, now: Instant) -> bool {
        self.epoch == epoch
            && self.hidden == hidden
            && now.duration_since(self.checked) < RECHECK_DELAY
    }
}

fn needs_observation(
    epoch: u64,
    hidden: Instant,
    now: Instant,
    sleep_after: Duration,
    veto: Option<&RecentCheck>,
) -> bool {
    let can_suspend = now.duration_since(hidden) >= sleep_after;
    // Give a newly due suspension its own fresh check, even if the previous
    // attempt at a low target was vetoed just before the deadline.
    !veto.is_some_and(|v| {
        v.applies(epoch, hidden, now)
            && (!can_suspend || v.checked.duration_since(hidden) >= sleep_after)
    })
}

impl Reclaim {
    fn remember_warm_sleepers(&mut self, sleepers: &[Candidate], now: Instant, timeout: Duration) {
        self.warm_sleepers = [None; WARM_TAB_LIMIT];
        let recent = sleepers
            .iter()
            .rev()
            .take_while(|c| now.duration_since(c.hidden) < timeout + WARM_GRACE);
        for (slot, candidate) in self.warm_sleepers.iter_mut().zip(recent) {
            *slot = Some(candidate.id);
        }
    }

    fn keeps_warm(&self, id: u64) -> bool {
        self.discard_pressure == Pressure::Elevated && self.warm_sleepers.contains(&Some(id))
    }

    fn can_discard(&self, sleeper: bool) -> bool {
        self.automatic_released < self.discard_pressure.discard_limit()
            && (sleeper || self.discard_pressure == Pressure::Critical)
    }

    // A new sample may end or narrow this sweep, never extend it. Renew
    // permission to unload only during a full policy sweep.
    fn confirm_pressure(&mut self, measured: Pressure, sleeper: bool) -> bool {
        self.discard_pressure = self.discard_pressure.min(measured);
        if self.discard_pressure == Pressure::Normal {
            self.pressure_since = None;
        }
        self.can_discard(sleeper)
    }

    pub(super) fn waiting_for_sample(&self, timer: usize) -> bool {
        self.settle.as_ref().is_some_and(|settle| settle.0 == timer)
    }

    pub(super) fn summary(&self) -> String {
        let Some(before) = self.before.as_ref() else {
            return "Memory savings\nFree memory now (Ctrl+Shift+F8) measures RAM before and after cleaning up eligible background pages and caches.".into();
        };
        if self.running {
            return format!(
                "Memory savings\nFree memory in progress    {} unloaded · {} suspended · {} queued",
                self.released,
                self.suspended,
                self.queue.len()
            );
        }
        let ram = self.after.as_ref().map_or_else(
            || "Waiting for the RAM sample after cleanup.".into(),
            |after| before.compare(after),
        );
        format!(
            "Memory savings\nLast memory cleanup    {} considered · {} unloaded · {} suspended · {} given a low-memory target\n{ram}",
            self.checked, self.released, self.suspended, self.softened
        )
    }
}

fn background(session: &model::Session, id: u64) -> bool {
    session
        .windows
        .iter()
        .all(|w| w.active != id && w.split != Some(id))
}

fn configured_sleep_after(settings: &Settings) -> Duration {
    Duration::from_secs(u64::from(settings.sleep_minutes) * 60)
}

fn slickdeals_homepage(url: &str) -> bool {
    matches!(
        url,
        "https://slickdeals.net/" | "https://www.slickdeals.net/"
    )
}

fn primary_slickdeals_homepage(session: &model::Session, settings: &Settings) -> Option<u64> {
    if !settings.slickdeals_lite || configured_sleep_after(settings) <= SLICKDEALS_SLEEP_AFTER {
        return None;
    }
    // Prefer a visible copy, then an awake copy. Use a stable order when
    // there are several copies in the background.
    session
        .windows
        .iter()
        .flat_map(|w| w.tabs.iter().map(move |tab| (w, tab)))
        .filter(|(_, tab)| slickdeals_homepage(&tab.url))
        .min_by_key(|(w, tab)| {
            (
                tab.id != w.active && w.split != Some(tab.id),
                tab.sleeping || tab.discarded,
                tab.id,
            )
        })
        .map(|(_, tab)| tab.id)
}

fn suspension_after(tab: &Tab, configured: Duration, primary: Option<u64>) -> Duration {
    if primary.is_some_and(|id| id != tab.id) && slickdeals_homepage(&tab.url) {
        configured.min(SLICKDEALS_SLEEP_AFTER)
    } else {
        configured
    }
}

fn sustained(settings: &Settings, since: Option<Instant>) -> bool {
    settings.release_sleepers
        && settings.sleep_minutes != 0
        && since.is_some_and(|start| start.elapsed() >= Duration::from_secs(30))
}

fn ready_for_release(
    settings: &Settings,
    since: Option<Instant>,
    suspended: Option<Instant>,
) -> bool {
    sustained(settings, since)
        && suspended.is_some_and(|start| start.elapsed() >= Duration::from_secs(60))
}

// Only the initial shell-issued Navigate is known to be a GET. In particular,
// a POST response or a replaced history entry may look like a static page.
// Preserve controllers with any additional navigation or history.
fn reloadable(live: &Live, tab: &Tab, expect_suspended: bool) -> bool {
    use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::ICoreWebView2_3};
    use windows::core::{Interface, BOOL, PWSTR};
    if live.navigation_count != 1 {
        return false;
    }
    let core = &live.view.core;
    let (mut back, mut forward, mut suspended) =
        (BOOL::default(), BOOL::default(), BOOL::default());
    let mut source = PWSTR::null();
    unsafe {
        if core.CanGoBack(&mut back).is_err()
            || back.as_bool()
            || core.CanGoForward(&mut forward).is_err()
            || forward.as_bool()
            || core
                .cast::<ICoreWebView2_3>()
                .and_then(|core| core.IsSuspended(&mut suspended))
                .is_err()
            || suspended.as_bool() != expect_suspended
        {
            return false;
        }
        let result = core.Source(&mut source);
        let source = take_pwstr(source);
        result.is_ok() && source == tab.url
    }
}

pub(super) struct Pending<D = DocumentStamp> {
    token: u64,
    url: Rc<str>,
    document: D,
    started: Instant,
    hidden: Instant,
    manual: bool,
    release: bool,
    suspending: bool,
    discard: bool,
}

impl<D> Pending<D> {
    fn bulk(&self) -> bool {
        self.manual && self.release
    }
    fn interactive(&self) -> bool {
        self.manual && !self.release
    }
    fn matches_tab(&self, hidden: Option<Instant>, shown: bool, tab: &Tab) -> bool {
        !shown
            && hidden == Some(self.hidden)
            && self.url.as_ref() == tab.url
            && self.started.elapsed() <= MAX_PROBE_AGE
    }

    // Only called after the fresh snapshot and local protections both pass.
    // A sleeper was resumed for reassessment. Its previous release decision
    // must not override a changed timer, pressure or release preference.
    fn target(
        &self,
        tab: &Tab,
        settings: &Settings,
        pressure: Pressure,
        suspend_after: Duration,
    ) -> State {
        if self.bulk() {
            return State::Discarded;
        }
        if self.interactive() {
            return State::Suspended;
        }
        let age = self.hidden.elapsed();
        let target = lifecycle::decide(tab, settings, Some(age), Some(Risk::Clear), pressure);
        // The shorter delay permits suspension only. Discard still requires
        // the configured deadline and the usual pressure and reload checks.
        if !self.release
            && settings.sleep_minutes != 0
            && age >= suspend_after
            && matches!(target, State::Background | State::Idle | State::LowMemory)
        {
            return State::Suspended;
        }
        if self.release && matches!(target, State::Suspended | State::Discarded) {
            if settings.release_sleepers && pressure != Pressure::Normal {
                State::Discarded
            } else {
                State::Suspended
            }
        } else {
            target
        }
    }

    // A stale failure has no effect. A stale success must be resumed, which
    // also undoes any newer suspension already waiting in the message queue.
    // In that case invalidate both, but leave a new observation alone.
    fn finish(slot: &mut Option<Self>, token: u64, ok: bool) -> Option<Self> {
        slot.take_if(|p| p.suspending && (p.token == token || ok))
    }
}

impl Pending {
    fn current(&self, hidden: Option<Instant>, shown: bool, tab: &Tab) -> bool {
        self.matches_tab(hidden, shown, tab) && self.document.is_current()
    }
}

impl Live {
    /// Invalidate the request before entering WebView2. A reload can precede
    /// NavigationStarting, even with a successful TrySuspend already queued.
    pub(super) fn cancel_sleep(&mut self, tab: &mut Tab) {
        self.suspended_at = None;
        self.suspended_manually = false;
        let suspending = self.probe.take().is_some_and(|p| p.suspending);
        self.hidden = self.hidden.map(|_| Instant::now());
        if tab.sleeping || suspending {
            tab.sleeping = false;
            tab.discarded = false;
            media::resume(&self.view.core);
            self.low = false;
            self.manual_low = false;
        } else {
            set_low(self, tab.id, false);
        }
    }
}

fn eligible(
    tab: &Tab,
    settings: &Settings,
    manual: bool,
    interactive: bool,
    manual_low: bool,
) -> bool {
    !tab.sleeping
        && (manual || manual_low || settings.sleep_minutes != 0)
        && unprotected(tab, settings, manual, interactive)
}

// Bulk memory cleanup can bypass the timer, but it is never an explicit
// request to disconnect a chat. Recheck that distinction on async completion.
fn unprotected(tab: &Tab, settings: &Settings, manual: bool, interactive: bool) -> bool {
    (manual || !settings.compatibility_mode(&tab.url))
        && !tab.keep_awake
        && !tab.pinned
        && !tab.failed
        && !tab.loading
        && !tab.audio
        && !downloads::active(tab.id)
        && !lifecycle::excluded_for_sleep(&tab.url, &settings.exclusions, interactive)
}

fn capture_clear(decisions: Option<Vec<(String, String)>>) -> bool {
    decisions.is_some_and(|items| {
        items.iter().all(|(kind, state)| {
            !matches!(kind.as_str(), "Camera" | "Microphone") || state == "Deny"
        })
    })
}

fn hint_due(earliest: Option<Duration>, age: Duration, manual_low: bool) -> bool {
    manual_low || earliest.is_some_and(|delay| age >= delay)
}

// The page probe completes before the UI queue processes its result. Recheck
// the actual controller, including temporary visibility for preview capture,
// and native media state before applying or accepting reclamation.
fn native_reclaim_clear(live: &Live, id: u64) -> bool {
    use windows::core::BOOL;
    let mut visible = BOOL::from(true);
    let mut fullscreen = BOOL::from(true);
    let core = &live.view.core;
    unsafe {
        live.view.controller.IsVisible(&mut visible).is_ok()
            && !visible.as_bool()
            && core.ContainsFullScreenElement(&mut fullscreen).is_ok()
            && !fullscreen.as_bool()
            && media::playing_audio(core) == Some(false)
            && !live.view.capture_blocks_reclaim()
            && !downloads::active(id)
    }
}

fn set_low(live: &mut Live, id: u64, low: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_19;
    use windows::{core::Interface, Win32::Foundation::E_NOINTERFACE};

    let low = low && !live.normal_restore_pending && native_reclaim_clear(live, id);
    if !low {
        live.manual_low = false;
        if live.low || live.normal_restore_pending {
            live.normal_restore_pending = !media::low_memory(&live.view.core, false);
            if !live.normal_restore_pending {
                live.low = false;
            }
        }
        return;
    }
    if live.low {
        return;
    }
    if media::low_memory(&live.view.core, true) {
        live.low = true;
    } else if !matches!(live.view.core.cast::<ICoreWebView2_19>(), Err(error) if error.code() == E_NOINTERFACE)
    {
        // A failed readback can follow a successful write. Keep retrying a
        // failed rollback without presenting the LOW hint as confirmed.
        live.normal_restore_pending = !media::low_memory(&live.view.core, false);
    }
}

fn report(live: &Live, manual: bool, message: &str) {
    if manual {
        dialog::info(live.parent, "Suspend tab", message);
    }
}

impl App {
    fn sleep_after_for(&self, id: u64) -> Duration {
        let settings = &self.state.settings;
        let configured = configured_sleep_after(settings);
        if !settings.slickdeals_lite || configured <= SLICKDEALS_SLEEP_AFTER {
            return configured;
        }
        let session = &self.state.session;
        let Some(tab) = session.tab(id).filter(|tab| slickdeals_homepage(&tab.url)) else {
            return configured;
        };
        suspension_after(
            tab,
            configured,
            primary_slickdeals_homepage(session, settings),
        )
    }

    pub(super) fn apply_sleep_preferences(&mut self) {
        let settings = &self.state.settings;
        let low_after = lifecycle::low_memory_after(settings, self.pressure);
        let configured = configured_sleep_after(settings);
        let primary = primary_slickdeals_homepage(&self.state.session, settings);
        self.reclaim.automatic = VecDeque::new();
        self.reclaim.sleepers = VecDeque::new();
        self.reclaim.warm_sleepers = [None; WARM_TAB_LIMIT];
        self.reclaim.recent_checks = HashMap::new();
        self.reclaim.pressure_since = None;
        self.reclaim.discard_pressure = Pressure::Normal;
        for tab in self
            .state
            .session
            .windows
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
        {
            let Some(live) = self.live.get_mut(&tab.id) else {
                continue;
            };
            if !tab.sleeping && live.probe.is_none() && !live.low {
                continue;
            }
            let request = live.probe.as_ref();
            let interactive = live.suspended_manually || request.is_some_and(Pending::interactive);
            let manual = interactive || request.is_some_and(|p| p.manual);
            let delay = if tab.sleeping {
                (settings.sleep_minutes != 0).then(|| suspension_after(tab, configured, primary))
            } else {
                low_after
            };
            let hidden = live.hidden;
            let too_early = !manual
                && !live.manual_low
                && delay.is_none_or(|delay| hidden.is_none_or(|start| start.elapsed() < delay));
            let cancel_automatic_suspend = request.is_some_and(|p| !p.manual && p.suspending);
            if cancel_automatic_suspend
                || too_early
                || (!manual && settings.compatibility_mode(&tab.url))
                || lifecycle::excluded_for_sleep(&tab.url, &settings.exclusions, interactive)
            {
                live.cancel_sleep(tab);
                // Re-evaluate at the new deadline for the existing hidden interval.
                live.hidden = hidden;
            } else {
                // Retire queued script completions while preserving an explicit
                // low-memory hint and any separately requested manual work.
                drop(live.probe.take_if(|p| !p.manual));
            }
        }
    }

    pub(super) fn free_memory(&mut self) {
        if self.closing.is_some() || self.reclaim.running {
            return;
        }
        self.reclaim.settle = None;
        self.reclaim.before = Some(metrics::reclaim::sample(
            self.env.as_ref().map(|env| &env.raw),
        ));
        self.reclaim.after = None;
        self.stop_capture();
        ui::previews::clear_all();
        self.retire_missing_restore_previews();
        ui::icons::clear_all();
        self.prune_favicon_uploads();
        ui::release_paint_cache();
        let mut queue = Vec::new();
        for (&id, l) in &self.live {
            if let Some(hidden) = l
                .hidden
                .filter(|_| !l.shown && l.probe.is_none() && background(&self.state.session, id))
            {
                queue.push(Candidate {
                    id,
                    epoch: l.epoch,
                    hidden,
                });
            }
        }
        queue.sort_unstable_by_key(|c| c.hidden);
        self.reclaim.queue = queue.into();
        self.reclaim.automatic = VecDeque::new();
        self.reclaim.sleepers = VecDeque::new();
        self.reclaim.softened = 0;
        self.reclaim.checked = 0;
        self.reclaim.suspended = 0;
        self.reclaim.released = 0;
        self.reclaim.running = true;
        self.pump_reclaim();
    }

    // Bound simultaneous observations and resumes even for very large sessions.
    // Never start a queued check on a different page or after a visit to that tab.
    pub(super) fn pump_reclaim(&mut self) {
        if !self.reclaim.running
            && self.reclaim.automatic.is_empty()
            && self.reclaim.sleepers.is_empty()
        {
            return;
        }
        if self.closing.is_some() {
            self.reclaim.queue = VecDeque::new();
            self.reclaim.automatic = VecDeque::new();
            self.reclaim.sleepers = VecDeque::new();
            self.reclaim.running = false;
            self.reclaim.before = None;
            return;
        }
        let manual = self.reclaim.running;
        let allow_sleepers =
            !self.gaming_active || self.reclaim.discard_pressure == Pressure::Critical;
        if !manual && !allow_sleepers && self.reclaim.automatic.is_empty() {
            return;
        }
        let capacity = if self.gaming_active && !manual { 1 } else { 4 };
        let mut active = 0;
        let mut bulk = 0;
        for p in self.live.values().filter_map(|l| l.probe.as_ref()) {
            if p.started.elapsed() <= MAX_PROBE_AGE {
                active += 1;
                if p.bulk() {
                    bulk += 1;
                }
            }
        }
        // Synchronous vetoes do not consume a slot. Limit a run of rejected
        // items to keep other window messages responsive.
        let started = Instant::now();
        for _ in 0..48 {
            if active >= capacity || started.elapsed() >= PUMP_SLICE {
                break;
            }
            let sleeper = !manual && allow_sleepers && !self.reclaim.sleepers.is_empty();
            let Some(c) = (if manual {
                pop_candidate(&mut self.reclaim.queue)
            } else if sleeper {
                pop_candidate(&mut self.reclaim.sleepers)
            } else {
                pop_candidate(&mut self.reclaim.automatic)
            }) else {
                break;
            };
            if manual {
                self.reclaim.checked += 1;
            } else if !sleeper
                && !self.reclaim.can_discard(false)
                && self
                    .reclaim
                    .recent_checks
                    .get(&c.id)
                    .is_some_and(|r| r.budget_deferred)
            {
                continue;
            }
            if self.live.get(&c.id).is_some_and(|l| {
                l.epoch == c.epoch && l.hidden == Some(c.hidden) && l.probe.is_none()
            }) {
                self.begin_probe(c.id, manual, manual || sleeper);
                if self.live.get(&c.id).is_some_and(|l| l.probe.is_some()) {
                    if let Some(recent) = self.reclaim.recent_checks.get_mut(&c.id) {
                        recent.budget_deferred = false;
                    }
                    active += 1;
                    if manual {
                        bulk += 1;
                    } else if sleeper {
                        // Only one sleeper may wake for reassessment per sweep.
                        self.reclaim.sleepers = VecDeque::new();
                    }
                }
            }
        }
        if manual && self.reclaim.queue.is_empty() && bulk == 0 {
            self.reclaim.running = false;
            // WebView2 can release working sets after its suspend and close calls return.
            // Only a manual cleanup arms this timer.
            let timer = unsafe { SetTimer(null_mut(), 0, RECLAIM_SETTLE_MS, None) };
            if timer == 0 {
                self.finish_reclaim_sample();
            } else {
                self.reclaim.settle = Some(ReclaimSettle(timer));
            }
        }
    }

    pub(super) fn finish_reclaim_sample(&mut self) {
        self.reclaim.settle = None;
        if self.closing.is_some() {
            self.reclaim.before = None;
            return;
        }
        self.reclaim.after = Some(metrics::reclaim::sample(
            self.env.as_ref().map(|env| &env.raw),
        ));
    }

    pub(super) fn sweep(&mut self) {
        // Release old slots after a large close or unload without rehashing on
        // each removal. Keep some headroom for normal tab use.
        let live_capacity = self.live.len().max(16);
        if self.live.capacity() > live_capacity.saturating_mul(4) {
            self.live.shrink_to(live_capacity.saturating_mul(2));
        }
        let (mb, system) = metrics::memory(self.env.as_ref().map(|env| &env.raw));
        let pressure = Pressure::from_usage(&self.state.settings, mb, system);
        let stable = self
            .pressure
            .with_recovery_margin(&self.state.settings, mb, system);
        if stable != self.pressure {
            self.pressure = stable;
            self.cache_policy();
        }
        let settings = &self.state.settings;
        if pressure == Pressure::Normal || !settings.release_sleepers || settings.sleep_minutes == 0
        {
            self.reclaim.pressure_since = None;
        } else {
            self.reclaim.pressure_since.get_or_insert_with(Instant::now);
        }
        self.reclaim.discard_pressure = pressure;
        self.reclaim.automatic_released = 0;
        let mut sleepers = Vec::new();
        let count = self
            .state
            .session
            .windows
            .iter()
            .map(|w| w.tabs.len())
            .sum();
        self.trend.record(mb, count);
        let earliest = lifecycle::low_memory_after(settings, self.pressure);
        let sleep_after = configured_sleep_after(settings);
        let primary = primary_slickdeals_homepage(&self.state.session, settings);
        let now = Instant::now();
        self.reclaim.recent_checks.retain(|id, veto| {
            self.live.get(id).is_some_and(|live| {
                (earliest.is_some() || live.manual_low)
                    && live
                        .hidden
                        .is_some_and(|hidden| veto.applies(live.epoch, hidden, now))
            })
        });
        // The map can outlive all the tabs whose checks populated it.
        let checked_capacity = self.reclaim.recent_checks.len().max(16);
        if self.reclaim.recent_checks.capacity() > checked_capacity.saturating_mul(4) {
            self.reclaim
                .recent_checks
                .shrink_to(checked_capacity.saturating_mul(2));
        }
        let mut candidates = Vec::new();
        // Keep a sign-in round trip alive while the user chooses an account
        // or completes MFA. Closing either controller ends protection.
        let mut signing_in = std::collections::HashSet::new();
        for (&child, live) in &self.live {
            if let Some((parent, generation, start)) = live.sign_in {
                if now.saturating_duration_since(start) < Duration::from_secs(300)
                    && self
                        .live
                        .get(&parent)
                        .is_some_and(|l| l.generation == generation)
                {
                    signing_in.extend([parent, child]);
                }
            }
        }
        // Walk the session once instead of scanning its tabs for each view.
        for tab in self.state.session.windows.iter().flat_map(|w| &w.tabs) {
            let id = tab.id;
            let Some(live) = self.live.get_mut(&id) else {
                continue;
            };
            if let Some(request) = &live.probe {
                if request.started.elapsed() <= MAX_PROBE_AGE {
                    continue;
                }
                let (manual, suspending) = (request.interactive(), request.suspending);
                live.probe = None;
                if suspending {
                    media::resume(&live.view.core);
                    live.low = false;
                } else {
                    set_low(live, id, false);
                }
                report(live, manual, "The page did not respond in time.");
            }
            // A selected controller has already lost its hidden timestamp.
            // Retry failed NORMAL restoration even after it becomes visible.
            if live.normal_restore_pending || (live.low && live.hidden.is_none()) {
                set_low(live, id, false);
                if live.normal_restore_pending {
                    continue;
                }
            }
            let Some(hidden) = live.hidden else { continue };
            if live.shown
                || signing_in.contains(&id)
                || live.inspecting
                || live.view.capture_blocks_reclaim()
                || !background(&self.state.session, id)
            {
                set_low(live, id, false);
                continue;
            }
            if tab.sleeping {
                if !self.reclaim.running
                    && now.duration_since(hidden) >= sleep_after
                    && ready_for_release(settings, self.reclaim.pressure_since, live.suspended_at)
                    && unprotected(tab, settings, false, false)
                    && live.navigation_count == 1
                {
                    // Defer history, source and suspension COM calls to the
                    // bounded pump. Skip failed preflights without waking.
                    sleepers.push(Candidate {
                        hidden,
                        id,
                        epoch: live.epoch,
                    });
                }
                continue;
            }
            let suspend_after = suspension_after(tab, sleep_after, primary);
            let observe_after = earliest.map(|delay| delay.min(suspend_after));
            if !hint_due(observe_after, now.duration_since(hidden), live.manual_low)
                || !eligible(tab, settings, false, false, live.manual_low)
            {
                set_low(live, id, false);
                continue;
            }
            let recent = self.reclaim.recent_checks.get(&id);
            let retry = pressure == Pressure::Critical
                && now.duration_since(hidden) >= sleep_after
                && live.low
                && recent.is_some_and(|r| r.budget_deferred);
            if !self.reclaim.running
                && (retry || needs_observation(live.epoch, hidden, now, suspend_after, recent))
            {
                // Prefer potential first-navigation unloads over history-rich
                // controllers under critical pressure. Oldest first per class.
                let priority = if pressure != Pressure::Critical {
                    0
                } else if now.duration_since(hidden) < sleep_after {
                    2
                } else {
                    u8::from(live.navigation_count != 1)
                };
                candidates.push((priority, hidden, id));
            }
        }
        if !self.reclaim.running {
            sleepers.sort_unstable_by_key(|c| (c.hidden, c.id));
            // Protect the most recently hidden sleepers for a short return
            // window. Remember them at critical pressure too, since pressure
            // can drop between the sweep and a release completion.
            self.reclaim
                .remember_warm_sleepers(&sleepers, now, sleep_after);
            self.reclaim.sleepers = sleepers.into();
            candidates.sort_unstable();
            self.reclaim.automatic = candidates
                .into_iter()
                .map(|(_, hidden, id)| Candidate {
                    hidden,
                    id,
                    epoch: self.live[&id].epoch,
                })
                .collect();
            self.pump_reclaim();
        }
    }

    pub(super) fn probe(&mut self, id: u64, manual: bool) {
        self.begin_probe(id, manual, false);
    }
    fn begin_probe(&mut self, id: u64, manual: bool, release: bool) {
        if self.capture_pending.as_ref().is_some_and(|c| c.id == id) {
            self.stop_capture();
        }
        let interactive = manual && !release;
        let background = background(&self.state.session, id);
        let suspend_after = self.sleep_after_for(id);
        let Some(live) = self.live.get_mut(&id) else {
            return;
        };
        let Some(tab) = self.state.session.tab_mut(id) else {
            return;
        };
        let Some(hidden) = live.hidden.filter(|_| !live.shown && background) else {
            report(
                live,
                interactive,
                "Switch to another tab before suspending this one.",
            );
            return;
        };
        if live.probe.is_some() {
            report(live, interactive, "A sleep check is already in progress.");
            return;
        }
        // WebView2 can report a navigation before the shell handles its
        // queued events. Bind the whole observation to the native document.
        let Some(document) = live.view.document_stamp() else {
            report(live, interactive, "Wait for navigation to finish first.");
            return;
        };
        // A queued tab may have waited through a settings change.
        if release
            && !manual
            && (!tab.sleeping
                || !self.reclaim.can_discard(true)
                || self.reclaim.keeps_warm(id)
                || hidden.elapsed() < configured_sleep_after(&self.state.settings)
                || !ready_for_release(
                    &self.state.settings,
                    self.reclaim.pressure_since,
                    live.suspended_at,
                ))
        {
            return;
        }
        if !manual
            && !release
            && !hint_due(
                lifecycle::low_memory_after(&self.state.settings, self.pressure)
                    .map(|delay| delay.min(suspend_after)),
                hidden.elapsed(),
                live.manual_low,
            )
        {
            set_low(live, id, false);
            return;
        }
        if self.closing.is_some()
            || live.inspecting
            || live.view.capture_blocks_reclaim()
            || !unprotected(tab, &self.state.settings, manual, interactive)
            || (!release && tab.sleeping)
            || (release && (!manual || tab.sleeping) && !reloadable(live, tab, tab.sleeping))
        {
            report(
                live,
                interactive,
                "This tab is busy, protected or already asleep.",
            );
            return;
        }
        if tab.sleeping {
            // Refresh permissions and media state before escalation. Never
            // discard on the basis of a pre-suspension observation alone.
            live.cancel_sleep(tab);
            live.hidden = Some(hidden);
        }
        if !document.is_current() || live.view.capture_blocks_reclaim() {
            return;
        }
        // Multiple attempts can belong to a single document epoch. Give
        // each a unique token without invalidating unrelated page callbacks.
        self.serial += 1;
        let token = self.serial;
        live.probe = Some(Pending {
            token,
            url: Rc::from(tab.url.as_str()),
            document,
            started: Instant::now(),
            hidden,
            manual,
            release,
            suspending: false,
            discard: false,
        });

        // Check stored capture permissions before the page observation so the
        // media and editing checks are as close to the decision as possible.
        let origin = navigation::origin(&tab.url);
        privacy::permissions(&live.view.core, &origin, move |decisions| {
            if capture_clear(decisions) {
                queue(Msg::ProbeReady(id, token));
            } else {
                queue(Msg::Probe(id, token, None, manual));
            }
        });
    }

    pub(super) fn probe_ready(&self, id: u64, token: u64) {
        // Profile reads can complete after a tab has closed. Resolve the view
        // only on the app queue and require the same request on that view.
        let Some(live) = self.live.get(&id) else {
            return;
        };
        let Some(pending) = live
            .probe
            .as_ref()
            .filter(|p| p.token == token && !p.suspending)
        else {
            return;
        };
        let manual = pending.manual;
        if !self
            .state
            .session
            .tab(id)
            .is_some_and(|tab| pending.current(live.hidden, live.shown, tab))
        {
            queue(Msg::Probe(id, token, None, manual));
            return;
        }
        let timeline = !pending.interactive()
            && self.state.settings.lightweight_x
            && !self.state.settings.compatibility_mode(&pending.url);
        media::probe_sleep(
            &live.view.core,
            !self.profile.private,
            timeline.then_some(pending.url.as_ref()),
            move |snapshot| queue(Msg::Probe(id, token, snapshot, manual)),
        );
    }

    pub(super) fn probed(
        &mut self,
        id: u64,
        token: u64,
        snap: Option<media::Snapshot>,
        manual: bool,
    ) {
        let suspend_after = self.sleep_after_for(id);
        let Some(live) = self.live.get_mut(&id) else {
            return;
        };
        let Some(pending) = live
            .probe
            .take_if(|p| p.token == token && !p.suspending && p.manual == manual)
        else {
            return;
        };
        let background = background(&self.state.session, id);
        let Some(tab) = self.state.session.tab_mut(id) else {
            return;
        };
        let settings = &self.state.settings;
        // A low target needs a fresh activity check too. A muted video
        // can start playing without an audible-state notification.
        if !pending.interactive() && pending.current(live.hidden, live.shown, tab) {
            self.reclaim.recent_checks.insert(
                id,
                RecentCheck {
                    epoch: live.epoch,
                    hidden: pending.hidden,
                    checked: pending.started,
                    budget_deferred: false,
                },
            );
        }
        let Some(snapshot) = snap.filter(|s| {
            !s.playing
                && !live.inspecting
                && !live.view.capture_blocks_reclaim()
                && self.closing.is_none()
                && background
                && pending.current(live.hidden, live.shown, tab)
                && eligible(
                    tab,
                    settings,
                    manual,
                    pending.interactive(),
                    live.manual_low,
                )
        }) else {
            set_low(live, id, false);
            report(live, pending.interactive(), "Astra could not rule out active media, a transfer or unsaved work. The tab stayed awake.");
            return;
        };
        // Quiet scripted pages can accept a lower memory target while keeping
        // their JS and connections live. They must never reach TrySuspend.
        // A controller with history, SPA navigation or a non-GET response
        // must stay alive. A verified low target still preserves its state.
        let age = pending.hidden.elapsed();
        let low_due =
            lifecycle::low_memory_after(settings, self.pressure).is_some_and(|delay| age >= delay);
        let suspend_due = settings.sleep_minutes != 0 && age >= suspend_after;
        if !snapshot.safe_to_sleep
            || (pending.bulk() && !reloadable(live, tab, false))
            || (!manual && live.manual_low && !low_due && !suspend_due)
        {
            let low = pending.bulk() || (!manual && (low_due || live.manual_low));
            set_low(live, id, low);
            if pending.bulk() && live.low {
                // Keep the explicit request for this hidden interval only.
                // Activity, navigation and wake all clear it with the hint.
                live.manual_low = true;
                self.reclaim.softened += 1;
            }
            report(
                live,
                pending.interactive(),
                "This page may have active scripts or unsaved work. The tab stayed awake.",
            );
            return;
        }
        let target = pending.target(tab, settings, self.pressure, suspend_after);
        // A retained low-memory hint cannot authorize controller release.
        let target = if !manual && target == State::Discarded {
            pending.target(tab, settings, self.reclaim.discard_pressure, suspend_after)
        } else {
            target
        };
        match target {
            State::Discarded
                if !manual
                    && !pending.release
                    && !self.reclaim.can_discard(false)
                    && !settings.release_sleepers =>
            {
                // Keep the controller eligible for a later critical sweep.
                // Already sleeping pages require separate opt-in to release.
                set_low(live, id, true);
                if live.low && live.navigation_count == 1 {
                    if let Some(recent) = self.reclaim.recent_checks.get_mut(&id) {
                        recent.budget_deferred = true;
                    }
                }
            }
            State::Suspended | State::Discarded => {
                // Do not mix a low-memory hint with the suspension API.
                // A failed reset leaves the page alive until re-evaluation.
                set_low(live, id, false);
                if live.low || live.normal_restore_pending {
                    report(live, pending.interactive(), "The engine could not restore the normal memory target. This tab stayed awake.");
                    return;
                }
                // Visibility or fullscreen video can change while the probe
                // completion is queued, before the app observes a media event.
                if !native_reclaim_clear(live, id) {
                    report(
                        live,
                        pending.interactive(),
                        "The view is visible or may have active media. The tab stayed awake.",
                    );
                    return;
                }
                if !pending.current(live.hidden, live.shown, tab) {
                    return;
                }
                if let Some(scroll) = snapshot.scroll.filter(|&scroll| tab.scroll != scroll) {
                    tab.scroll = scroll;
                    self.dirty = true;
                }
                // Give the engine a chance to veto even critical pressure.
                live.probe = Some(Pending {
                    suspending: true,
                    discard: target == State::Discarded
                        && (manual || self.reclaim.can_discard(pending.release)),
                    ..pending
                });
                media::suspend(
                    &live.view.core,
                    || {
                        !live.view.capture_blocks_reclaim()
                            && !downloads::active(id)
                            && live
                                .probe
                                .as_ref()
                                .is_some_and(|p| p.current(live.hidden, live.shown, tab))
                    },
                    move |ok| queue(Msg::Slept(id, token, ok)),
                );
            }
            _ => set_low(live, id, target == State::LowMemory),
        }
    }

    pub(super) fn slept(&mut self, id: u64, token: u64, ok: bool) {
        let background = background(&self.state.session, id);
        let suspend_after = self.sleep_after_for(id);
        let Some(live) = self.live.get_mut(&id) else {
            return;
        };
        let Some(tab) = self.state.session.tab_mut(id) else {
            return;
        };
        if token < live.generation {
            return; // A previous controller was closed and replaced.
        }
        if tab.sleeping {
            return;
        }
        let pending = Pending::finish(&mut live.probe, token, ok);
        // TrySuspend can finish after a wake, navigation or change in policy.
        // Undo a late success on this controller, even if the request was cancelled.
        if ok
            && !live.inspecting
            && !live.view.capture_blocks_reclaim()
            && background
            && self.closing.is_none()
            && pending.as_ref().is_some_and(|p| {
                p.token == token
                    && p.current(live.hidden, live.shown, tab)
                    && eligible(tab, &self.state.settings, p.manual, p.interactive(), false)
                    && (p.manual
                        || p.hidden.elapsed()
                            >= if p.release {
                                configured_sleep_after(&self.state.settings)
                            } else {
                                suspend_after
                            })
            })
            && native_reclaim_clear(live, id)
        {
            let p = pending.as_ref().unwrap();
            let discard = p.discard
                && (p.bulk()
                    || (self.reclaim.can_discard(p.release)
                        && (!p.release
                            || sustained(&self.state.settings, self.reclaim.pressure_since))))
                && reloadable(live, tab, true)
                && (p.bulk() || {
                    // Queued probes can outlive pressure or a target change.
                    // Sample only after all other release gates pass. The
                    // shared cap also covers concurrently completed probes.
                    let settings = &self.state.settings;
                    let (mb, system) = if settings.memory_mb == 0 {
                        (0, metrics::system_memory())
                    } else {
                        metrics::memory(self.env.as_ref().map(|env| &env.raw))
                    };
                    let measured = Pressure::from_usage(settings, mb, system);
                    self.reclaim.confirm_pressure(measured, p.release)
                        && !(p.release && self.reclaim.keeps_warm(id))
                });
            // History and pressure reads can service native callbacks. A new
            // document, capture request or download now vetoes suspension.
            if !live.view.capture_blocks_reclaim()
                && p.current(live.hidden, live.shown, tab)
                && !downloads::active(id)
            {
                tab.sleeping = true;
                tab.discarded = discard;
                live.suspended_at = Some(Instant::now());
                live.suspended_manually = p.interactive();
                if discard {
                    self.live.remove(&id);
                    self.reclaim.recent_checks.remove(&id);
                    if p.bulk() {
                        self.reclaim.released += 1;
                    } else {
                        self.reclaim.automatic_released += 1;
                    }
                } else if p.bulk() {
                    self.reclaim.suspended += 1;
                }
                return;
            }
        }
        if ok {
            media::resume(&live.view.core);
            live.low = false;
        } else if pending.is_some() {
            set_low(live, id, false);
        }
        if let Some(pending) = pending {
            report(
                live,
                pending.interactive(),
                "The tab could not be suspended and stayed awake.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_recovery_closes_the_budget_until_a_new_sweep() {
        let mut reclaim = Reclaim {
            discard_pressure: Pressure::Critical,
            pressure_since: Some(Instant::now()),
            ..Default::default()
        };
        assert!(reclaim.confirm_pressure(Pressure::Critical, false));
        assert!(!reclaim.confirm_pressure(Pressure::Elevated, false));
        assert!(reclaim.can_discard(true));
        assert!(!reclaim.confirm_pressure(Pressure::Critical, false));
        assert!(!reclaim.confirm_pressure(Pressure::Normal, true));
        assert!(reclaim.pressure_since.is_none());
        assert!(!reclaim.confirm_pressure(Pressure::Critical, true));
    }

    #[test]
    fn automatic_completions_share_one_bounded_release_budget() {
        let mut reclaim = Reclaim {
            discard_pressure: Pressure::Critical,
            ..Default::default()
        };
        for _ in 0..3 {
            assert!(reclaim.confirm_pressure(Pressure::Critical, false));
            reclaim.automatic_released += 1;
        }
        assert!(!reclaim.can_discard(false));
        assert!(!reclaim.can_discard(true));
        reclaim.automatic_released = 1;
        assert!(!reclaim.confirm_pressure(Pressure::Elevated, true));
    }

    #[test]
    fn warm_sleepers_are_recent_and_critical_pressure_can_release_them() {
        let timeout = Duration::from_secs(60);
        let now = Instant::now() + timeout + WARM_GRACE;
        let sleepers: Vec<_> = (1..=5)
            .map(|id| Candidate {
                id,
                epoch: id,
                hidden: now - timeout - Duration::from_secs(60 * (6 - id)),
            })
            .collect();
        let mut reclaim = Reclaim {
            discard_pressure: Pressure::Elevated,
            ..Default::default()
        };
        reclaim.remember_warm_sleepers(&sleepers, now, timeout);
        assert_eq!(reclaim.warm_sleepers, [Some(5), Some(4), Some(3)]);
        assert!(!reclaim.keeps_warm(2));
        assert!(reclaim.keeps_warm(5));
        reclaim.discard_pressure = Pressure::Critical;
        assert!(!reclaim.keeps_warm(5));
        assert!(reclaim.confirm_pressure(Pressure::Elevated, true));
        assert!(reclaim.keeps_warm(5));

        reclaim.remember_warm_sleepers(&sleepers, now + WARM_GRACE, timeout);
        assert_eq!(reclaim.warm_sleepers, [None; WARM_TAB_LIMIT]);
    }

    #[test]
    fn explicit_hint_survives_sweeps_before_the_timer_without_enabling_automatic_sleep() {
        let age = Duration::from_secs(15);
        for earliest in [None, Some(Duration::from_secs(450))] {
            assert!(hint_due(earliest, age, true));
            assert!(!hint_due(earliest, age, false));
        }
        let hidden = Instant::now();
        let recent = RecentCheck {
            epoch: 1,
            hidden,
            checked: hidden,
            budget_deferred: false,
        };
        for seconds in (15..120).step_by(15) {
            assert!(!needs_observation(
                1,
                hidden,
                hidden + Duration::from_secs(seconds),
                Duration::ZERO,
                Some(&recent)
            ));
        }
        assert!(needs_observation(
            1,
            hidden,
            hidden + RECHECK_DELAY,
            Duration::ZERO,
            Some(&recent)
        ));
    }

    #[test]
    fn veto_retries_are_bounded_by_document_visibility_and_deadline() {
        let hidden = Instant::now();
        let timer = Duration::from_secs(60);
        let checked = hidden + Duration::from_secs(45);
        let mut veto = RecentCheck {
            epoch: 7,
            hidden,
            checked,
            budget_deferred: false,
        };
        let due = |veto: &RecentCheck, now| needs_observation(7, hidden, now, timer, Some(veto));
        assert!(!due(&veto, checked));
        let deadline = hidden + timer;
        assert!(due(&veto, deadline));
        veto.checked = deadline;
        let next = deadline + Duration::from_secs(15);
        assert!(!due(&veto, next));

        assert!(due(&veto, deadline + RECHECK_DELAY));
        assert!(needs_observation(8, hidden, next, timer, Some(&veto)));
        assert!(needs_observation(7, deadline, next, timer, Some(&veto)));
    }

    #[test]
    fn sustained_pressure_needs_consent_timer_and_a_full_minute_asleep() {
        let now = Instant::now();
        let pressure = Some(now - Duration::from_secs(30));
        let sleeping = Some(now - Duration::from_secs(60));
        let mut s = Settings::default();
        assert!(!ready_for_release(&s, pressure, sleeping));
        s.release_sleepers = true;
        assert!(!ready_for_release(&s, Some(now), sleeping));
        assert!(!ready_for_release(&s, pressure, Some(now)));
        assert!(ready_for_release(&s, pressure, sleeping));
        s.sleep_minutes = 0;
        assert!(!ready_for_release(&s, pressure, sleeping));
    }

    #[test]
    fn selected_and_split_tabs_are_protected_across_all_windows() {
        let mut session = model::Session::default();
        session.windows.push(model::Window {
            active: 2,
            split: Some(3),
            ..Default::default()
        });
        session.windows.push(model::Window {
            active: 4,
            ..Default::default()
        });
        assert!(background(&session, 1));
        for id in [2, 3, 4] {
            assert!(!background(&session, id));
        }
    }

    #[test]
    fn slickdeals_keeps_one_homepage_on_the_configured_timer() {
        let mut settings = Settings {
            sleep_minutes: 10,
            slickdeals_lite: true,
            ..Settings::default()
        };
        let homepage = |id, url: &str| Tab {
            id,
            url: url.into(),
            ..Tab::default()
        };
        let root = homepage(1, "https://slickdeals.net/");
        let www = homepage(2, "https://www.slickdeals.net/");
        let mut session = model::Session {
            windows: vec![model::Window {
                tabs: vec![root.clone()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let delay = |tab: &Tab, session: &model::Session, settings: &Settings| {
            suspension_after(
                tab,
                configured_sleep_after(settings),
                primary_slickdeals_homepage(session, settings),
            )
        };
        let normal = configured_sleep_after(&settings);
        assert_eq!(delay(&root, &session, &settings), normal);

        session.windows.push(model::Window {
            tabs: vec![www.clone()],
            split: Some(www.id),
            ..Default::default()
        });
        assert_eq!(delay(&www, &session, &settings), normal);
        assert_eq!(delay(&root, &session, &settings), SLICKDEALS_SLEEP_AFTER);
        session.windows[1].split = None;
        assert_eq!(delay(&root, &session, &settings), normal);
        assert_eq!(delay(&www, &session, &settings), SLICKDEALS_SLEEP_AFTER);

        for url in [
            "http://slickdeals.net/",
            "https://slickdeals.net/deals/",
            "https://slickdeals.net/?q=deal",
            "https://slickdeals.net/#deals",
            "https://slickdeals.net.example.org/",
        ] {
            assert_eq!(delay(&homepage(3, url), &session, &settings), normal);
        }
        settings.slickdeals_lite = false;
        assert_eq!(delay(&www, &session, &settings), normal);
        settings.slickdeals_lite = true;
        for minutes in [0, 1] {
            settings.sleep_minutes = minutes;
            assert_eq!(
                delay(&www, &session, &settings),
                configured_sleep_after(&settings)
            );
        }
    }

    fn attempt() -> Pending<()> {
        let now = Instant::now();
        Pending {
            token: 2,
            url: Rc::from("https://host.test/page"),
            document: (),
            started: now,
            hidden: now,
            manual: false,
            release: false,
            suspending: false,
            discard: false,
        }
    }

    #[test]
    fn early_homepage_sleep_preserves_protections_and_the_discard_deadline() {
        let mut request = Pending {
            hidden: Instant::now() - SLICKDEALS_SLEEP_AFTER,
            ..attempt()
        };
        let mut tab = Tab {
            url: "https://slickdeals.net/".into(),
            ..Tab::default()
        };
        let mut settings = Settings {
            sleep_minutes: 10,
            slickdeals_lite: true,
            ..Settings::default()
        };
        let early = SLICKDEALS_SLEEP_AFTER;
        assert_eq!(
            request.target(&tab, &settings, Pressure::Critical, early),
            State::Suspended
        );
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Critical,
                configured_sleep_after(&settings)
            ),
            State::LowMemory
        );
        tab.pinned = true;
        assert_eq!(
            request.target(&tab, &settings, Pressure::Critical, early),
            State::ActiveBackground
        );
        tab.pinned = false;
        settings.exclusions.push("slickdeals.net".into());
        assert_eq!(
            request.target(&tab, &settings, Pressure::Critical, early),
            State::ActiveBackground
        );
        settings.exclusions.clear();
        request.hidden = Instant::now() - configured_sleep_after(&settings);
        assert_eq!(
            request.target(&tab, &settings, Pressure::Critical, early),
            State::Discarded
        );
        settings.sleep_minutes = 0;
        assert_eq!(
            request.target(&tab, &settings, Pressure::Critical, early),
            State::Background
        );
    }

    #[test]
    fn automatic_release_rechecks_policy_and_manual_cleanup_bypasses_the_timer() {
        let mut request = Pending {
            hidden: Instant::now() - Duration::from_secs(90),
            release: true,
            ..attempt()
        };
        let tab = Tab {
            url: request.url.to_string(),
            ..Tab::default()
        };
        let mut settings = Settings {
            sleep_minutes: 1,
            release_sleepers: true,
            ..Settings::default()
        };
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Elevated,
                configured_sleep_after(&settings)
            ),
            State::Discarded
        );
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Normal,
                configured_sleep_after(&settings)
            ),
            State::Suspended
        );
        settings.release_sleepers = false;
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Critical,
                configured_sleep_after(&settings)
            ),
            State::Suspended
        );
        settings.sleep_minutes = 10;
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Critical,
                configured_sleep_after(&settings)
            ),
            State::LowMemory
        );
        settings.sleep_minutes = 0;
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Critical,
                configured_sleep_after(&settings)
            ),
            State::Background
        );
        request.manual = true;
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Normal,
                configured_sleep_after(&settings)
            ),
            State::Discarded
        );
        request.release = false;
        assert_eq!(
            request.target(
                &tab,
                &settings,
                Pressure::Normal,
                configured_sleep_after(&settings)
            ),
            State::Suspended
        );
    }

    #[test]
    fn delayed_results_require_the_same_hidden_interval_and_url() {
        let request = attempt();
        let now = request.hidden;
        let mut tab = Tab {
            url: request.url.to_string(),
            ..Tab::default()
        };
        assert!(request.matches_tab(Some(now), false, &tab));
        assert!(!request.matches_tab(None, false, &tab));
        assert!(!request.matches_tab(Some(now), true, &tab));
        assert!(!request.matches_tab(Some(now + Duration::from_millis(1)), false, &tab));
        tab.url.push_str("#editor");
        assert!(!request.matches_tab(Some(now), false, &tab));
        tab.url = request.url.to_string();
        let expired = Pending {
            started: now - MAX_PROBE_AGE - Duration::from_millis(1),
            ..request
        };
        assert!(!expired.matches_tab(Some(now), false, &tab));
    }

    #[test]
    fn late_success_invalidates_a_new_suspension_but_not_an_observation() {
        let mut slot = Some(attempt());
        assert!(Pending::finish(&mut slot, 1, true).is_none());
        slot.as_mut().unwrap().suspending = true;
        assert!(Pending::finish(&mut slot, 1, false).is_none());
        let interrupted = Pending::finish(&mut slot, 1, true).unwrap();
        assert_ne!(interrupted.token, 1);
        assert!(Pending::finish(&mut slot, 2, true).is_none());
    }

    #[test]
    fn cancelling_an_observation_retires_its_queued_script() {
        let mut slot = Some(attempt());
        let target = Rc::downgrade(&slot.as_ref().unwrap().url);
        drop(slot.replace(attempt()));
        assert!(target.upgrade().is_none());
    }

    #[test]
    fn camera_microphone_and_unknown_profile_state_veto_sleep() {
        assert!(!capture_clear(None));
        assert!(capture_clear(Some(Vec::new())));
        for kind in ["Camera", "Microphone"] {
            for state in ["Allow", "Unknown"] {
                assert!(!capture_clear(Some(vec![(kind.into(), state.into())])));
            }
            assert!(capture_clear(Some(vec![(kind.into(), "Deny".into())])));
        }
    }

    #[test]
    fn manual_requests_bypass_only_the_automatic_timer() {
        let mut settings = Settings {
            sleep_minutes: 0,
            ..Settings::default()
        };
        let mut tab = Tab {
            url: "https://host.test/page".into(),
            ..Tab::default()
        };
        assert!(!eligible(&tab, &settings, false, false, false));
        assert!(eligible(&tab, &settings, true, true, false));
        tab.keep_awake = true;
        assert!(!eligible(&tab, &settings, true, true, false));
        tab.keep_awake = false;
        tab.audio = true;
        tab.muted = true;
        assert!(!eligible(&tab, &settings, true, true, false));
        tab.audio = false;
        settings
            .compatibility_sites
            .insert("https://host.test".into());
        assert!(!eligible(&tab, &settings, false, false, true));
        assert!(eligible(&tab, &settings, true, false, false));
        settings.exclusions.push("host.test".into());
        assert!(!eligible(&tab, &settings, true, true, false));
    }
}
