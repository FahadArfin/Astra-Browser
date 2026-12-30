//! Host UI for WebView2's non-persistent notifications.
//! No notification assets are fetched by the host.

mod permission;
pub(super) use permission::install_permission_prompt;
pub use permission::PermissionRequest;

use crate::{DocumentStamp, Event, Navigation, SendEvent};
use model::navigation;
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{
    CoTaskMemPWSTR,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2Notification, ICoreWebView2_24},
    NotificationCloseRequestedEventHandler, NotificationReceivedEventHandler,
};
use windows::{
    core::{Interface, Result, PWSTR},
    Win32::Foundation::E_POINTER,
};

#[derive(Default)]
struct Limit {
    outstanding: Cell<u8>,
    last: Cell<Option<Instant>>,
}

struct Slot(Rc<Limit>);

impl Limit {
    fn reserve(self: &Rc<Self>, now: Instant) -> Option<Slot> {
        if self.outstanding.get() >= 3
            || self
                .last
                .get()
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(1))
        {
            return None;
        }
        self.last.set(Some(now));
        self.outstanding.set(self.outstanding.get() + 1);
        Some(Slot(self.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.outstanding.set(self.0.outstanding.get() - 1);
    }
}

#[derive(Default)]
struct Dismiss {
    requested: Cell<bool>,
    callback: Cell<Option<Box<dyn FnOnce()>>>,
}

impl Dismiss {
    fn request(&self) {
        self.requested.set(true);
        if let Some(close) = self.callback.take() {
            close();
        }
    }
}

pub struct Notice {
    pub origin: String,
    pub title: String,
    pub body: String,
    document: DocumentStamp,
    notification: ICoreWebView2Notification,
    dismiss: Rc<Dismiss>,
    token: Cell<Option<i64>>,
    reported: Cell<bool>,
    _slot: Slot,
}

impl Notice {
    pub fn is_current(&self) -> bool {
        self.document.is_current() && !self.dismiss.requested.get()
    }

    /// Register before deferring the notice so a script can withdraw it unseen.
    pub fn on_close(&self, close: impl FnOnce() + 'static) {
        if self.dismiss.requested.get() {
            close();
        } else {
            self.dismiss.callback.set(Some(Box::new(close)));
        }
    }

    /// Call after displaying the host UI. If false, dismiss it immediately.
    pub fn shown(&self) -> bool {
        if self.token.get().is_none() || !self.is_current() || self.reported.replace(true) {
            return false;
        }
        if unsafe { self.notification.ReportShown() }.is_err() {
            self.reported.set(false);
            self.finish(false);
            return false;
        }
        self.is_current()
    }

    /// When a notice was suppressed or canceled before display, WebView2
    /// disallows ReportClosed. Detach the handler in either case.
    pub fn finish(&self, clicked: bool) {
        let Some(token) = self.token.take() else {
            return;
        };
        drop(self.dismiss.callback.take());
        unsafe {
            let _ = self.notification.remove_CloseRequested(token);
            if self.reported.get() {
                if clicked && !self.dismiss.requested.get() {
                    let _ = self.notification.ReportClicked();
                }
                let _ = self.notification.ReportClosed();
            }
        }
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        self.finish(false);
    }
}

fn sender(value: &str) -> Option<String> {
    let origin = navigation::origin(value);
    (!origin.is_empty()
        && origin.len() <= 300
        && value.strip_suffix('/').unwrap_or(value) == origin)
        .then_some(origin)
}

fn plain(value: &str, limit: usize) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| {
            (!c.is_control() || c.is_whitespace())
                && !matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
                '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        .collect();
    let mut result = String::new();
    for word in cleaned.split_whitespace() {
        if !result.is_empty() {
            result.push(' ');
        }
        let lower = word.to_ascii_lowercase();
        let link = lower.contains("//")
            || lower.contains("www.")
            || (lower.contains('.') && lower.contains('/'))
            || [
                "http:",
                "https:",
                "blob:",
                "file:",
                "data:",
                "mailto:",
                "javascript:",
            ]
            .iter()
            .any(|scheme| lower.contains(*scheme));
        result.push_str(if link { "[link omitted]" } else { word });
    }
    result.chars().take(limit).collect()
}

fn read(get: impl FnOnce(*mut PWSTR) -> Result<()>) -> Option<String> {
    let mut raw = PWSTR::null();
    let result = get(&mut raw);
    let text = CoTaskMemPWSTR::from(raw);
    result.ok()?;
    // The getter returns a null-terminated COM allocation. Reject pathological
    // input before copying it into Rust or scanning it for links.
    if !raw.is_null() && unsafe { raw.len() } > 8192 {
        return None;
    }
    Some(text.to_string())
}

/// Register once per view. Its controller releases this listener on Close.
/// The listener retains the per-view limiter, navigation state and event sink.
pub(super) fn install(
    core: &ICoreWebView2,
    id: u64,
    navigation: Rc<Navigation>,
    send: SendEvent,
) -> Result<()> {
    let view = core.cast::<ICoreWebView2_24>()?;
    let limit = Rc::new(Limit::default());
    let handler = NotificationReceivedEventHandler::create(Box::new(move |_, args| {
        let args = args.ok_or(E_POINTER)?;
        // Suppress the default surface even for rejected or throttled notices.
        unsafe { args.SetHandled(true)? };
        let Some(document) = navigation.stamp(true) else {
            return Ok(());
        };
        let Some(slot) = limit.reserve(Instant::now()) else {
            return Ok(());
        };
        let Some(origin) = read(|out| unsafe { args.SenderOrigin(out) }).and_then(|s| sender(&s))
        else {
            return Ok(());
        };
        let notification = unsafe { args.Notification()? };
        let title = plain(
            &read(|out| unsafe { notification.Title(out) }).unwrap_or_default(),
            96,
        );
        let body = plain(
            &read(|out| unsafe { notification.Body(out) }).unwrap_or_default(),
            240,
        );
        if title.is_empty() && body.is_empty() {
            return Ok(());
        }
        // A script can close a notification before the shell dequeues it.
        // Register now and retain only a weak reference from the COM event.
        let dismiss = Rc::new(Dismiss::default());
        let weak = Rc::downgrade(&dismiss);
        let close = NotificationCloseRequestedEventHandler::create(Box::new(move |_, _| {
            if let Some(dismiss) = weak.upgrade() {
                dismiss.request();
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { notification.add_CloseRequested(&close, &mut token)? };
        send(Event::Notice(
            id,
            Notice {
                origin,
                title,
                body,
                document,
                notification,
                dismiss,
                token: Cell::new(Some(token)),
                reported: Cell::new(false),
                _slot: slot,
            },
        ));
        Ok(())
    }));
    let mut token = 0;
    unsafe { view.add_NotificationReceived(&handler, &mut token) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_web_origin_is_accepted() {
        assert_eq!(
            sender("https://example.com:8443/").as_deref(),
            Some("https://example.com:8443")
        );
        for raw in [
            "",
            "null",
            "file:///x",
            "https://x/a",
            "https://user@x",
            "https://x/?key=1",
        ] {
            assert!(sender(raw).is_none());
        }
    }

    #[test]
    fn text_is_single_line_bounded_and_omits_links() {
        assert_eq!(
            plain(" A\u{202e}\n\tB   https://private.invalid/x ", 96),
            "A B [link omitted]"
        );
        assert_eq!(plain(&"界".repeat(100), 96).chars().count(), 96);
    }

    #[test]
    fn limits_are_per_view_and_released_on_drop() {
        let limit = Rc::new(Limit::default());
        let now = Instant::now();
        let first = limit.reserve(now).unwrap();
        assert!(limit.reserve(now).is_none());
        let _second = limit.reserve(now + Duration::from_secs(1)).unwrap();
        let _third = limit.reserve(now + Duration::from_secs(2)).unwrap();
        let later = now + Duration::from_secs(3);
        assert!(limit.reserve(later).is_none());
        assert!(Rc::new(Limit::default()).reserve(later).is_some());
        drop(first);
        assert!(limit.reserve(later).is_some());
    }

    #[test]
    fn request_close_is_delivered_once() {
        let state = Dismiss::default();
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        state
            .callback
            .set(Some(Box::new(move || count.set(count.get() + 1))));
        state.request();
        state.request();
        assert!(state.requested.get());
        assert_eq!(calls.get(), 1);
    }
}
