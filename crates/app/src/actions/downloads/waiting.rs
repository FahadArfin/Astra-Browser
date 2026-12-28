//! Optional foreground wait. WebView2 owns the transfer and its destination.
//! The modal loop services COM events and Cancel only stops waiting.
use engine::downloads::WaitDisposition;
use std::time::{Duration, Instant};
use std::{cell::Cell, mem::size_of, ptr::null_mut};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        UI::{
            Controls::{
                TaskDialogIndirect, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_POSITION_RELATIVE_TO_WINDOW,
                TDM_CLICK_BUTTON, TDN_BUTTON_CLICKED, TDN_DESTROYED, TDN_TIMER,
            },
            WindowsAndMessaging::{SendMessageW, IDCANCEL},
        },
    },
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Cancelled,
    Idle,
    Review,
}

struct Wait<'a> {
    disposition: &'a dyn Fn() -> WaitDisposition,
    refresh: &'a dyn Fn(),
    next_refresh: Cell<Option<Instant>>,
    outcome: Cell<Option<Outcome>>,
}

impl Wait<'_> {
    fn check(&self, now: Instant) -> bool {
        let Some(next_refresh) = self.next_refresh.get() else {
            return false;
        };
        if self.outcome.get().is_some() {
            return false;
        }
        let mut disposition = (self.disposition)();
        if disposition == WaitDisposition::InProgress && now >= next_refresh {
            // State events normally settle the wait. Query the live transfers
            // periodically when registration or delivery failed. A native call
            // can dispatch messages, so skip nested ticks during this refresh.
            self.next_refresh.set(None);
            (self.refresh)();
            self.next_refresh.set(Some(now + REFRESH_INTERVAL));
            if self.outcome.get().is_some() {
                return false;
            }
            disposition = (self.disposition)();
        }
        self.outcome.set(Some(match disposition {
            WaitDisposition::InProgress => return false,
            WaitDisposition::Idle => Outcome::Idle,
            WaitDisposition::Review => Outcome::Review,
        }));
        true
    }

    fn cancel(&self) {
        if self.outcome.get().is_none() {
            self.outcome.set(Some(Outcome::Cancelled));
        }
    }
}

pub(super) fn wait(
    owner: HWND,
    disposition: &dyn Fn() -> WaitDisposition,
    refresh: &dyn Fn(),
) -> Result<Outcome, String> {
    let now = Instant::now();
    let state = Wait {
        disposition,
        refresh,
        next_refresh: Cell::new(Some(now + REFRESH_INTERVAL)),
        outcome: Cell::new(None),
    };
    if state.check(now) {
        return Ok(state.outcome.get().unwrap_or(Outcome::Cancelled));
    }
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Astra downloads"),
        pszMainInstruction: w!("Waiting for downloads"),
        pszContent: w!("Astra will wait while these pages have downloads in progress. Cancel stops waiting and keeps the pages open."),
        pfCallback: Some(on_dialog),
        lpCallbackData: (&raw const state) as isize,
        ..TASKDIALOGCONFIG::default()
    };
    // SAFETY: The modal call returns after all callbacks, with state still alive.
    let status = unsafe { TaskDialogIndirect(&config, null_mut(), null_mut(), null_mut()) };
    if status < 0 {
        return Err(
            "Astra could not open the download wait dialog. The pages are still open.".into(),
        );
    }
    Ok(state.outcome.get().unwrap_or(Outcome::Cancelled))
}

unsafe extern "system" fn on_dialog(
    hwnd: HWND,
    message: u32,
    param: usize,
    _: isize,
    data: isize,
) -> i32 {
    // SAFETY: This is our own stable callback data, never a message pointer.
    let state = unsafe { &*(data as *const Wait<'_>) };
    if message == TDN_DESTROYED as u32
        || (message == TDN_BUTTON_CLICKED as u32 && param == IDCANCEL as usize)
    {
        state.cancel();
    }
    if message == TDN_TIMER as u32 && state.check(Instant::now()) {
        unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as usize, 0) };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_waiting_once_when_downloads_finish() {
        let disposition = Cell::new(WaitDisposition::InProgress);
        let now = Instant::now();
        let state = Wait {
            disposition: &|| disposition.get(),
            refresh: &|| panic!("an observed completion does not require a native refresh"),
            next_refresh: Cell::new(Some(now + REFRESH_INTERVAL)),
            outcome: Cell::new(None),
        };
        assert!(!state.check(now));
        assert_eq!(state.outcome.get(), None);
        disposition.set(WaitDisposition::Idle);
        assert!(state.check(now + REFRESH_INTERVAL));
        state.cancel(); // The programmatic click leaves the completed outcome intact.
        assert_eq!(state.outcome.get(), Some(Outcome::Idle));
        assert!(!state.check(now));
    }

    #[test]
    fn interruption_leaves_the_pages_open_for_review() {
        let disposition = Cell::new(WaitDisposition::InProgress);
        let now = Instant::now();
        let state = Wait {
            disposition: &|| disposition.get(),
            refresh: &|| panic!("an observed interruption does not require a native refresh"),
            next_refresh: Cell::new(Some(now + REFRESH_INTERVAL)),
            outcome: Cell::new(None),
        };
        assert!(!state.check(now));
        disposition.set(WaitDisposition::Review);
        assert!(state.check(now + REFRESH_INTERVAL));
        assert_eq!(state.outcome.get(), Some(Outcome::Review));
        disposition.set(WaitDisposition::Idle);
        assert!(!state.check(now));
        assert_eq!(state.outcome.get(), Some(Outcome::Review));
    }

    #[test]
    fn bounded_refresh_resolves_completion_without_a_state_event() {
        let disposition = Cell::new(WaitDisposition::InProgress);
        let refreshes = Cell::new(0);
        let now = Instant::now();
        let state = Wait {
            disposition: &|| disposition.get(),
            refresh: &|| {
                refreshes.set(refreshes.get() + 1);
                if refreshes.get() == 2 {
                    disposition.set(WaitDisposition::Idle);
                }
            },
            next_refresh: Cell::new(Some(now + REFRESH_INTERVAL)),
            outcome: Cell::new(None),
        };
        assert!(!state.check(now));
        assert_eq!(refreshes.get(), 0);
        assert!(!state.check(now + REFRESH_INTERVAL));
        assert!(!state.check(now + REFRESH_INTERVAL));
        assert_eq!(refreshes.get(), 1);
        assert!(state.check(now + REFRESH_INTERVAL * 2));
        assert_eq!(refreshes.get(), 2);
        assert_eq!(state.outcome.get(), Some(Outcome::Idle));
    }

    #[test]
    fn cancel_inside_refresh_wins_over_completion_and_nested_ticks() {
        let now = Instant::now();
        let disposition = Cell::new(WaitDisposition::InProgress);
        let slot = Cell::new(None::<&Wait<'_>>);
        let refresh = || {
            let state = slot.get().expect("wait state was installed");
            disposition.set(WaitDisposition::Idle);
            assert!(!state.check(now + REFRESH_INTERVAL));
            assert_eq!(state.outcome.get(), None);
            state.cancel();
        };
        let state = Wait {
            disposition: &|| disposition.get(),
            refresh: &refresh,
            next_refresh: Cell::new(Some(now)),
            outcome: Cell::new(None),
        };
        slot.set(Some(&state));
        assert!(!state.check(now));
        assert_eq!(state.outcome.get(), Some(Outcome::Cancelled));
    }

    #[test]
    fn cancellation_stops_a_later_refresh_and_completion() {
        let now = Instant::now();
        let state = Wait {
            disposition: &|| WaitDisposition::Idle,
            refresh: &|| panic!("cancellation stops native refresh"),
            next_refresh: Cell::new(Some(now)),
            outcome: Cell::new(None),
        };
        state.cancel();
        assert!(!state.check(now));
        assert_eq!(state.outcome.get(), Some(Outcome::Cancelled));
    }
}
