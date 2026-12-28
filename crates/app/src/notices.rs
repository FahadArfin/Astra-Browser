//! Keep at most one live banner. A click can only focus the exact original
//! document. It cannot open a URL supplied by a notification.
use super::{notify, queue, App, Msg};
use engine::downloads::Warning;
use engine::notification::{Notice, PermissionRequest};
use engine::security::NavigationBlock;
use model::navigation;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::IsWindowEnabled,
    UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, IsWindow, PostMessageW, SetForegroundWindow, WM_CLOSE,
    },
};

pub(super) struct Banner {
    serial: u64,
    tab: u64,
    owner: HWND,
    hwnd: HWND,
    epoch: u64,
    notice: Notice,
}

impl App {
    pub(super) fn notification_permission(&self, id: u64, request: PermissionRequest) {
        if self.profile.private || self.closing.is_some() || !request.is_current() {
            return;
        }
        let session = &self.state.session;
        let Some(wid) = session.window_for_tab(id) else {
            return;
        };
        let (Some(window), Some(live), Some(frame)) = (
            session.window(wid),
            self.live.get(&id),
            self.frames.get(&wid),
        ) else {
            return;
        };
        let owner = frame.hwnd;
        if (window.active != id && window.split != Some(id))
            || live.origin != request.origin()
            || live.parent != owner
            || frame.fullscreen
            || unsafe { GetForegroundWindow() != owner || IsWindowEnabled(owner) == 0 }
        {
            return;
        }
        if let Some(allow) = notification_choice(owner, request.origin()) {
            request.decide(&live.view.core, allow);
        }
    }

    pub(super) fn download_warning(&self, id: u64, warning: Warning) {
        let Some(live) = self.live.get(&id) else {
            return;
        };
        if self.closing.is_none() && notify::download_warning(live.parent, warning) {
            if let Some(site) = self.banner.as_ref().filter(|b| b.owner == live.parent) {
                self.dismiss_notice(site.serial);
            }
        }
    }

    pub(super) fn navigation_block(&self, id: u64, reason: NavigationBlock) {
        let session = &self.state.session;
        let Some(wid) = session.window_for_tab(id) else {
            return;
        };
        let Some(window) = session.window(wid) else {
            return;
        };
        if self.closing.is_some() || (window.active != id && window.split != Some(id)) {
            return;
        }
        let Some(frame) = self.frames.get(&wid) else {
            return;
        };
        let owner = frame.hwnd;
        if unsafe { IsWindowEnabled(owner) != 0 } && notify::navigation_block(owner, reason) {
            if let Some(site) = self.banner.as_ref().filter(|b| b.owner == owner) {
                self.dismiss_notice(site.serial);
            }
        }
    }

    fn current_notice(&self, banner: &Banner) -> bool {
        self.live.get(&banner.tab).is_some_and(|live| {
            live.parent == banner.owner
                && live.epoch == banner.epoch
                && live.origin == banner.notice.origin
        }) && self
            .state
            .session
            .tab(banner.tab)
            .is_some_and(|tab| !tab.failed && navigation::origin(&tab.url) == banner.notice.origin)
    }

    pub(super) fn site_notice(&mut self, id: u64, notice: Notice) {
        // WebView2 decides permission. Display only messages belonging to the
        // top-level origin. Do not show across profiles or in private mode.
        if self.profile.private
            || self.closing.is_some()
            || self.banner.is_some()
            || self
                .last_notice
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
            || notice.origin.is_empty()
        {
            return;
        }
        let Some(wid) = self.state.session.window_for_tab(id) else {
            return;
        };
        let (Some(live), Some(frame)) = (self.live.get(&id), self.frames.get(&wid)) else {
            return;
        };
        let owner = frame.hwnd;
        if live.origin != notice.origin
            || frame.fullscreen
            || unsafe { IsIconic(owner) != 0 || IsWindowEnabled(owner) == 0 }
        {
            return;
        }
        self.serial += 1;
        let serial = self.serial;
        let Some(hwnd) = notify::show(
            owner,
            &notice.origin,
            &notice.title,
            &notice.body,
            Box::new(move |clicked| queue(Msg::NoticeDone(serial, clicked))),
        ) else {
            return;
        };
        let banner = Banner {
            serial,
            tab: id,
            owner,
            hwnd,
            epoch: live.epoch,
            notice,
        };
        self.last_notice = Some(Instant::now());
        let shown = banner
            .notice
            .shown(move || queue(Msg::NoticeDismiss(serial)));
        self.banner = Some(banner);
        if !shown {
            self.dismiss_notice(serial);
        }
    }

    pub(super) fn dismiss_notice(&self, serial: u64) {
        if let Some(banner) = self.banner.as_ref().filter(|b| b.serial == serial) {
            unsafe {
                if IsWindow(banner.hwnd) != 0 {
                    PostMessageW(banner.hwnd, WM_CLOSE, 0, 0);
                }
            }
        }
    }
    pub(super) fn retire_notices(&self) {
        if let Some(banner) = &self.banner {
            if !self.current_notice(banner) {
                self.dismiss_notice(banner.serial);
            }
        }
    }
    pub(super) fn finish_notice(&mut self, serial: u64, clicked: bool) -> Result<(), String> {
        if self.banner.as_ref().is_none_or(|b| b.serial != serial) {
            return Ok(());
        }
        let Some(banner) = self.banner.take() else {
            return Ok(());
        };
        let activate = clicked && self.closing.is_none() && self.current_notice(&banner);
        banner.notice.finish(activate);
        if activate {
            if let Some(wid) = self.state.session.window_for_tab(banner.tab) {
                self.state.session.select(banner.tab);
                self.dirty = true;
                self.sync()?;
                unsafe {
                    SetForegroundWindow(banner.owner);
                }
                self.focus_view(wid);
            }
        }
        Ok(())
    }
}

fn notification_choice(owner: HWND, origin: &str) -> Option<bool> {
    use std::{mem::size_of, ptr::null_mut};
    use windows_sys::w;
    use windows_sys::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
        TDF_POSITION_RELATIVE_TO_WINDOW,
    };

    const BLOCK: i32 = 100;
    const ALLOW: i32 = 101;
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: BLOCK,
            pszButtonText: w!("Block"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: ALLOW,
            pszButtonText: w!("Allow"),
        },
    ];
    let heading: Vec<_> = origin.encode_utf16().chain([0]).collect();
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        pszWindowTitle: w!("Notification permission"),
        pszMainInstruction: heading.as_ptr(),
        pszContent: w!(
            "Allow this site to show notifications? You can change this in Site permissions."
        ),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: BLOCK,
        ..TASKDIALOGCONFIG::default()
    };
    let mut selected = 0;
    let result = unsafe { TaskDialogIndirect(&config, &mut selected, null_mut(), null_mut()) };
    match (result >= 0, selected) {
        (true, BLOCK) => Some(false),
        (true, ALLOW) => Some(true),
        _ => None,
    }
}
