//! Only an identified main document may reach WebView2's own display picker.

use model::{navigation, Settings};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::*, PermissionRequestedEventHandler,
    ScreenCaptureStartingEventHandler,
};
use windows::{
    core::{Interface, Result},
    Win32::Foundation::E_POINTER,
};

// This session override also applies to controllers created after a pause.
// It never writes into the profile's saved Ask/Block decisions.
static PAUSED: AtomicBool = AtomicBool::new(false);

impl super::View {
    pub fn screen_sharing_paused() -> bool {
        PAUSED.load(Ordering::Relaxed)
    }

    pub fn pause_screen_sharing_requests(paused: bool) {
        PAUSED.store(paused, Ordering::Relaxed);
    }
}

fn may_prompt(
    settings: &RefCell<Settings>,
    kind: COREWEBVIEW2_FRAME_KIND,
    requester_id: u32,
    main_id: u32,
    requester: &str,
    current: &str,
) -> bool {
    if kind != COREWEBVIEW2_FRAME_KIND_MAIN_FRAME || main_id == 0 || requester_id != main_id {
        return false;
    }
    // A same-origin navigation can retain the main frame ID while changing
    // its document. Reject a request that identifies a different source URI.
    if requester != current {
        return false;
    }
    let origin = navigation::origin(requester);
    !origin.is_empty()
        && settings
            .try_borrow()
            .is_ok_and(|rules| !rules.blocked_screen_share.contains(&origin))
}

fn check_request(
    view: &ICoreWebView2,
    args: &ICoreWebView2ScreenCaptureStartingEventArgs,
    settings: &RefCell<Settings>,
) -> Result<bool> {
    // A frame URL alone cannot distinguish an embedded document from its
    // same-origin parent. Compare the event snapshot with the live WebView.
    let mut kind = COREWEBVIEW2_FRAME_KIND_UNKNOWN;
    let (mut requester_id, mut main_id) = (0, 0);
    let decode = |s: &[u16]| String::from_utf16(s).unwrap_or_default();
    unsafe {
        let frame = args
            .OriginalSourceFrameInfo()?
            .cast::<ICoreWebView2FrameInfo2>()?;
        frame.FrameKind(&mut kind)?;
        frame.FrameId(&mut requester_id)?;
        let requester = super::read_page_text(|p| frame.Source(p), decode)?;
        view.cast::<ICoreWebView2_20>()?.FrameId(&mut main_id)?;
        let current = super::read_page_text(|p| view.Source(p), decode)?;
        Ok(may_prompt(
            settings,
            kind,
            requester_id,
            main_id,
            &requester,
            &current,
        ))
    }
}

/// Observe device capture requests without intervening in permission decisions.
pub(super) fn install_device_observer(
    core: &ICoreWebView2,
    navigation: Rc<super::Navigation>,
    notify: impl Fn() + 'static,
) -> Result<()> {
    let handler = PermissionRequestedEventHandler::create(Box::new(move |_, args| {
        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
        let capture = args.is_none_or(|args| {
            // SAFETY: WebView2 invokes this handler on the controller's STA.
            unsafe { args.PermissionKind(&mut kind) }.is_err()
                || kind == COREWEBVIEW2_PERMISSION_KIND_CAMERA
                || kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
        });
        // A transient grant or an open prompt may be absent from the stored
        // permission snapshot. Keep the veto until replacement content.
        if capture && !navigation.device_capture_requested.replace(true) {
            notify();
        }
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: Register on the same UI apartment as the controller.
    unsafe { core.add_PermissionRequested(&handler, &mut token) }
}

pub(super) fn install(
    core: &ICoreWebView2,
    settings: Rc<RefCell<Settings>>,
    navigation: Rc<super::Navigation>,
    notify: impl Fn() + 'static,
) -> Result<()> {
    let mut token = 0;
    unsafe {
        core.cast::<ICoreWebView2_27>()?.add_ScreenCaptureStarting(
            &ScreenCaptureStartingEventHandler::create(Box::new(move |sender, args| {
                let args = args.ok_or(E_POINTER)?;
                // Recheck the document after COM reads in case of reentrancy.
                // A failed metadata read must cancel before returning.
                // A meeting can be usable while its subresources still load.
                // During an in-flight navigation, wait for the new document
                // to commit before validating the requesting frame.
                let document = navigation.stamp(false).or_else(|| navigation.stamp(true));
                let Some(document) = document else {
                    return args.SetCancel(true);
                };
                let eligible = || document.is_current() && !super::View::screen_sharing_paused();
                if !eligible()
                    || !sender
                        .is_some_and(|view| check_request(&view, &args, &settings).unwrap_or(false))
                    || !eligible()
                {
                    args.SetCancel(true)?;
                } else if !navigation.display_share_requested.replace(true) {
                    // The event precedes the chooser. The engine does not tell
                    // this handler whether a track is still being shared.
                    notify();
                }
                // Preserve WebView2's chooser and any earlier denial otherwise.
                Ok(())
            })),
            &mut token,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(settings: &RefCell<Settings>, page: &str) -> bool {
        !may_prompt(
            settings,
            COREWEBVIEW2_FRAME_KIND_MAIN_FRAME,
            1,
            1,
            page,
            page,
        )
    }

    #[test]
    fn live_rules_match_only_the_exact_top_level_origin() {
        let settings = RefCell::new(Settings::default());
        let page = "https://Example.org:443/meeting?room=1";
        assert!(!blocked(&settings, page));
        settings
            .borrow_mut()
            .blocked_screen_share
            .insert("https://example.org".into());
        assert!(blocked(&settings, page));
        for other in [
            "http://example.org",
            "https://example.org:8443",
            "https://video.example.org",
            "https://elsewhere.org/?frame=https://example.org",
        ] {
            assert!(!blocked(&settings, other));
        }
        settings.borrow_mut().blocked_screen_share.clear();
        assert!(!blocked(&settings, page));
    }

    #[test]
    fn unknown_source_and_busy_policy_always_deny() {
        let settings = RefCell::new(Settings::default());
        assert!(blocked(&settings, ""));
        assert!(blocked(&settings, "about:blank"));
        let _updating = settings.borrow_mut();
        assert!(blocked(&settings, "https://example.org"));
    }

    #[test]
    fn embedded_unidentified_and_replaced_frames_cannot_prompt() {
        let settings = RefCell::new(Settings::default());
        let page = "https://example.org/meeting";
        let main = COREWEBVIEW2_FRAME_KIND_MAIN_FRAME;
        for kind in [
            COREWEBVIEW2_FRAME_KIND_IFRAME,
            COREWEBVIEW2_FRAME_KIND_EMBED,
            COREWEBVIEW2_FRAME_KIND_OBJECT,
            COREWEBVIEW2_FRAME_KIND_UNKNOWN,
        ] {
            assert!(!may_prompt(&settings, kind, 1, 1, page, page));
        }
        assert!(!may_prompt(&settings, main, 0, 0, page, page));
        assert!(!may_prompt(&settings, main, 1, 2, page, page));
        for live in [
            "",
            "https://other.org",
            "https://example.org:8443/meeting",
            "https://example.org/another-meeting",
            "https://example.org/meeting?session=2",
        ] {
            assert!(!may_prompt(&settings, main, 1, 1, page, live));
        }
        assert!(may_prompt(&settings, main, 1, 1, page, page));
    }
}
