mod continuity;

pub use continuity::{controls, refresh, wait_disposition, Control};

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    DownloadStartingEventHandler, NavigationCompletedEventHandler, StateChangedEventHandler,
};
use windows::core::{Interface, Result, BOOL};

// Count controllers separately in case a replacement WebView reuses a tab ID.
// The tree releases storage as tabs leave, even after a large burst of downloads.
static ACTIVE: LazyLock<Mutex<BTreeMap<u64, usize>>> = LazyLock::new(Mutex::default);

fn active_counts() -> MutexGuard<'static, BTreeMap<u64, usize>> {
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn active(id: u64) -> bool {
    active_counts().contains_key(&id)
}

pub fn any_active() -> bool {
    !active_counts().is_empty()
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
            Self::Malicious => "WebView2 flagged a malicious file. Do not open it.",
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

pub fn install(core: &ICoreWebView2, id: u64, send: crate::SendEvent) -> Result<()> {
    let key = core.as_raw() as usize;
    let registration = OnceCell::new();
    let core = core.cast::<ICoreWebView2_4>()?;
    let handler = DownloadStartingEventHandler::create(Box::new(move |sender, args| {
        // Most tabs never start a download. Allocate their observer registry
        // and register the navigation fallback only when tracking is needed.
        let get_registration =
            || registration.get_or_init(|| continuity::Registration::new(key, id));
        let Some(args) = args else {
            let _ = get_registration().transfers().track(None);
            send(crate::Event::DownloadWarning(
                id,
                Warning::ControlsUnavailable,
            ));
            return Err(windows::Win32::Foundation::E_POINTER.into());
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
            .is_some_and(|core| crate::reputation_checks_required(core).unwrap_or(false));
        if !required {
            let cancel = unsafe {
                args.SetCancel(true)
                    .or_else(|_| args.DownloadOperation()?.Cancel())
            };
            let warning = if cancel.is_err() {
                let _ = get_registration().transfers().track(None);
                Warning::CancellationFailed
            } else {
                Warning::ReputationRequired
            };
            send(crate::Event::DownloadWarning(id, warning));
            return cancel;
        }
        let registration = get_registration();
        let transfers = registration.transfers();
        let download = unsafe { args.DownloadOperation().ok() };
        let observer = download.map(|download| {
            transfers.refresh_at_capacity();
            Observer::new(download, id, send.clone())
        });
        if let Some(operation) = transfers.track(observer) {
            transfers.observe(&operation);
            if let Some(sender) = sender.as_ref() {
                registration.watch_navigation(sender);
            }
        }

        // WebView2 handles the destination, reputation checks, and progress UI.
        Ok(())
    }));
    let mut token = 0;
    unsafe { core.add_DownloadStarting(&handler, &mut token) }
}

struct PendingDownload {
    tab_id: u64,
}

impl PendingDownload {
    fn new(tab_id: u64) -> Self {
        *active_counts().entry(tab_id).or_default() += 1;
        Self { tab_id }
    }
}

impl Drop for PendingDownload {
    fn drop(&mut self) {
        if let Entry::Occupied(mut entry) = active_counts().entry(self.tab_id) {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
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

    fn track(&self, operation: Option<T>) -> Option<Rc<T>> {
        self.veto
            .borrow_mut()
            .get_or_insert_with(|| PendingDownload::new(self.id));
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

struct Observer {
    download: ICoreWebView2DownloadOperation,
    token: Cell<Option<i64>>,
    id: u64,
    send: crate::SendEvent,
    warning: Cell<Option<COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON>>,
}

impl Observer {
    fn new(download: ICoreWebView2DownloadOperation, id: u64, send: crate::SendEvent) -> Self {
        Self {
            download,
            token: Cell::new(None),
            id,
            send,
            warning: Cell::new(None),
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
        // Keep the new transfer protected during reentrant native callbacks.
        let _admission = PendingDownload::new(self.id);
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
        self.update(
            observer,
            observer.read_state().unwrap_or(Observation::NeedsReview),
        )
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
                COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS if self.token.get().is_some() => {
                    Observation::InProgress
                }
                COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => Observation::Finished,
                _ => Observation::NeedsReview,
            });
        }
        let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
        unsafe { self.download.InterruptReason(&mut reason)? };
        if self.warning.replace(Some(reason)) != Some(reason) {
            if let Some(warning) = security_warning(reason) {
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
        let id = u64::MAX;
        let transfers = Transfers::new(id);
        let first = transfers.track(Some(Cell::new(false))).unwrap();
        let second = transfers.track(Some(Cell::new(false))).unwrap();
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
        let id = u64::MAX - 4;
        let transfers = Transfers::new(id);
        let interrupted = transfers.track(Some(1)).unwrap();
        let other = transfers.track(Some(2)).unwrap();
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
        let id = u64::MAX - 1;
        let transfers = Transfers::new(id);
        for i in 0..(MAX_OBSERVERS * 3) {
            assert_eq!(transfers.track(Some(i)).is_some(), i < MAX_OBSERVERS);
        }
        assert_eq!(transfers.operations.borrow().len(), MAX_OBSERVERS);
        transfers.refresh(|_| true);
        assert!(transfers.operations.borrow().is_empty());
        assert_eq!(transfers.wait_disposition(), WaitDisposition::Review);
        assert!(transfers.track(Some(1)).is_some());
        assert_eq!(active_counts().get(&id), Some(&1));
        drop(transfers);
        assert!(!active(id));
    }

    #[test]
    fn reentrant_finish_during_navigation_keeps_a_new_transfer_alive() {
        let id = u64::MAX - 3;
        let transfers = Transfers::new(id);
        let old = transfers.track(Some(1)).unwrap();
        transfers.refresh(|_| {
            transfers.finish(&old);
            assert!(transfers.track(Some(2)).is_some());
            true
        });
        assert!(active(id));
        transfers.refresh(|n| *n == 2);
        assert!(!active(id));
    }

    #[test]
    fn closing_one_controller_does_not_clear_a_replacement_with_the_same_id() {
        let id = u64::MAX - 2;
        let old = Transfers::<()>::new(id);
        old.track(None);
        let replacement = Transfers::new(id);
        let operation = replacement.track(Some(())).unwrap();
        drop(old);
        assert!(active(id));
        replacement.finish(&operation);
        assert!(!active(id));
    }
}
