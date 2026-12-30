mod continuity;
mod recovery;

pub use continuity::{controls, refresh, wait_disposition, Control};
pub use recovery::{has_retry_source, retry_source_url};

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    DownloadStartingEventHandler, NavigationCompletedEventHandler, StateChangedEventHandler,
};
use windows::{
    core::{Error, Interface, Result, BOOL},
    Win32::Foundation::{E_ACCESSDENIED, E_POINTER},
};

const MAX_RECENT_FILES: usize = 8;

thread_local! {
    // Astra runs each profile in its own process. WebView2 reports completions on its UI thread.
    static RECENT_FILES: RefCell<VecDeque<PathBuf>> = const { RefCell::new(VecDeque::new()) };
}

pub fn recent_files() -> Vec<PathBuf> {
    RECENT_FILES.with_borrow(|files| files.iter().cloned().collect())
}

pub fn clear_recent_files() {
    RECENT_FILES.with_borrow_mut(VecDeque::clear);
}

fn remember_completed_file(path: PathBuf) {
    RECENT_FILES.with_borrow_mut(|files| {
        files.retain(|entry| entry != &path);
        files.push_front(path);
        files.truncate(MAX_RECENT_FILES);
    });
}

// Count guards separately across admission and controller lifetimes.
// The tree releases storage as tabs leave, even after a large burst of downloads.
#[derive(Default)]
struct Activity {
    tabs: BTreeMap<u64, ActiveTab>,
    last_admission: u64,
}

#[derive(Default)]
struct ActiveTab {
    holders: usize,
    revision: u64,
}

static ACTIVE: LazyLock<Mutex<Activity>> = LazyLock::new(Mutex::default);

fn activity() -> MutexGuard<'static, Activity> {
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn active(id: u64) -> bool {
    activity().tabs.contains_key(&id)
}

pub fn any_active() -> bool {
    !activity().tabs.is_empty()
}

/// The download activity covered by this close prompt, limited to its tabs.
pub struct CloseReview<'a> {
    affected: &'a [u64],
    reviewed: BTreeMap<u64, u64>,
}

impl<'a> CloseReview<'a> {
    pub fn capture(affected: &'a [u64]) -> Self {
        let active = activity();
        let reviewed = affected
            .iter()
            .filter_map(|&id| active.tabs.get(&id).map(|tab| (id, tab.revision)))
            .collect();
        Self { affected, reviewed }
    }

    pub fn has_pending(&self) -> bool {
        !self.reviewed.is_empty()
    }

    /// A newer attempt on an affected tab needs fresh consent while that
    /// tab still has pending activity. Completions alone never block closing.
    pub fn permits_close(&self) -> bool {
        let active = activity();
        self.affected.iter().all(|id| {
            active
                .tabs
                .get(id)
                .is_none_or(|tab| self.reviewed.get(id) == Some(&tab.revision))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    ReputationRequired,
    ControlsUnavailable,
    CancellationFailed,
    Malicious,
    PolicyBlocked,
    SecurityCheckFailed,
    CertificateProblem,
    IntegrityFailure,
}

impl Warning {
    pub fn message(self) -> &'static str {
        match self {
            Self::ReputationRequired => {
                "Download canceled. WebView2 could not confirm the reputation check setting."
            }
            Self::ControlsUnavailable => "Download controls unavailable. Do not open the file.",
            Self::CancellationFailed => {
                "Reputation settings unavailable. Cancellation failed. Do not open the file."
            }
            Self::Malicious => "SmartScreen detected a malicious file. Do not open it.",
            Self::PolicyBlocked => "A security policy blocked the download.",
            Self::SecurityCheckFailed => "The file security check failed. Do not open the file.",
            Self::CertificateProblem => "Download interrupted by a server certificate problem.",
            Self::IntegrityFailure => "The downloaded data failed an integrity check.",
        }
    }

    pub fn takes_precedence_over(self, other: Self) -> bool {
        self.priority() > other.priority()
    }

    fn priority(self) -> u8 {
        match self {
            Self::Malicious => 2,
            Self::CancellationFailed
            | Self::ControlsUnavailable
            | Self::SecurityCheckFailed
            | Self::IntegrityFailure => 1,
            Self::ReputationRequired | Self::PolicyBlocked | Self::CertificateProblem => 0,
        }
    }
}

pub(crate) fn install(
    core: &ICoreWebView2,
    id: u64,
    private: bool,
    send: crate::SendEvent,
) -> Result<()> {
    let key = core.as_raw() as usize;
    let registration = OnceCell::new();
    let retiring = Cell::new(false);
    let core = core.cast::<ICoreWebView2_4>()?;
    let handler = DownloadStartingEventHandler::create(Box::new(move |sender, args| {
        // Native calls below can dispatch callbacks. Protect this admission
        // before querying the event or refreshing the bounded observer pool.
        let admission = PendingDownload::begin(id);
        send(crate::Event::DownloadStarted(id));
        // Most tabs never start a download. Allocate their observer registry
        // and register the navigation fallback only when tracking is needed.
        let get_registration =
            || registration.get_or_init(|| continuity::Registration::new(key, id));
        let retire_view = || {
            // Stop the tab and let the shell retire this controller after the
            // callback. Later admissions must refuse while retirement is queued.
            if !retiring.replace(true) {
                if let Some(view) = sender.as_ref() {
                    let _ = unsafe { view.Stop() };
                }
                send(crate::Event::Failed(id));
            }
        };
        let Some(args) = args else {
            let _ = get_registration().transfers().track(admission, None);
            send(crate::Event::DownloadWarning(
                id,
                Warning::ControlsUnavailable,
            ));
            retire_view();
            return Err(E_POINTER.into());
        };
        let mut canceled = BOOL::default();
        if unsafe { args.Cancel(&mut canceled) }.is_ok() && canceled.as_bool() {
            return Ok(());
        }
        // Recheck at the transfer boundary, including after navigation and
        // when the observer pool is full. This verifies a requirement only.
        // Never hide the runtime's UI or change a verdict or destination.
        let required = sender
            .as_ref()
            .and_then(|core| crate::reputation_checks_required(core).ok())
            .filter(|_| !retiring.get());
        let mut unresolved = None;
        let (download, mode, outcome) = if let Some((warning, canceled)) = cancel_without_reputation(
            required,
            || confirm_start_canceled(&args),
            || {
                let download = unsafe { args.DownloadOperation()? };
                let canceled = unsafe { download.Cancel() };
                if canceled.is_err() {
                    unresolved = Some(download);
                }
                canceled
            },
        ) {
            send(crate::Event::DownloadWarning(id, warning));
            if canceled.is_ok() {
                return canceled;
            }
            // Keep reading native security outcomes if the rejected operation
            // survives both cancellation attempts. Do not offer transfer controls.
            (unresolved, ObservationMode::WarningOnly, canceled)
        } else {
            (
                unsafe { args.DownloadOperation().ok() },
                ObservationMode::Managed,
                Ok(()),
            )
        };
        let registration = get_registration();
        let transfers = registration.transfers();
        let observer = download.map(|download| {
            transfers.refresh_at_capacity();
            let source = sender
                .as_ref()
                .filter(|_| !private && mode.allows_controls())
                .and_then(|sender| recovery::source_at_start(sender, &download));
            Observer::new(download, id, send.clone(), mode, source, !private)
        });
        if let Some(operation) = transfers.track(admission, observer) {
            transfers.observe(&operation);
            if let Some(sender) = sender.as_ref() {
                registration.watch_navigation(sender);
            }
        }

        // WebView2 handles the destination, reputation checks, and progress UI.
        outcome.inspect_err(|_| retire_view())
    }));
    let mut token = 0;
    unsafe { core.add_DownloadStarting(&handler, &mut token) }
}

fn confirm_start_canceled(args: &ICoreWebView2DownloadStartingEventArgs) -> Result<()> {
    let mut canceled = BOOL::default();
    unsafe {
        args.SetCancel(true)?;
        args.Cancel(&mut canceled)?;
    }
    if !canceled.as_bool() {
        return Err(Error::new(
            E_ACCESSDENIED,
            "WebView2 did not retain download cancellation",
        ));
    }
    Ok(())
}

fn cancel_without_reputation(
    required: Option<bool>,
    cancel_start: impl FnOnce() -> Result<()>,
    cancel_operation: impl FnOnce() -> Result<()>,
) -> Option<(Warning, Result<()>)> {
    if required == Some(true) {
        return None;
    }
    let canceled = cancel_start().or_else(|_| cancel_operation());
    let warning = if canceled.is_ok() {
        Warning::ReputationRequired
    } else {
        Warning::CancellationFailed
    };
    Some((warning, canceled))
}

struct PendingDownload {
    tab_id: u64,
}

impl PendingDownload {
    fn begin(tab_id: u64) -> Self {
        let mut active = activity();
        active.last_admission += 1;
        let revision = active.last_admission;
        let tab = active.tabs.entry(tab_id).or_default();
        tab.revision = revision;
        tab.holders += 1;
        Self { tab_id }
    }
}

impl Drop for PendingDownload {
    fn drop(&mut self) {
        if let Entry::Occupied(mut entry) = activity().tabs.entry(self.tab_id) {
            entry.get_mut().holders -= 1;
            if entry.get().holders == 0 {
                entry.remove();
            }
        }
    }
}

// Bound only host bookkeeping. WebView2 still handles every download. If an
// operation is unavailable or the cap displaces an observer, keep a single
// conservative veto until the controller closes without retaining more handles.
const MAX_OBSERVERS: usize = 64;

/// Cached guidance for the close dialog. A watched transfer in progress makes
/// waiting useful. An interrupted or unobserved transfer still vetoes closing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitDisposition {
    Idle,
    Review,
    InProgress,
}

struct Transfers<T> {
    id: u64,
    operations: RefCell<Vec<(Rc<T>, Observation)>>,
    veto: RefCell<Option<PendingDownload>>,
    untracked: Cell<bool>,
    last_capacity_refresh: Cell<Option<Instant>>,
}

impl<T> Transfers<T> {
    fn new(id: u64) -> Self {
        Self {
            id,
            operations: RefCell::new(Vec::new()),
            veto: RefCell::new(None),
            untracked: Cell::new(false),
            last_capacity_refresh: Cell::new(None),
        }
    }

    fn track(&self, admission: PendingDownload, operation: Option<T>) -> Option<Rc<T>> {
        debug_assert_eq!(self.id, admission.tab_id);
        self.veto.borrow_mut().get_or_insert(admission);
        let Some(operation) = operation else {
            self.untracked.set(true);
            return None;
        };
        let mut operations = self.operations.borrow_mut();
        let evicted = if operations.len() == MAX_OBSERVERS {
            self.untracked.set(true);
            let index = operations
                .iter()
                .position(|(_, state)| *state == Observation::WaitingForRuntime)?;
            Some(operations.remove(index))
        } else {
            None
        };
        let operation = Rc::new(operation);
        operations.push((Rc::clone(&operation), Observation::NeedsReview));
        drop(operations);
        drop(evicted);
        Some(operation)
    }

    fn finish(&self, operation: &Rc<T>) {
        // The caller keeps the removed entry alive through this borrow. Its
        // destructor can call back into WebView2 to unregister the listener.
        let mut operations = self.operations.borrow_mut();
        operations.retain(|(other, _)| !Rc::ptr_eq(operation, other));
        // An interrupted operation can become resumable while its controller
        // is alive. Keep the tab protected until its last operation is final.
        if operations.is_empty() {
            *operations = Vec::new();
            if !self.untracked.get() {
                self.veto.borrow_mut().take();
            }
        }
    }

    fn update(&self, operation: &Rc<T>, observation: Observation) -> bool {
        if observation == Observation::Finished {
            self.finish(operation);
            return false;
        }
        let mut operations = self.operations.borrow_mut();
        let Some((_, state)) = operations
            .iter_mut()
            .find(|(entry, _)| Rc::ptr_eq(entry, operation))
        else {
            return false;
        };
        *state = observation;
        true
    }

    fn wait_disposition(&self) -> WaitDisposition {
        let operations = self.operations.borrow();
        if operations
            .iter()
            .any(|(_, state)| *state == Observation::InProgress)
        {
            WaitDisposition::InProgress
        } else if self.untracked.get() || !operations.is_empty() {
            WaitDisposition::Review
        } else {
            WaitDisposition::Idle
        }
    }

    #[cfg(test)]
    fn admit(&self, operation: Option<T>) -> Option<Rc<T>> {
        self.track(PendingDownload::begin(self.id), operation)
    }

    #[cfg(test)]
    fn refresh(&self, finished: impl Fn(&T) -> bool) {
        // Never hold a borrow of the registry across a COM call.
        let snapshot = self.operations.borrow().clone();
        for (operation, _) in snapshot {
            if finished(&operation) {
                self.finish(&operation);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObservationMode {
    Managed,
    WarningOnly,
}

impl ObservationMode {
    fn allows_controls(self) -> bool {
        self == Self::Managed
    }

    fn close_observation(self, state: Observation) -> Observation {
        if self == Self::WarningOnly && state == Observation::InProgress {
            return Observation::NeedsReview;
        }
        state
    }
}

struct Observer {
    download: ICoreWebView2DownloadOperation,
    token: Cell<Option<i64>>,
    id: u64,
    send: crate::SendEvent,
    warning: Cell<Option<COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON>>,
    mode: ObservationMode,
    retry_source: Option<url::Url>,
    retry_blocked: Cell<bool>,
    record_completion: Cell<bool>,
}

impl Observer {
    fn new(
        download: ICoreWebView2DownloadOperation,
        id: u64,
        send: crate::SendEvent,
        mode: ObservationMode,
        retry_source: Option<url::Url>,
        regular_profile: bool,
    ) -> Self {
        Self {
            download,
            token: Cell::new(None),
            id,
            send,
            warning: Cell::new(None),
            mode,
            retry_source,
            retry_blocked: Cell::new(false),
            record_completion: Cell::new(regular_profile && mode.allows_controls()),
        }
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            let _ = unsafe { self.download.remove_StateChanged(token) };
        }
    }
}

impl Transfers<Observer> {
    fn refresh_at_capacity(&self) {
        if self.operations.borrow().len() < MAX_OBSERVERS {
            return;
        }
        let now = Instant::now();
        if self
            .last_capacity_refresh
            .get()
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return;
        }
        self.last_capacity_refresh.set(Some(now));
        // The DownloadStarting handler holds the new admission across calls.
        self.refresh_states();
    }

    fn observe(self: &Rc<Self>, observer: &Rc<Observer>) {
        // The controller owns the operations across navigations. Keep the
        // callbacks weak so neither the operation nor its owner forms a cycle.
        let owner = Rc::downgrade(self);
        let entry = Rc::downgrade(observer);
        let handler = StateChangedEventHandler::create(Box::new(move |_, _| {
            if let (Some(owner), Some(entry)) = (owner.upgrade(), entry.upgrade()) {
                owner.check(&entry);
            }
            Ok(())
        }));
        let mut token = 0;
        if unsafe { observer.download.add_StateChanged(&handler, &mut token) }.is_ok() {
            observer.token.set(Some(token));
        }
        // Cover completion during registration and retry on navigation if the
        // runtime could not register or deliver the state callback.
        self.check(observer);
    }

    fn check(&self, observer: &Rc<Observer>) -> bool {
        let state = observer.read_state().unwrap_or(Observation::NeedsReview);
        self.update(observer, observer.mode.close_observation(state))
    }

    fn refresh_states(&self) {
        let snapshot = self.operations.borrow().clone();
        for (operation, _) in snapshot {
            self.check(&operation);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Observation {
    InProgress,
    NeedsReview,
    WaitingForRuntime,
    Finished,
}

impl Observer {
    fn read_state(&self) -> Result<Observation> {
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
        unsafe { self.download.State(&mut state)? };
        if state != COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
            self.warning.set(None);
            return Ok(match state {
                // The foreground wait refreshes this state when no event arrives.
                COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS => Observation::InProgress,
                COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => {
                    if self.record_completion.replace(false) && !self.retry_blocked.get() {
                        if let Some(path) = continuity::result_path(&self.download) {
                            remember_completed_file(path);
                        }
                    }
                    Observation::Finished
                }
                _ => Observation::NeedsReview,
            });
        }
        let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
        unsafe { self.download.InterruptReason(&mut reason)? };
        if self.warning.replace(Some(reason)) != Some(reason) {
            if let Some(warning) = security_warning(reason) {
                self.retry_blocked.set(true);
                (self.send)(crate::Event::DownloadWarning(self.id, warning));
            }
        }
        let finished = interruption_finished(reason, || {
            let mut can_resume = BOOL::default();
            unsafe { self.download.CanResume(&mut can_resume) }
                .ok()
                .map(|()| can_resume.as_bool())
        });
        Ok(if !finished {
            Observation::NeedsReview
        } else if recoverable_interruption(reason) {
            // Keep the native handle in the bounded observer pool. CanResume
            // may change after an interrupted-state notification.
            Observation::WaitingForRuntime
        } else {
            Observation::Finished
        })
    }
}

fn recoverable_interruption(reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON) -> bool {
    matches!(
        reason,
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FAILED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CONTENT_LENGTH_MISMATCH
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TRANSIENT_ERROR
    )
}

// Report only native interruption reasons. A policy block or incomplete
// security check is distinct from a malicious-file verdict.
fn security_warning(reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON) -> Option<Warning> {
    Some(match reason {
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS => Warning::Malicious,
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY => Warning::PolicyBlocked,
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED => {
            Warning::SecurityCheckFailed
        }
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CERTIFICATE_PROBLEM => {
            Warning::CertificateProblem
        }
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH => Warning::IntegrityFailure,
        _ => return None,
    })
}

fn interruption_finished(
    reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
    can_resume: impl FnOnce() -> Option<bool>,
) -> bool {
    match reason {
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_SHUTDOWN => true,
        // A pause, a transition back to in-progress, or an automatic restart
        // can precede a usable CanResume flag.
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NONE
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT => false,
        _ => can_resume() == Some(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};

    // Activity is process-wide, even when Cargo runs test cases in parallel.
    fn fresh_tab_id() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
        NEXT.fetch_sub(1, Ordering::Relaxed)
    }

    #[test]
    fn download_admission_requires_a_confirmed_reputation_setting() {
        assert!(cancel_without_reputation(
            Some(true),
            || panic!("confirmed transfer must reach the runtime"),
            || panic!("confirmed transfer must reach the runtime"),
        )
        .is_none());

        for required in [Some(false), None] {
            let (warning, canceled) = cancel_without_reputation(
                required,
                || Ok(()),
                || panic!("operation cancellation is unused when SetCancel succeeds"),
            )
            .expect("disabled or unavailable reputation must cancel the download");
            assert_eq!(warning, Warning::ReputationRequired);
            assert!(canceled.is_ok());
        }
    }

    #[test]
    fn download_admission_preserves_the_operation_cancellation_result() {
        for fallback_succeeds in [true, false] {
            let set_cancel_called = Cell::new(false);
            let (warning, canceled) = cancel_without_reputation(
                None,
                || {
                    set_cancel_called.set(true);
                    Err(E_FAIL.into())
                },
                || {
                    assert!(set_cancel_called.get());
                    if fallback_succeeds {
                        Ok(())
                    } else {
                        Err(E_ACCESSDENIED.into())
                    }
                },
            )
            .expect("unavailable reputation must cancel the download");
            if fallback_succeeds {
                assert_eq!(warning, Warning::ReputationRequired);
                assert!(canceled.is_ok());
            } else {
                assert_eq!(warning, Warning::CancellationFailed);
                assert_eq!(canceled.unwrap_err().code(), E_ACCESSDENIED);
            }
        }
    }

    #[test]
    fn download_admission_warning_only_operation_keeps_review_until_terminal() {
        let mode = ObservationMode::WarningOnly;
        let id = fresh_tab_id();
        let transfers = Transfers::new(id);
        let operation = transfers.admit(Some(())).unwrap();

        assert!(!mode.allows_controls());
        assert!(ObservationMode::Managed.allows_controls());
        for state in [
            Observation::InProgress,
            Observation::NeedsReview,
            Observation::WaitingForRuntime,
        ] {
            assert!(transfers.update(&operation, mode.close_observation(state)));
            assert_eq!(transfers.wait_disposition(), WaitDisposition::Review);
            assert!(active(id));
        }

        assert!(!transfers.update(&operation, mode.close_observation(Observation::Finished)));
        assert_eq!(transfers.wait_disposition(), WaitDisposition::Idle);
        assert!(!active(id));
    }

    #[test]
    fn distinguishes_malware_from_policy_and_failed_checks() {
        assert_eq!(
            security_warning(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS),
            Some(Warning::Malicious),
        );
        for (reason, warning) in [
            (
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY,
                Warning::PolicyBlocked,
            ),
            (
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED,
                Warning::SecurityCheckFailed,
            ),
            (
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CERTIFICATE_PROBLEM,
                Warning::CertificateProblem,
            ),
            (
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH,
                Warning::IntegrityFailure,
            ),
        ] {
            assert_eq!(security_warning(reason), Some(warning));
            assert!(Warning::Malicious.takes_precedence_over(warning));
            assert!(!warning.takes_precedence_over(Warning::Malicious));
        }
        for reason in [
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NONE,
        ] {
            assert_eq!(security_warning(reason), None);
        }
    }

    #[test]
    fn pauses_and_restarts_stay_protected_until_cancellation() {
        for reason in [
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NONE,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT,
        ] {
            assert!(!interruption_finished(reason, || Some(false)));
        }
        assert!(interruption_finished(
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED,
            || panic!("cancellation is final without CanResume"),
        ));
    }

    #[test]
    fn interrupted_download_needs_confirmed_non_resumable_state() {
        let reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED;
        assert!(!interruption_finished(reason, || Some(true)));
        assert!(!interruption_finished(reason, || None));
        assert!(interruption_finished(reason, || Some(false)));
    }

    #[test]
    fn destination_io_errors_are_eligible_for_native_recovery() {
        assert!(recoverable_interruption(
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED,
        ));
        assert!(recoverable_interruption(
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED,
        ));
        assert!(!recoverable_interruption(
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY,
        ));
    }

    #[test]
    fn navigation_rechecks_missed_completion_without_losing_other_transfers() {
        let id = fresh_tab_id();
        let transfers = Transfers::new(id);
        let first = transfers.admit(Some(Cell::new(false))).unwrap();
        let second = transfers.admit(Some(Cell::new(false))).unwrap();
        transfers.refresh(Cell::get);
        assert!(active(id));
        first.set(true);
        transfers.refresh(Cell::get);
        assert_eq!(Rc::strong_count(&first), 1);
        transfers.finish(&first); // Late duplicate notification.
        assert!(active(id));
        transfers.finish(&second);
        assert!(!active(id));
    }

    #[test]
    fn waiting_requires_known_progress_but_interruptions_still_protect_the_tab() {
        let id = fresh_tab_id();
        let transfers = Transfers::new(id);
        let interrupted = transfers.admit(Some(1)).unwrap();
        let other = transfers.admit(Some(2)).unwrap();
        assert_eq!(transfers.wait_disposition(), WaitDisposition::Review);

        transfers.update(&interrupted, Observation::WaitingForRuntime);
        transfers.update(&other, Observation::InProgress);
        assert_eq!(transfers.wait_disposition(), WaitDisposition::InProgress);

        transfers.update(&other, Observation::NeedsReview);
        assert_eq!(transfers.wait_disposition(), WaitDisposition::Review);
        assert!(active(id));

        transfers.update(&interrupted, Observation::Finished);
        transfers.update(&other, Observation::Finished);
        assert_eq!(transfers.wait_disposition(), WaitDisposition::Idle);
        assert!(!active(id));
    }

    #[test]
    fn overflow_retains_a_single_veto_until_controller_teardown() {
        let id = fresh_tab_id();
        let transfers = Transfers::new(id);
        for i in 0..MAX_OBSERVERS {
            assert!(transfers.admit(Some(i)).is_some());
        }
        let affected = [id];
        let reviewed = CloseReview::capture(&affected);
        for i in MAX_OBSERVERS..(MAX_OBSERVERS * 3) {
            assert!(transfers.admit(Some(i)).is_none());
        }
        assert!(!reviewed.permits_close());
        assert_eq!(transfers.operations.borrow().len(), MAX_OBSERVERS);
        transfers.refresh(|_| true);
        assert!(transfers.operations.borrow().is_empty());
        assert_eq!(transfers.wait_disposition(), WaitDisposition::Review);
        assert!(transfers.admit(Some(1)).is_some());
        assert_eq!(activity().tabs.get(&id).map(|tab| tab.holders), Some(1));
        drop(transfers);
        assert!(!active(id));
    }

    #[test]
    fn admission_keeps_the_tab_protected_until_the_new_transfer_is_tracked() {
        let id = fresh_tab_id();
        let transfers = Transfers::new(id);
        let previous = transfers.admit(Some(1)).unwrap();
        let admitted = {
            let admission = PendingDownload::begin(id);
            transfers.finish(&previous);
            assert!(active(id));
            transfers.track(admission, Some(2)).unwrap()
        };

        assert!(active(id));
        transfers.finish(&admitted);
        assert!(!active(id));
    }

    #[test]
    fn reentrant_finish_during_navigation_keeps_a_new_transfer_alive() {
        let id = fresh_tab_id();
        let transfers = Transfers::new(id);
        let old = transfers.admit(Some(1)).unwrap();
        transfers.refresh(|_| {
            transfers.finish(&old);
            assert!(transfers.admit(Some(2)).is_some());
            true
        });
        assert!(active(id));
        transfers.refresh(|n| *n == 2);
        assert!(!active(id));
    }

    #[test]
    fn closing_one_controller_does_not_clear_a_replacement_with_the_same_id() {
        let id = fresh_tab_id();
        let old = Transfers::<()>::new(id);
        old.admit(None);
        let replacement = Transfers::new(id);
        let operation = replacement.admit(Some(())).unwrap();
        drop(old);
        assert!(active(id));
        replacement.finish(&operation);
        assert!(!active(id));
    }

    #[test]
    fn a_second_download_requires_fresh_close_consent_from_admission_onward() {
        let id = fresh_tab_id();
        let affected = [id];
        let transfers = Transfers::new(id);
        let first = transfers.admit(Some(1)).unwrap();
        let reviewed = CloseReview::capture(&affected);
        assert!(reviewed.has_pending());
        assert!(reviewed.permits_close());

        let admission = PendingDownload::begin(id);
        assert!(!reviewed.permits_close());
        transfers.finish(&first);
        assert!(!reviewed.permits_close());
        let second = transfers.track(admission, Some(2)).unwrap();
        assert!(!reviewed.permits_close());
        assert!(CloseReview::capture(&affected).permits_close());

        transfers.finish(&second);
        assert!(reviewed.permits_close());
    }

    #[test]
    fn close_consent_is_scoped_and_does_not_follow_a_reused_tab_id() {
        let id = fresh_tab_id();
        let affected = [id];
        let original = Transfers::<()>::new(id);
        original.admit(None);
        let reviewed = CloseReview::capture(&affected);

        let unrelated = PendingDownload::begin(fresh_tab_id());
        assert!(reviewed.permits_close());
        drop(original);
        assert!(reviewed.permits_close());
        let idle = CloseReview::capture(&affected);
        assert!(!idle.has_pending());

        let replacement = Transfers::<()>::new(id);
        replacement.admit(None);
        assert!(!idle.permits_close());
        assert!(!reviewed.permits_close());
        drop(replacement);
        assert!(idle.permits_close());
        drop(unrelated);
    }
}
