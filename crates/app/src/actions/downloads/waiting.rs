//! Optional foreground wait. WebView2 owns the transfer and its destination.
//! The modal loop services COM events and Cancel only stops waiting.
use engine::downloads::WaitDisposition;
use std::{cell::Cell, mem::size_of, ptr::null_mut};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        UI::{
            Controls::{
                TaskDialogIndirect, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_POSITION_RELATIVE_TO_WINDOW,
                TDM_CLICK_BUTTON, TDN_TIMER,
            },
            WindowsAndMessaging::{SendMessageW, IDCANCEL},
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Cancelled,
    Idle,
    Review,
}

struct Wait<'a> {
    disposition: &'a dyn Fn() -> WaitDisposition,
    outcome: Cell<Outcome>,
}

impl Wait<'_> {
    fn check(&self) -> bool {
        if self.outcome.get() != Outcome::Cancelled {
            return false;
        }
        self.outcome.set(match (self.disposition)() {
            WaitDisposition::InProgress => return false,
            WaitDisposition::Idle => Outcome::Idle,
            WaitDisposition::Review => Outcome::Review,
        });
        true
    }
}

pub(super) fn wait(
    owner: HWND,
    disposition: &dyn Fn() -> WaitDisposition,
) -> Result<Outcome, String> {
    let state = Wait {
        disposition,
        outcome: Cell::new(Outcome::Cancelled),
    };
    if state.check() {
        return Ok(state.outcome.get());
    }
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Astra downloads"),
        pszMainInstruction: w!("Waiting for downloads"),
        pszContent: w!("Astra will wait while these pages have downloads in progress. Cancel stops waiting and keeps the pages open."),
        pfCallback: Some(on_timer),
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
    Ok(state.outcome.get())
}

unsafe extern "system" fn on_timer(
    hwnd: HWND,
    message: u32,
    _: usize,
    _: isize,
    data: isize,
) -> i32 {
    if message == TDN_TIMER as u32 {
        // SAFETY: This is our own stable callback data, never a message pointer.
        let state = unsafe { &*(data as *const Wait<'_>) };
        // The status comes from WebView2 events. The callback reads cached
        // state only. The caller refreshes native state before closing.
        if state.check() {
            unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as usize, 0) };
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_waiting_once_when_downloads_finish() {
        let disposition = Cell::new(WaitDisposition::InProgress);
        let state = Wait {
            disposition: &|| disposition.get(),
            outcome: Cell::new(Outcome::Cancelled),
        };
        assert!(!state.check());
        assert_eq!(state.outcome.get(), Outcome::Cancelled);
        disposition.set(WaitDisposition::Idle);
        assert!(state.check());
        assert_eq!(state.outcome.get(), Outcome::Idle);
        assert!(!state.check());
    }

    #[test]
    fn interruption_leaves_the_pages_open_for_review() {
        let disposition = Cell::new(WaitDisposition::InProgress);
        let state = Wait {
            disposition: &|| disposition.get(),
            outcome: Cell::new(Outcome::Cancelled),
        };
        assert!(!state.check());
        disposition.set(WaitDisposition::Review);
        assert!(state.check());
        assert_eq!(state.outcome.get(), Outcome::Review);
        disposition.set(WaitDisposition::Idle);
        assert!(!state.check());
        assert_eq!(state.outcome.get(), Outcome::Review);
    }
}
