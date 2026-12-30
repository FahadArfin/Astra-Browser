//! Keep at most one live banner. Deferred notices stay in memory and a click
//! can only focus the exact original document.
use super::{notify, queue, App, Msg};
use crate::wizard::task_page::TaskPage;
use engine::downloads::Warning;
use engine::notification::{Notice, PermissionRequest};
use engine::security::{ExternalAppRequest, NavigationBlock};
use model::navigation;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::IsWindowEnabled,
    UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, PostMessageW, WM_CLOSE},
};

const QUEUE_LIMIT: usize = 8;
const DEFER_FOR: Duration = Duration::from_secs(60);
const CLICK_FOR: Duration = Duration::from_secs(8);
const BANNER_INTERVAL: Duration = Duration::from_secs(2);

struct Item {
    serial: u64,
    tab: u64,
    owner: HWND,
    generation: u64,
    deadline: Instant,
    notice: Notice,
}

pub(super) struct Banner {
    item: Item,
    hwnd: HWND,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Received,
    Deferred,
    Restoring,
    Opening,
}

pub(super) struct Pending {
    item: Item,
    phase: Phase,
    attention: bool,
}

impl App {
    pub(super) fn confirm_external_app(&self, id: u64, request: ExternalAppRequest) {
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
        let current = || {
            request.is_current()
                && unsafe {
                    IsWindow(owner) != 0
                        && IsWindowEnabled(owner) != 0
                        && GetForegroundWindow() == owner
                }
        };
        if self.closing.is_some()
            || !request.is_recent()
            || (window.active != id && window.split != Some(id))
            || !live.shown
            || live.parent != owner
            || live.origin != request.origin()
            || frame.fullscreen
            || !current()
        {
            return;
        }
        const CANCEL: i32 = 100;
        const OPEN: i32 = 101;
        let content = format!("From {}\n\n{}", request.origin(), request.uri());
        let prompt = TaskPage {
            title: "External app",
            instruction: "Open this link in a desktop app?",
            content: &content,
            scroll_content: true,
            footer: "Windows will use the app associated with this type of link.",
            buttons: &[(CANCEL, "Cancel"), (OPEN, "Open app")],
            default_button: Some(CANCEL),
            hide_cancel: true,
            ..Default::default()
        };
        if prompt.show(owner) == Some(OPEN)
            && current()
            && crate::platform::launch_external_app(&request).is_err()
        {
            ui::dialog::info(owner, "External app", "Windows could not open this link.");
        }
    }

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
            if let Some(site) = self.banner.as_ref().filter(|b| b.item.owner == live.parent) {
                close_banner(site);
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
            if let Some(site) = self.banner.as_ref().filter(|b| b.item.owner == owner) {
                close_banner(site);
            }
        }
    }

    fn current_notice(&self, item: &Item) -> bool {
        let session = &self.state.session;
        self.closing.is_none()
            && item.notice.is_current()
            && self.live.get(&item.tab).is_some_and(|live| {
                live.parent == item.owner
                    && live.generation == item.generation
                    && live.origin == item.notice.origin
            })
            && session
                .window_for_tab(item.tab)
                .and_then(|wid| self.frames.get(&wid))
                .is_some_and(|frame| frame.hwnd == item.owner && !frame.fullscreen)
            && session.tab(item.tab).is_some_and(|tab| {
                !tab.failed && navigation::origin(&tab.url) == item.notice.origin
            })
    }

    pub(super) fn site_notice(&mut self, id: u64, notice: Notice) {
        if self.profile.private || self.closing.is_some() {
            return;
        }
        self.retire_notices();
        if self.pending_notices.len() >= QUEUE_LIMIT {
            return;
        }
        let Some(wid) = self.state.session.window_for_tab(id) else {
            return;
        };
        let (Some(live), Some(frame)) = (self.live.get(&id), self.frames.get(&wid)) else {
            return;
        };
        self.serial += 1;
        let serial = self.serial;
        let item = Item {
            serial,
            tab: id,
            owner: frame.hwnd,
            generation: live.generation,
            deadline: Instant::now() + DEFER_FOR,
            notice,
        };
        if !self.current_notice(&item) {
            return;
        }
        item.notice
            .on_close(move || queue(Msg::NoticeDismiss(serial)));
        self.check_notice_permission(&item);
        self.pending_notices.push_back(Pending {
            item,
            phase: Phase::Received,
            attention: false,
        });
    }

    fn check_notice_permission(&self, item: &Item) {
        let serial = item.serial;
        let Some(live) = self.live.get(&item.tab) else {
            queue(Msg::NoticePermissionChecked(serial, false));
            return;
        };
        engine::privacy::permissions(&live.view.core, &item.notice.origin, move |states| {
            let allowed = states.is_some_and(|states| {
                states
                    .iter()
                    .any(|(kind, choice)| kind == "Notifications" && choice == "Allow")
            });
            queue(Msg::NoticePermissionChecked(serial, allowed));
        });
    }

    fn can_show_notice(&self, owner: HWND) -> bool {
        self.banner.is_none()
            && self
                .last_notice
                .is_none_or(|time| time.elapsed() >= BANNER_INTERVAL)
            && notify::site_banner_available(owner)
    }

    pub(super) fn pump_notices(&mut self) {
        self.retire_notices();
        if self
            .pending_notices
            .iter()
            .any(|notice| notice.phase == Phase::Restoring)
        {
            return;
        }
        let Some(index) = self
            .pending_notices
            .iter()
            .position(|p| p.phase == Phase::Deferred && self.can_show_notice(p.item.owner))
        else {
            return;
        };
        self.pending_notices[index].phase = Phase::Restoring;
        self.check_notice_permission(&self.pending_notices[index].item);
    }

    pub(super) fn notice_permission_checked(
        &mut self,
        serial: u64,
        allowed: bool,
    ) -> Result<(), String> {
        let Some(index) = self
            .pending_notices
            .iter()
            .position(|p| p.item.serial == serial)
        else {
            return Ok(());
        };
        let pending = &self.pending_notices[index];
        if !allowed
            || pending.item.deadline <= Instant::now()
            || !self.current_notice(&pending.item)
        {
            self.pending_notices.remove(index);
            return Ok(());
        }
        let owner = pending.item.owner;
        if pending.phase == Phase::Opening {
            let item = self.pending_notices.remove(index).unwrap().item;
            return self.open_notice(item);
        }
        if self.can_show_notice(owner) {
            let item = self.pending_notices.remove(index).unwrap().item;
            self.show_notice(item);
        } else {
            let attention_requested = self
                .pending_notices
                .iter()
                .any(|p| p.attention && p.item.owner == owner);
            let pending = &mut self.pending_notices[index];
            pending.phase = Phase::Deferred;
            if !attention_requested {
                pending.attention = notify::request_site_attention(owner);
            }
        }
        Ok(())
    }

    fn show_notice(&mut self, item: Item) {
        let serial = item.serial;
        let Some(hwnd) = notify::show(
            item.owner,
            &item.notice.origin,
            &item.notice.title,
            &item.notice.body,
            Box::new(move |clicked| queue(Msg::NoticeDone(serial, clicked))),
        ) else {
            return;
        };
        let banner = Banner { item, hwnd };
        self.last_notice = Some(Instant::now());
        if !banner.item.notice.shown() {
            close_banner(&banner);
        }
        self.banner = Some(banner);
    }

    pub(super) fn dismiss_notice(&mut self, serial: u64) {
        self.pending_notices.retain(|p| p.item.serial != serial);
        if let Some(banner) = self.banner.as_ref().filter(|b| b.item.serial == serial) {
            close_banner(banner);
        }
    }

    pub(super) fn retire_notices(&mut self) {
        let now = Instant::now();
        let mut pending = std::mem::take(&mut self.pending_notices);
        pending.retain(|p| p.item.deadline > now && self.current_notice(&p.item));
        self.pending_notices = pending;
        if let Some(banner) = &self.banner {
            if !self.current_notice(&banner.item) {
                close_banner(banner);
            }
        }
    }

    pub(super) fn finish_notice(&mut self, serial: u64, clicked: bool) {
        if self.banner.as_ref().is_none_or(|b| b.item.serial != serial) {
            return;
        }
        let mut item = self.banner.take().unwrap().item;
        if !clicked || !self.current_notice(&item) || !notify::site_foreground(item.owner) {
            return;
        }
        // A deliberate click takes priority over an unseen notice.
        if self.pending_notices.len() >= QUEUE_LIMIT {
            self.pending_notices.pop_back();
        }
        item.deadline = Instant::now() + CLICK_FOR;
        self.check_notice_permission(&item);
        self.pending_notices.push_front(Pending {
            item,
            phase: Phase::Opening,
            attention: false,
        });
    }

    fn open_notice(&mut self, item: Item) -> Result<(), String> {
        if !notify::site_foreground(item.owner) {
            return Ok(());
        }
        if let Some(wid) = self.state.session.window_for_tab(item.tab) {
            item.notice.finish(true);
            self.state.session.select(item.tab);
            self.dirty = true;
            self.sync()?;
            if notify::site_foreground(item.owner) {
                self.focus_view(wid);
            }
        }
        Ok(())
    }
}

fn close_banner(banner: &Banner) {
    unsafe {
        if IsWindow(banner.hwnd) != 0 {
            PostMessageW(banner.hwnd, WM_CLOSE, 0, 0);
        }
    }
}

fn notification_choice(owner: HWND, origin: &str) -> Option<bool> {
    const BLOCK: i32 = 100;
    const ALLOW: i32 = 101;
    let page = TaskPage {
        title: "Notification permission",
        instruction: "Allow site notifications?",
        // Keep the canonical ASCII origin together for inspection and copying.
        content: origin,
        scroll_content: true,
        footer: "You can change this in Site permissions.",
        buttons: &[(BLOCK, "Block"), (ALLOW, "Allow")],
        default_button: Some(BLOCK),
        hide_cancel: true,
        ..Default::default()
    };
    match page.show(owner) {
        Some(BLOCK) => Some(false),
        Some(ALLOW) => Some(true),
        _ => None,
    }
}
