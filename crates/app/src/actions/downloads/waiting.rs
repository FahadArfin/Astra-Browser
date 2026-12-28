//! Optional foreground wait. WebView2 owns the transfer and its destination.
//! The modal loop services COM events and Cancel only stops waiting.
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

struct Wait<'a> {
    tabs: &'a [u64],
    idle: Cell<bool>,
}

impl Wait<'_> {
    fn check(&self, active: impl Fn(u64) -> bool) -> bool {
        if self.idle.get() || self.tabs.iter().copied().any(active) {
            return false;
        }
        self.idle.set(true);
        true
    }
}

pub(super) fn wait(owner: HWND, tabs: &[u64]) -> Result<bool, String> {
    let state = Wait {
        tabs,
        idle: Cell::new(false),
    };
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Astra downloads"),
        pszMainInstruction: w!("Waiting for downloads"),
        pszContent: w!("Keep Astra open while these pages download files. Cancel stops waiting and keeps the pages open. Use Downloads to resume a paused transfer."),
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
    Ok(state.idle.get())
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
        // Observer counts are maintained by WebView2 events. Do not re-enter
        // controller APIs from the dialog callback. The caller refreshes them.
        if state.check(engine::downloads::active) {
            unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as usize, 0) };
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_every_affected_tab_and_signals_once() {
        let state = Wait {
            tabs: &[13, 25, 64],
            idle: Cell::new(false),
        };
        assert!(!state.check(|id| id == 13));
        assert!(!state.check(|id| id == 64));
        assert!(!state.idle.get());
        assert!(state.check(|id| id == 2));
        assert!(state.idle.get());
        assert!(!state.check(|_| false));
    }
}
