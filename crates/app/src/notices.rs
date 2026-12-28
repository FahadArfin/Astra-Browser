//! Keep at most one live banner. A click can only focus the exact original
//! document. It cannot open a URL supplied by a notification.
use super::{notify, queue, App, Msg};
use engine::notification::Notice;
use model::navigation;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::IsWindowEnabled,
    UI::WindowsAndMessaging::{IsIconic, IsWindow, PostMessageW, SetForegroundWindow, WM_CLOSE},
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
    pub(super) fn download_warning(&self, id: u64, text: &'static str) {
        let Some(live) = self.live.get(&id) else {
            return;
        };
        if self.closing.is_none() && notify::download_warning(live.parent, text) {
            if let Some(site) = self.banner.as_ref().filter(|b| b.owner == live.parent) {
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
