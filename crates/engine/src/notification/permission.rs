//! WebView2 leaves notification permission prompts to its host application.

use crate::{privacy, DocumentStamp, Event, Navigation, SendEvent};
use model::navigation;
use std::{cell::Cell, rc::Rc};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, PermissionRequestedEventHandler};
use windows::core::{Interface, Result, BOOL};
use windows::Win32::Foundation::E_POINTER;

pub struct PermissionRequest {
    origin: String,
    document: DocumentStamp,
    args: ICoreWebView2PermissionRequestedEventArgs3,
    deferral: ICoreWebView2Deferral,
    pending: Rc<Cell<bool>>,
}

impl PermissionRequest {
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn is_current(&self) -> bool {
        self.document.is_current()
    }

    // Both buttons deliberately save an exact-origin choice. Closing the
    // dialog drops the deferral with the runtime's existing default behavior.
    pub fn decide(self, core: &ICoreWebView2, allow: bool) {
        self.while_asking(core, move |request| {
            let state = if allow {
                COREWEBVIEW2_PERMISSION_STATE_ALLOW
            } else {
                COREWEBVIEW2_PERMISSION_STATE_DENY
            };
            // SAFETY: Run on the STA that owns the original event arguments.
            // SetState is the only operation that changes the default decision.
            unsafe {
                if request.args.SetSavesInProfile(true).is_ok() {
                    let _ = request.args.SetState(state);
                }
            }
        });
    }

    fn while_asking(self, core: &ICoreWebView2, next: impl FnOnce(Self) + 'static) {
        let origin = self.origin.clone();
        // If a user already chose Allow or Block in Site permissions, preserve
        // the profile's decision. A failed read must never enable prompting.
        // Recheck after the modal choice in case a saved decision changed.
        privacy::permissions(core, &origin, move |states| {
            if self.is_current()
                && states
                    .is_some_and(|states| states.iter().all(|(kind, _)| kind != "Notifications"))
            {
                next(self);
            }
        });
    }
}

impl Drop for PermissionRequest {
    fn drop(&mut self) {
        // SAFETY: Requests and their deferrals stay on the WebView's STA.
        unsafe {
            let _ = self.deferral.Complete();
        }
        self.pending.set(false);
    }
}

fn prompt_origin(requester: &str, source: &str) -> Option<String> {
    super::sender(requester).filter(|origin| *origin == navigation::origin(source))
}

pub(crate) fn install_permission_prompt(
    core: &ICoreWebView2,
    id: u64,
    navigation: Rc<Navigation>,
    send: SendEvent,
) -> Result<()> {
    let pending = Rc::new(Cell::new(false));
    let handler = PermissionRequestedEventHandler::create(Box::new(move |sender, args| {
        let args = args.ok_or(E_POINTER)?;
        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
        let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
        let mut initiated = BOOL::default();
        // SAFETY: The event runs on the WebView's STA.
        unsafe {
            args.PermissionKind(&mut kind)?;
            if kind != COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS || pending.get() {
                return Ok(());
            }
            args.State(&mut state)?;
            args.IsUserInitiated(&mut initiated)?;
        }
        if state != COREWEBVIEW2_PERMISSION_STATE_DEFAULT || !initiated.as_bool() {
            return Ok(());
        }

        let document = DocumentStamp {
            navigation: Rc::downgrade(&navigation),
            revision: navigation.revision.get(),
            committed: false,
        };
        if !document.is_current() {
            return Ok(());
        }
        let sender = sender.ok_or(E_POINTER)?;
        let Some(origin) = super::read(|out| unsafe { args.Uri(out) }).and_then(|requester| {
            let source = super::read(|out| unsafe { sender.Source(out) })?;
            prompt_origin(&requester, &source)
        }) else {
            return Ok(());
        };
        let args = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?;
        if !document.is_current() || pending.get() {
            return Ok(());
        }

        // Delay the decision without blocking the WebView callback. Set the
        // guard before the COM call so a reentrant request cannot queue twice.
        pending.set(true);
        let deferral = match unsafe { args.GetDeferral() } {
            Ok(deferral) => deferral,
            Err(error) => {
                pending.set(false);
                return Err(error);
            }
        };
        let request = PermissionRequest {
            origin,
            document,
            args,
            deferral,
            pending: pending.clone(),
        };
        let send = send.clone();
        request.while_asking(&sender, move |request| {
            send(Event::NotificationPermission(id, request));
        });
        Ok(())
    }));
    let mut token = 0;
    unsafe { core.add_PermissionRequested(&handler, &mut token) }
}

#[cfg(test)]
mod tests {
    use super::prompt_origin;

    #[test]
    fn prompts_are_bound_to_the_requesting_top_level_origin() {
        let origin = "https://example.test:8443";
        assert_eq!(
            prompt_origin(origin, "https://example.test:8443/page").as_deref(),
            Some(origin)
        );
        for source in [
            "",
            "about:blank",
            "https://example.test/page",
            "http://example.test:8443/page",
            "https://sub.example.test:8443/page",
        ] {
            assert!(prompt_origin(origin, source).is_none());
        }
        assert!(prompt_origin("https://example.test:8443/path", origin).is_none());
    }
}
