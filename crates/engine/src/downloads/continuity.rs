use super::*;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Weak;
use webview2_com::CoTaskMemPWSTR;
use windows::core::PWSTR;

thread_local! {
    static CONTROLLERS: RefCell<BTreeMap<usize, Weak<Transfers<Observer>>>> =
        const { RefCell::new(BTreeMap::new()) };
}

pub(super) struct Registration {
    key: usize,
    owner: Rc<Transfers<Observer>>,
    navigation_registered: Cell<bool>,
}

impl Registration {
    pub(super) fn new(key: usize, id: u64) -> Self {
        let owner = Rc::new(Transfers::new(id));
        CONTROLLERS.with(|controllers| {
            controllers.borrow_mut().insert(key, Rc::downgrade(&owner));
        });
        Self {
            key,
            owner,
            navigation_registered: Cell::new(false),
        }
    }

    pub(super) fn transfers(&self) -> &Rc<Transfers<Observer>> {
        &self.owner
    }

    pub(super) fn watch_navigation(&self, core: &ICoreWebView2) {
        if self.navigation_registered.replace(true) {
            return;
        }
        // Refresh after navigation if a state callback raced or was lost.
        let owner = Rc::downgrade(&self.owner);
        let navigation = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
            if let Some(owner) = owner.upgrade() {
                owner.refresh_states();
            }
            Ok(())
        }));
        let mut token = 0;
        if unsafe { core.add_NavigationCompleted(&navigation, &mut token) }.is_err() {
            self.navigation_registered.set(false);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = CONTROLLERS.try_with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            if let Entry::Occupied(entry) = controllers.entry(self.key) {
                if entry.get().as_ptr() == Rc::as_ptr(&self.owner) {
                    entry.remove();
                }
            }
        });
    }
}

pub(super) fn transfer_owner(core: &ICoreWebView2) -> Option<Rc<Transfers<Observer>>> {
    CONTROLLERS.with(|controllers| {
        controllers
            .borrow()
            .get(&(core.as_raw() as usize))?
            .upgrade()
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Pause,
    ResumePaused,
    ResumeInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON),
    ReviewInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON),
}

const STALE: &str = "This download has changed. Refresh Downloads to see the available actions.";

/// One user-selectable action on a runtime-owned download. Holding a choice
/// while a native dialog is open does not keep the operation or its view alive.
pub struct Control {
    transfer: Weak<Observer>,
    command: Command,
    path: PathBuf,
    progress: Option<Progress>,
}

impl Control {
    pub fn label(&self) -> String {
        let (action, detail) = match self.command {
            Command::Pause => ("Pause", None),
            Command::ResumePaused => ("Resume paused", None),
            Command::ResumeInterrupted(reason) => ("Resume interrupted", Some(reason)),
            Command::ReviewInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED) => {
                ("Review paused", None)
            }
            Command::ReviewInterrupted(reason) => ("Review interrupted", Some(reason)),
        };
        self.describe(action, detail.map(interruption_detail))
    }

    pub fn cancel_label(&self) -> String {
        self.describe("Cancel", None)
    }

    pub fn cancel_confirmation(&self) -> String {
        format!(
            "Cancel this download and let WebView2 clean up its unfinished data?\r\n\r\n{}",
            self.display_path(),
        )
    }

    fn display_path(&self) -> String {
        display_text(&self.path.to_string_lossy())
    }

    fn describe(&self, action: &str, detail: Option<&str>) -> String {
        let path = self.display_path();
        let file = self
            .path
            .file_name()
            .map(|name| display_text(&name.to_string_lossy()))
            .filter(|name| !name.is_empty());
        // The picker truncates long rows. Keep the file name before progress
        // and the Windows destination so the action is easy to identify.
        let mut label = format!("{action}  ·  {}", file.as_deref().unwrap_or(&path));
        if let Some(detail) = detail {
            label.push_str("  ·  ");
            label.push_str(detail);
        }
        if let Some(progress) = self.progress {
            label.push_str("  ·  ");
            label.push_str(&progress.label());
        }
        if file.is_some() {
            label.push_str("  ·  ");
            label.push_str(&path);
        }
        label
    }

    pub fn resume_confirmation(&self) -> Option<String> {
        let message = match self.command {
            Command::ResumeInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE) => {
                "Free space on the destination drive first. WebView2 may transfer some or all of the file again. Resume this download?"
            }
            Command::ResumeInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED) => {
                "Restore write access to the destination folder first. WebView2 may transfer some or all of the file again. Resume this download?"
            }
            Command::ResumeInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE) => {
                "The server did not accept resuming from the previous position. WebView2 may start the transfer over. Resume this download?"
            }
            Command::ResumeInterrupted(COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED) => {
                "Check that the destination folder is available. WebView2 may transfer some or all of the file again. Resume this download?"
            }
            Command::ResumePaused | Command::ResumeInterrupted(_) => {
                "WebView2 may transfer some or all of the file again. Resume this download?"
            }
            _ => return None,
        };
        Some(format!("{message}\r\n\r\n{}", self.display_path()))
    }

    pub fn apply(&self, core: &ICoreWebView2) -> std::result::Result<(), &'static str> {
        let owner = transfer_owner(core).ok_or(STALE)?;
        let transfer = self.current(&owner)?;
        if !self.matches_command(&transfer) {
            return Err(STALE);
        }
        if let Command::ReviewInterrupted(reason) = self.command {
            return Err(match reason {
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE =>
                    "Free space on the destination drive, then refresh Downloads to check whether WebView2 can resume.",
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED =>
                    "Restore write access to the destination folder, then refresh Downloads to check whether WebView2 can resume.",
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED =>
                    "Check that the destination folder is available, then refresh Downloads to check whether WebView2 can resume.",
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH =>
                    "The partial file failed WebView2's integrity check. WebView2 may restart the transfer. Refresh Downloads to check its status.",
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED
                | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT
                | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED =>
                    "Check your internet connection, then refresh Downloads to see if the transfer can resume.",
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN
                | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FAILED =>
                    "The server could not complete the transfer. Refresh Downloads later to see if it can resume.",
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE =>
                    "The server did not accept resuming from the previous position. Refresh Downloads to see whether WebView2 can restart the transfer.",
                _ => "WebView2 cannot resume this download right now. Refresh Downloads to check again.",
            });
        }
        if self.command != Command::Pause {
            if !crate::reputation_checks_required(core).unwrap_or(false) {
                return Err("WebView2 could not confirm the reputation check setting.");
            }
            if !self.matches_command(&transfer) || !self.matches_path(&transfer) {
                return Err(STALE);
            }
            ensure_destination_available(&self.path)?;
        }
        // The validation calls can dispatch WebView2 callbacks that finish
        // the operation or retire its registration.
        ensure_tracked(core, &owner, &transfer)?;
        let (result, failure) = if self.command == Command::Pause {
            (
                unsafe { transfer.download.Pause() },
                "WebView2 could not pause this download. Refresh Downloads to check its status.",
            )
        } else {
            (
                unsafe { transfer.download.Resume() },
                "WebView2 could not resume this download. Refresh Downloads to check its status.",
            )
        };
        owner.check(&transfer);
        result.map_err(|_| failure)
    }

    pub fn cancel(&self, core: &ICoreWebView2) -> std::result::Result<(), &'static str> {
        let owner = transfer_owner(core).ok_or(STALE)?;
        let transfer = self.current(&owner)?;
        // Availability can change during confirmation. The same operation can
        // still be canceled as long as it remains manageable in Downloads.
        if command(&transfer.download).ok().flatten().is_none() {
            return Err(STALE);
        }
        ensure_tracked(core, &owner, &transfer)?;
        // The runtime owns partial files and their cleanup.
        let result = unsafe { transfer.download.Cancel() };
        owner.check(&transfer);
        result.map_err(|_| "WebView2 could not cancel this download.")
    }

    fn current(
        &self,
        owner: &Transfers<Observer>,
    ) -> std::result::Result<Rc<Observer>, &'static str> {
        let transfer = self.transfer.upgrade().ok_or(STALE)?;
        if !tracks(owner, &transfer)
            || !transfer.mode.allows_controls()
            || !self.matches_path(&transfer)
        {
            return Err(STALE);
        }
        Ok(transfer)
    }

    fn matches_path(&self, transfer: &Observer) -> bool {
        result_path(&transfer.download).as_ref() == Some(&self.path)
    }

    fn matches_command(&self, transfer: &Observer) -> bool {
        command(&transfer.download).ok().flatten() == Some(self.command)
    }
}

fn tracks(owner: &Transfers<Observer>, transfer: &Rc<Observer>) -> bool {
    owner
        .operations
        .borrow()
        .iter()
        .any(|(entry, _)| Rc::ptr_eq(entry, transfer))
}

fn ensure_tracked(
    core: &ICoreWebView2,
    owner: &Rc<Transfers<Observer>>,
    transfer: &Rc<Observer>,
) -> std::result::Result<(), &'static str> {
    let same_controller = transfer_owner(core).is_some_and(|current| Rc::ptr_eq(&current, owner));
    if same_controller && tracks(owner, transfer) {
        Ok(())
    } else {
        Err(STALE)
    }
}

fn display_text(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

fn interruption_detail(reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON) -> &'static str {
    match reason {
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE => "Destination drive out of space",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED => "Destination access denied",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TRANSIENT_ERROR => "Could not save the file",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH => "File integrity check failed",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT
        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CONTENT_LENGTH_MISMATCH => {
            "Incomplete response"
        }
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED => "Network disconnected",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT => "Network timed out",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED => "Network error",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN => "Server unavailable",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FAILED => "Server error",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE => {
            "Server rejected partial transfer"
        }
        _ => "Download interrupted",
    }
}

/// Inspect only transfers belonging to this live UI-apartment controller.
pub fn controls(core: &ICoreWebView2, limit: usize) -> Vec<Control> {
    let Some(owner) = transfer_owner(core) else {
        return Vec::new();
    };
    let mut snapshot = owner.operations.borrow().clone();
    snapshot.retain(|(entry, _)| owner.check(entry));
    snapshot
        .iter()
        .filter(|(entry, _)| entry.mode.allows_controls())
        .filter_map(|(entry, _)| {
            Some(Control {
                transfer: Rc::downgrade(entry),
                command: command(&entry.download).ok().flatten()?,
                path: result_path(&entry.download)?,
                progress: Progress::read(&entry.download),
            })
        })
        .take(limit)
        .collect()
}

pub fn refresh(core: &ICoreWebView2) {
    if let Some(owner) = transfer_owner(core) {
        owner.refresh_states();
    }
}

/// Read the last observed state without calling WebView2 from the wait dialog.
pub fn wait_disposition(core: &ICoreWebView2) -> WaitDisposition {
    transfer_owner(core).map_or(WaitDisposition::Idle, |owner| owner.wait_disposition())
}

#[derive(Clone, Copy)]
struct Progress {
    received: u64,
    total: Option<u64>,
}

impl Progress {
    fn read(download: &ICoreWebView2DownloadOperation) -> Option<Self> {
        let mut received = 0;
        unsafe { download.BytesReceived(&mut received).ok()? };
        let received = u64::try_from(received).ok()?;
        let mut total = 0;
        let total = unsafe { download.TotalBytesToReceive(&mut total).ok() }
            .and_then(|()| u64::try_from(total).ok())
            .filter(|&total| total > 0 && total >= received);
        Some(Self { received, total })
    }

    fn label(self) -> String {
        let received = size_label(self.received);
        if let Some(total) = self.total {
            let percent = (u128::from(self.received) * 100) / u128::from(total);
            format!("{received} of {} ({percent}%)", size_label(total))
        } else {
            format!("{received} received")
        }
    }
}

fn size_label(bytes: u64) -> String {
    for (scale, unit) in [
        (1 << 60, "EiB"),
        (1 << 50, "PiB"),
        (1 << 40, "TiB"),
        (1 << 30, "GiB"),
        (1 << 20, "MiB"),
        (1 << 10, "KiB"),
    ] {
        if bytes >= scale {
            let whole = bytes / scale;
            let fraction = (bytes % scale) * 10 / scale;
            return format!("{whole}.{fraction} {unit}");
        }
    }
    format!("{bytes} B")
}

fn command(download: &ICoreWebView2DownloadOperation) -> Result<Option<Command>> {
    let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
    unsafe { download.State(&mut state)? };
    match state {
        COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS => Ok(Some(Command::Pause)),
        COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED => {
            let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
            unsafe { download.InterruptReason(&mut reason)? };
            Ok(interrupted_command(reason, || {
                let mut can_resume = BOOL::default();
                unsafe { download.CanResume(&mut can_resume) }.is_ok() && can_resume.as_bool()
            }))
        }
        _ => Ok(None),
    }
}

fn interrupted_command(
    reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
    can_resume: impl FnOnce() -> bool,
) -> Option<Command> {
    if reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH {
        // The runtime may restart after discarding the partial file. Allow
        // review and cancellation during that transition, never a host retry.
        return Some(Command::ReviewInterrupted(reason));
    }
    let paused = reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED;
    if !paused && !recoverable_interruption(reason) {
        return None;
    }
    Some(if !can_resume() {
        Command::ReviewInterrupted(reason)
    } else if paused {
        Command::ResumePaused
    } else {
        Command::ResumeInterrupted(reason)
    })
}

pub(super) fn result_path(download: &ICoreWebView2DownloadOperation) -> Option<PathBuf> {
    let mut raw = PWSTR::null();
    let result = unsafe { download.ResultFilePath(&mut raw) };
    let owned = CoTaskMemPWSTR::from(raw);
    result.ok()?;
    let borrowed = owned.as_ref();
    let text = borrowed.as_pcwstr();
    if text.is_null() {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(unsafe { text.as_wide() }));
    (path.is_absolute() && path.file_name().is_some()).then_some(path)
}

fn ensure_destination_available(path: &Path) -> std::result::Result<(), &'static str> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if path.parent().is_some_and(|parent| {
                std::fs::metadata(parent).is_ok_and(|metadata| metadata.is_dir())
            }) {
                Ok(())
            } else {
                Err("The download folder is unavailable. Review the download in the WebView2 panel.")
            }
        }
        Ok(_) => Err("A file already occupies this download destination. Review the download in the WebView2 panel."),
        Err(_) => Err("Astra could not check this download destination. Review the download in the WebView2 panel."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_save_error_requires_native_resume_availability() {
        let reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED;
        assert!(interrupted_command(reason, || false) == Some(Command::ReviewInterrupted(reason)));
        assert!(interrupted_command(reason, || true) == Some(Command::ResumeInterrupted(reason)));
    }

    #[test]
    fn automatic_integrity_recovery_can_be_reviewed_without_enabling_host_retry() {
        let reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH;
        assert!(
            interrupted_command(reason, || panic!("the runtime owns the restart"))
                == Some(Command::ReviewInterrupted(reason))
        );
        for reason in [
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CERTIFICATE_PROBLEM,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_SHUTDOWN,
        ] {
            assert!(
                interrupted_command(reason, || panic!("this interruption cannot be retried"))
                    .is_none()
            );
        }
    }

    #[test]
    fn access_denied_resume_confirmation_identifies_the_destination() {
        let control = Control {
            transfer: Weak::new(),
            command: Command::ResumeInterrupted(
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED,
            ),
            path: PathBuf::from(r"C:\Downloads\report.pdf"),
            progress: None,
        };
        let prompt = control.resume_confirmation().unwrap();
        assert!(prompt.contains("Restore write access"));
        assert!(prompt.contains("transfer some or all of the file again"));
        assert!(prompt.ends_with(r"C:\Downloads\report.pdf"));

        let review = Control {
            command: Command::ReviewInterrupted(
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED,
            ),
            ..control
        };
        assert!(review
            .label()
            .starts_with("Review interrupted  ·  report.pdf  ·  Destination access denied"));
        assert!(review.resume_confirmation().is_none());
    }
}
