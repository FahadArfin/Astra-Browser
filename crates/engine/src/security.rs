//! Policy for untrusted web content. Install once, before the first navigation.

pub(super) mod reputation;

use crate::{DocumentStamp, Event, Navigation, SendEvent, View};
use model::{navigation, navigation::allowed, Settings};
use serde_json::Value;
use std::{cell::Cell, rc::Rc, time::Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_ERROR_STATUS;
use webview2_com::{
    take_pwstr, ExecuteScriptCompletedHandler, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_18},
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
};
use windows::{
    core::{Interface, Result, BOOL, HSTRING, PWSTR},
    Win32::Foundation::E_POINTER,
};

/// A browser policy veto. The notice carries no destination or content text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationBlock {
    UnsafeDestination,
    ExternalApp,
    ForceServo,
}

impl NavigationBlock {
    /// A canceled OS handoff is more specific than a rejected navigation URL.
    pub fn takes_precedence_over(self, previous: Self) -> bool {
        matches!(
            (self, previous),
            (Self::ExternalApp, Self::UnsafeDestination)
        )
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::UnsafeDestination => "Blocked unsafe navigation",
            Self::ExternalApp => "Blocked external app launch",
            Self::ForceServo => "Site requires Servo",
        }
    }
}

pub struct ExternalAppRequest {
    uri: String,
    origin: String,
    document: DocumentStamp,
    created: Instant,
}

impl ExternalAppRequest {
    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn is_current(&self) -> bool {
        self.document.is_current()
    }

    pub fn is_recent(&self) -> bool {
        self.created.elapsed().as_secs() < 3
    }
}

fn external_app_uri(raw: &str) -> bool {
    let Some((scheme, destination)) = raw.split_once(':') else {
        return false;
    };
    if destination.is_empty()
        || raw.len() > 2048
        || raw.bytes().any(|byte| {
            !(b'!'..=b'~').contains(&byte) || matches!(byte, b'"' | b'<' | b'>' | b'\\')
        })
        || ![
            "mailto", "tel", "sms", "discord", "spotify", "zoommtg", "msteams", "slack",
        ]
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    {
        return false;
    }
    // Reject invalid escapes and characters that could be interpreted as a
    // control character or a quoting delimiter by a registered handler.
    if raw.match_indices('%').any(|(index, _)| {
        raw.get(index + 1..index + 3)
            .and_then(|encoded| u8::from_str_radix(encoded, 16).ok())
            .is_none_or(|byte| byte.is_ascii_control() || matches!(byte, b'"' | b'\\'))
    }) {
        return false;
    }
    url::Url::parse(raw).is_ok_and(|uri| uri.username().is_empty() && uri.password().is_none())
}

fn external_app_request(
    sender: Option<&ICoreWebView2>,
    page: &Rc<Navigation>,
    uri: &str,
) -> Option<ExternalAppRequest> {
    let document = page.stamp(true)?;
    let mut source = PWSTR::null();
    let read = unsafe { sender?.Source(&mut source) };
    let source = take_pwstr(source);
    read.ok()?;
    let origin = navigation::origin(&source);
    if origin.is_empty() {
        return None;
    }
    Some(ExternalAppRequest {
        uri: uri.to_owned(),
        origin,
        document,
        created: Instant::now(),
    })
}

fn enqueue_external_prompt(
    last: &Cell<Option<Instant>>,
    send: &SendEvent,
    id: u64,
    request: ExternalAppRequest,
) {
    if last.get().is_none_or(|at| at.elapsed().as_secs() >= 1) {
        last.set(Some(request.created));
        send(Event::ExternalAppRequested(id, request));
    }
}

// The normal popup/gesture policy runs first. Avoid giving ordinary
// destinations an opener just because a URL contains a login keyword.
fn identity_provider(origin: &str, path: &str) -> bool {
    match origin {
        "https://accounts.google.com"
        | "https://login.microsoftonline.com"
        | "https://login.live.com"
        | "https://appleid.apple.com"
        | "https://account.apple.com" => true,
        "https://github.com" => matches!(path, "/login/oauth/authorize" | "/login"),
        "https://www.facebook.com" => path == "/dialog/oauth" || path.ends_with("/dialog/oauth"),
        "https://discord.com" | "https://id.twitch.tv" => path == "/oauth2/authorize",
        _ => false,
    }
}

fn sign_in_destination(url: &str, requester: Option<&str>) -> bool {
    let Some(parsed) = navigation::web_url(url) else {
        return false;
    };
    let origin = parsed.origin().ascii_serialization();
    let path = parsed.path().trim_end_matches('/');
    identity_provider(&origin, path)
        || (requester == Some(origin.as_str())
            && navigation::allowed_in_https_only(url)
            && matches!(
                path.split('/').nth(1),
                Some("login" | "signin" | "sign-in" | "oauth" | "oauth2" | "auth" | "sso")
            ))
}

fn checkout_destination(url: &str, requester: Option<&str>) -> bool {
    let Some(parsed) = navigation::web_url(url) else {
        return false;
    };
    requester == Some(parsed.origin().ascii_serialization().as_str())
        && navigation::allowed_in_https_only(url)
        && matches!(
            parsed.path().split('/').nth(1),
            Some("checkout" | "payment" | "payments")
        )
}

const CHECKOUT_BLANK: &str = "about:blank";

#[derive(Default)]
pub(super) enum CheckoutStart {
    #[default]
    Normal,
    Pending {
        opener: u64,
        origin: String,
    },
    Rejected,
}

enum CheckoutNavigation {
    Normal,
    InitialBlank,
    Reject(Option<u64>),
}

impl CheckoutStart {
    pub(super) fn allows_blank(&self, url: &str) -> bool {
        url == CHECKOUT_BLANK && matches!(self, Self::Pending { .. })
    }

    fn check(&mut self, url: &str) -> CheckoutNavigation {
        match self {
            Self::Normal => CheckoutNavigation::Normal,
            Self::Rejected => CheckoutNavigation::Reject(None),
            Self::Pending { .. } if url == CHECKOUT_BLANK => CheckoutNavigation::InitialBlank,
            Self::Pending { origin, .. } if checkout_destination(url, Some(origin)) => {
                *self = Self::Normal;
                CheckoutNavigation::Normal
            }
            Self::Pending { opener, .. } => {
                let opener = *opener;
                *self = Self::Rejected;
                CheckoutNavigation::Reject(Some(opener))
            }
        }
    }
}

fn close_allowed(url: &str, opener: &str, sign_in_origin: Option<&str>) -> bool {
    let origin = navigation::origin(url);
    !origin.is_empty()
        && (origin == opener
            || sign_in_origin
                .is_some_and(|initial| origin == initial || sign_in_destination(url, None)))
}

pub struct SignInPopup {
    opener_origin: String,
    sign_in_origin: Option<String>,
    blank_checkout: bool,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2NewWindowRequestedEventArgs,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
}

impl SignInPopup {
    pub fn starts_checkout_blank(&self, url: &str) -> bool {
        self.blank_checkout && url == CHECKOUT_BLANK
    }

    pub fn attach(self, view: &View, child: u64, opener: u64, send: SendEvent) -> Result<()> {
        // Both controllers belong to the same STA, environment and profile.
        // Let WebView2 perform the original navigation, including POST data.
        unsafe {
            let mut token = 0;
            let opener_origin = self.opener_origin.clone();
            let sign_in_origin = self.sign_in_origin.clone();
            let navigation = view.navigation.clone();
            view.core.add_WindowCloseRequested(
                &webview2_com::WindowCloseRequestedEventHandler::create(Box::new(
                    move |sender, _| {
                        if let Some(view) = sender {
                            let mut raw = PWSTR::null();
                            let read = view.Source(&mut raw);
                            let url = take_pwstr(raw);
                            if read.is_ok()
                                && (close_allowed(&url, &opener_origin, sign_in_origin.as_deref())
                                    || navigation.checkout_start.borrow().allows_blank(&url))
                            {
                                send(Event::PopupClosed(child, opener));
                            }
                        }
                        Ok(())
                    },
                )),
                &mut token,
            )?;
            if self.blank_checkout {
                view.navigation
                    .checkout_start
                    .replace(CheckoutStart::Pending {
                        opener,
                        origin: self.opener_origin.clone(),
                    });
            }
            self.args.SetNewWindow(&view.core)
        }
    }
}

// Rejected, canceled and stale requests must also release the opener.
impl Drop for SignInPopup {
    fn drop(&mut self) {
        unsafe {
            let _ = self.deferral.Complete();
        }
    }
}

fn popup_allowed(url: &str, block_popups: bool, user_initiated: bool) -> bool {
    (!block_popups || user_initiated) && allowed(url)
}

struct PopupRequester {
    origin: String,
    checkout_page: bool,
}

// A site's exception belongs only to its own top-level document. Never infer
// the requester from the destination or from the embedding tab alone.
fn popup_requester(
    sender: Option<&ICoreWebView2>,
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2NewWindowRequestedEventArgs,
) -> Option<PopupRequester> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2FrameInfo2, ICoreWebView2NewWindowRequestedEventArgs3,
        COREWEBVIEW2_FRAME_KIND, COREWEBVIEW2_FRAME_KIND_MAIN_FRAME,
    };
    // SAFETY: The handler runs synchronously on the WebView's UI thread.
    unsafe {
        let frame = args
            .cast::<ICoreWebView2NewWindowRequestedEventArgs3>()
            .ok()?
            .OriginalSourceFrameInfo()
            .ok()?
            .cast::<ICoreWebView2FrameInfo2>()
            .ok()?;
        let mut kind = COREWEBVIEW2_FRAME_KIND::default();
        frame.FrameKind(&mut kind).ok()?;
        if kind != COREWEBVIEW2_FRAME_KIND_MAIN_FRAME {
            return None;
        }
        let mut raw = PWSTR::null();
        let read = frame.Source(&mut raw);
        let source = take_pwstr(raw);
        read.ok()?;
        let origin = navigation::origin(&source);
        if origin.is_empty() {
            return None;
        }
        let mut raw = PWSTR::null();
        let read = sender?.Source(&mut raw);
        let current = take_pwstr(raw);
        read.ok()?;
        (origin == navigation::origin(&current)).then(|| PopupRequester {
            checkout_page: source == current && checkout_destination(&source, Some(&origin)),
            origin,
        })
    }
}

fn popup_permitted(
    url: &str,
    gesture: bool,
    requester: Option<&str>,
    settings: &Settings,
    https_only: bool,
) -> bool {
    let exempt = requester
        .is_some_and(|origin| !origin.is_empty() && settings.popup_exceptions.contains(origin));
    popup_allowed(url, settings.block_popups && !exempt, gesture)
        && (!https_only || navigation::allowed_in_https_only(url))
}

fn blank_checkout_permitted(
    url: &str,
    gesture: bool,
    requester: Option<&PopupRequester>,
    settings: &Settings,
) -> bool {
    matches!(url, "" | CHECKOUT_BLANK)
        && requester.is_some_and(|requester| {
            requester.checkout_page
                && (gesture || settings.popup_exceptions.contains(&requester.origin))
        })
}

thread_local! {
    // STA only. Keep one redacted message per affected view, never a URL
    // history or certificate data. The event handler owns the cleanup guard.
    static CERTIFICATE_ERRORS: std::cell::RefCell<std::collections::HashMap<usize, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

struct CertificateDiagnostics(usize);

impl CertificateDiagnostics {
    fn record(&self, report: String) -> bool {
        CERTIFICATE_ERRORS.with(|errors| errors.borrow_mut().insert(self.0, report).is_none())
    }
}

impl Drop for CertificateDiagnostics {
    fn drop(&mut self) {
        let _ = CERTIFICATE_ERRORS.try_with(|errors| errors.borrow_mut().remove(&self.0));
    }
}

/// A blocked request can be a subresource or a failed navigation. It does
/// not establish the connection status of the document still on screen.
pub fn last_certificate_error(core: &ICoreWebView2) -> Option<String> {
    CERTIFICATE_ERRORS.with(|errors| errors.borrow().get(&(core.as_raw() as usize)).cloned())
}

fn certificate_report(uri: &str, status: COREWEBVIEW2_WEB_ERROR_STATUS) -> String {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    let explanation = match status {
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT =>
            "The certificate does not match the requested host. Check the address for typos.",
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED =>
            "The certificate date is invalid. Check your device's date, time and time zone. If they are correct, contact the site owner.",
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED =>
            "The certificate was revoked. Do not use this connection. Contact the site owner through a trusted channel.",
        _ => "WebView2 could not validate the certificate. Check the address and contact the site owner or your network administrator.",
    };
    let origin = navigation::origin(uri);
    let origin = if origin.starts_with("https://") && origin.len() <= 280 {
        origin.as_str()
    } else {
        "Origin unavailable"
    };
    format!(
        "Most recent blocked certificate request in this tab\n{origin}\n\n{explanation}\n\n\
         The request may have been for an embedded resource or a page that never opened."
    )
}

/// Only accept the native visibleSecurityStateChanged event for this document.
/// An origin identifies a site for display. Neither it nor a page's secure
/// context flag can attest to the connection or the site's trustworthiness.
pub(crate) fn connection_status(source: &str, event: Option<&Value>) -> String {
    let origin = navigation::origin(source);
    if origin.is_empty() {
        return "Unknown origin. Connection information is unavailable.".into();
    }
    let status = if origin.starts_with("http://") {
        "Unencrypted HTTP. Avoid entering sensitive information."
    } else {
        https_status(event.and_then(|value| value.get("visibleSecurityState")))
    };
    format!("{origin}\n\n{status}")
}

fn https_status(state: Option<&Value>) -> &'static str {
    const UNKNOWN: &str = "HTTPS address. Connection security is unknown.";
    let Some(state) = state else {
        return UNKNOWN;
    };
    let level = state.get("securityState").and_then(Value::as_str);
    let issues = state.get("securityStateIssueIds").and_then(Value::as_array);
    let has_issue = |ids: &[&str]| {
        issues.is_some_and(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .any(|id| ids.contains(&id))
        })
    };
    let cert = &state["certificateSecurityState"];
    let present = |field: &Value| field.as_str().is_some_and(|s| !s.trim().is_empty());
    if present(&cert["certificateNetworkError"])
        || has_issue(&[
            "ran-content-with-cert-errors",
            "displayed-content-with-cert-errors",
        ])
    {
        return "Certificate error reported by WebView2. Avoid entering sensitive information.";
    }
    if has_issue(&[
        "ran-mixed-content",
        "displayed-mixed-content",
        "mixed-content",
    ]) {
        return "Mixed content. Parts of this HTTPS page may be unencrypted.";
    }
    if has_issue(&["contained-mixed-form"]) {
        return "Insecure form. Information you submit may be unencrypted.";
    }
    match level {
        Some("insecure-broken") => return "Certificate or connection error reported by WebView2.",
        Some("insecure") => return "WebView2 reports an insecure page.",
        _ => {}
    }
    if state.get("safetyTipInfo").is_some() || issues.is_some_and(|ids| !ids.is_empty()) {
        return "WebView2 reported a security concern. Check the site before continuing.";
    }
    let warning_flags = [
        "certificateHasWeakSignature",
        "certificateHasSha1Signature",
        "obsoleteSslProtocol",
        "obsoleteSslKeyExchange",
        "obsoleteSslCipher",
        "obsoleteSslSignature",
    ];
    let modern = cert["modernSSL"].as_bool();
    if modern == Some(false)
        || warning_flags
            .iter()
            .any(|&flag| cert[flag].as_bool() == Some(true))
    {
        return "WebView2 reports a weak certificate or outdated connection settings.";
    }
    // Older runtimes can omit details. Require a complete set of relevant
    // signals before attributing a positive transport assessment to WebView2.
    if level == Some("secure")
        && issues.is_some()
        && cert.get("certificateNetworkError").is_none()
        && modern == Some(true)
        && warning_flags
            .iter()
            .all(|&flag| cert[flag].as_bool() == Some(false))
        && present(&cert["protocol"])
        && present(&cert["cipher"])
        && present(&cert["certificate"][0])
    {
        "WebView2 reports an encrypted connection. Check the address before sharing sensitive information."
    } else {
        UNKNOWN
    }
}

// Return only edit risk and the top-level scroll offset. Never pass field contents,
// names or markup to native code.
const CLOSE_CHECK: &str = r#"
sampleScroll => {
    if (!document.documentElement || document.readyState === 'loading') return [true, null];
    const risk = (() => {
        const active = document.activeElement;
        if (active?.isContentEditable && active.textContent.trim() !== '') return true;
        for (const field of document.querySelectorAll('input, textarea, select')) {
            if (field instanceof HTMLSelectElement) {
                const options = Array.from(field.options);
                if (field.multiple) {
                    if (options.some(o => o.selected !== o.defaultSelected)) return true;
                } else {
                    // A dropdown implicitly selects its first enabled option.
                    let initial = options.findLastIndex(o => o.defaultSelected);
                    if (initial < 0 && field.size <= 1)
                        initial = options.findIndex(o => !o.matches(':disabled'));
                    if (field.selectedIndex !== initial) return true;
                }
            } else if (field.type === 'checkbox' || field.type === 'radio') {
                if (field.checked !== field.defaultChecked) return true;
            } else if (field.type === 'file') {
                if (field.files.length) return true;
            } else if (field.type === 'color') {
                if (field.value !== (field.defaultValue || '#000000').toLowerCase()) return true;
            } else if (field.type === 'range') {
                // An unspecified initial value defaults to the nearest step to the midpoint.
                const min = Number(field.min || 0), max = Number(field.max || 100);
                const step = field.step === 'any' ? 0 : Number(field.step || 1);
                const midpoint = (min + max) / 2;
                const initial = field.defaultValue ? Number(field.defaultValue)
                    : step ? min + Math.round((midpoint - min) / step) * step : midpoint;
                if (field.valueAsNumber !== Number(initial.toPrecision(15))) return true;
            } else if (field.value !== field.defaultValue || field.validity.badInput) {
                return true;
            }
        }
        return false;
    })();
    return [risk, sampleScroll()];
}
"#;

fn close_check_result(json: &str) -> (bool, Option<i32>) {
    let Ok((risk, scroll)) = serde_json::from_str::<(bool, Value)>(json) else {
        return (true, None);
    };
    let scroll = scroll
        .as_i64()
        .and_then(|offset| i32::try_from(offset).ok())
        .filter(|&offset| offset >= 0);
    (risk, scroll)
}

/// Asynchronous, advisory close check for the current top-level document.
/// DOM defaults may change after editing or differ after a successful save.
/// Unfocused rich editors, frames, shadow DOM and application-only state can
/// be missed. The caller must recheck tab/navigation identity before using
/// the scroll sample. Queue UI work in `cb`, which can run immediately if
/// dispatch fails.
pub fn edits(
    core: &ICoreWebView2,
    capture_scroll: bool,
    cb: impl FnOnce(bool, Option<i32>) + 'static,
) {
    let pending = Rc::new(Cell::new(Some(cb)));
    let completion = pending.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        if let Some(cb) = completion.take() {
            let (risk, scroll) = if status.is_ok() {
                close_check_result(&json)
            } else {
                (true, None)
            };
            cb(risk, scroll);
        }
        Ok(())
    }));
    let sample = if capture_scroll {
        crate::media::SCROLL_SAMPLE
    } else {
        "() => null"
    };
    let script = HSTRING::from(format!("({CLOSE_CHECK})({sample})"));
    // SAFETY: Dispatch on the controller's UI apartment. No nested message pump.
    if unsafe { core.ExecuteScript(&script, &handler) }.is_err() {
        if let Some(cb) = pending.take() {
            cb(true, None);
        }
    }
}

/// A missing security interface is an initialization failure. The caller must
/// discard that controller. WebView2 retains the handlers until it closes.
pub(super) fn install(
    core: &ICoreWebView2,
    id: u64,
    private: bool,
    profile: Rc<crate::ProfilePreferences>,
    page: Rc<Navigation>,
    site_app_origin: Option<String>,
    send: SendEvent,
) -> Result<()> {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL,
        ServerCertificateErrorDetectedEventHandler,
    };
    let certificate_key = core.as_raw() as usize;
    let diagnostics = CertificateDiagnostics(certificate_key);
    let certificate_events = send.clone();
    let navigation = send.clone();
    let external = send.clone();
    let external_prompt = Rc::new(Cell::new(None::<Instant>));
    let navigation_prompt = external_prompt.clone();
    let popup_page = page.clone();
    let site_app = site_app_origin.is_some();

    // SAFETY: All calls and callbacks run on the controller's UI apartment.
    // The callbacks retain no controller and only enqueue native UI events.
    unsafe {
        let core = core.cast::<ICoreWebView2_18>()?;
        let options = reputation::settings(&core)?;
        options.SetAreHostObjectsAllowed(false)?;
        options.SetIsWebMessageEnabled(false)?;
        if site_app {
            options.SetAreDevToolsEnabled(false)?;
        }
        // Check the controller's native bridge settings before accepting it.
        let mut host_objects = BOOL::from(true);
        let mut web_messages = BOOL::from(true);
        options.AreHostObjectsAllowed(&mut host_objects)?;
        options.IsWebMessageEnabled(&mut web_messages)?;
        if host_objects.as_bool() || web_messages.as_bool() {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_ACCESSDENIED,
                "WebView2 left host objects or web messaging enabled",
            ));
        }
        options.SetIsBuiltInErrorPageEnabled(true)?;
        // Both preferences apply to the whole WebView2 profile.
        let password_saving = !private && profile.password_saving.get();
        let general_autofill = !private && profile.general_autofill.get();
        if password_saving {
            crate::privacy::set_password_saving(&core.cast()?, true)?;
        } else {
            options.SetIsPasswordAutosaveEnabled(false)?;
        }
        if general_autofill {
            crate::privacy::set_general_autofill(&core.cast()?, true)?;
        } else {
            options.SetIsGeneralAutofillEnabled(false)?;
        }
        // Fail closed before navigation, including in private controllers,
        // if a runtime or managed profile ignores either preference.
        let mut autosave = BOOL::from(true);
        let mut autofill = BOOL::from(true);
        options.IsPasswordAutosaveEnabled(&mut autosave)?;
        options.IsGeneralAutofillEnabled(&mut autofill)?;
        if autosave.as_bool() != password_saving || autofill.as_bool() != general_autofill {
            return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
        }
        let mut token = 0;
        // WebView2 performs validation. Reject every reported failure before
        // reading optional metadata, without a deferral or a trust exception.
        core.add_ServerCertificateErrorDetected(
            &ServerCertificateErrorDetectedEventHandler::create(Box::new(move |sender, args| {
                let canceled = args
                    .ok_or_else(|| windows::core::Error::from(E_POINTER))
                    .and_then(|args| {
                        args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?;
                        Ok(args)
                    });
                let args = canceled.inspect_err(|_| {
                    if let Some(view) = sender {
                        let _ = view.Stop();
                    }
                    // Retire the controller if the policy could not be applied.
                    certificate_events(Event::Failed(id));
                })?;
                let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                if args.ErrorStatus(&mut status).is_err() {
                    status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                }
                let mut uri = PWSTR::null();
                let read = args.RequestUri(&mut uri);
                let uri = take_pwstr(uri);
                let report = certificate_report(if read.is_ok() { &uri } else { "" }, status);
                // Avoid flooding the native UI queue when many resources fail.
                if diagnostics.record(report) {
                    certificate_events(Event::Status(
                        id,
                        "Certificate error. Open Site information for details.".into(),
                    ));
                }
                Ok(())
            })),
            &mut token,
        )?;
        // Bound notice dispatch even when the app queue drains between requests.
        let last_unsafe_block = Cell::new(None::<std::time::Instant>);
        let last_outside_app = Cell::new(None::<Instant>);
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                args.ok_or_else(|| windows::core::Error::from(E_POINTER))
                    .and_then(|args| {
                        let mut uri = PWSTR::null();
                        let read = args.Uri(&mut uri);
                        let url = take_pwstr(uri);
                        if let Some(origin) = &site_app_origin {
                            if read.is_err() || navigation::origin(&url) != *origin {
                                args.SetCancel(true)?;
                                let mut canceled = BOOL::default();
                                args.Cancel(&mut canceled)?;
                                if !canceled.as_bool() {
                                    return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
                                }
                                if last_outside_app
                                    .get()
                                    .is_none_or(|at| at.elapsed().as_secs() >= 1)
                                {
                                    last_outside_app.set(Some(Instant::now()));
                                    navigation(Event::Status(
                                        id,
                                        "This app stays on its original website.".into(),
                                    ));
                                }
                                return Ok(());
                            }
                        }
                        if read.is_ok() {
                            let checkout = page.checkout_start.borrow_mut().check(&url);
                            match checkout {
                                CheckoutNavigation::Normal => {}
                                CheckoutNavigation::InitialBlank => return Ok(()),
                                CheckoutNavigation::Reject(opener) => {
                                    args.SetCancel(true)?;
                                    if let Some(opener) = opener {
                                        navigation(Event::PopupClosed(id, opener));
                                    }
                                    return Ok(());
                                }
                            }
                        }
                        if read.is_err() || !allowed(&url) {
                            args.SetCancel(true)?;
                            if read.is_ok() && external_app_uri(&url) {
                                let mut gesture = BOOL::default();
                                let mut redirected = BOOL::from(true);
                                let direct_gesture = args.IsUserInitiated(&mut gesture).is_ok()
                                    && gesture.as_bool()
                                    && args.IsRedirected(&mut redirected).is_ok()
                                    && !redirected.as_bool();
                                let request = direct_gesture
                                    .then(|| external_app_request(sender.as_ref(), &page, &url))
                                    .flatten();
                                if let Some(request) = request {
                                    enqueue_external_prompt(
                                        &navigation_prompt,
                                        &navigation,
                                        id,
                                        request,
                                    );
                                    return Ok(());
                                }
                            }
                            if last_unsafe_block
                                .get()
                                .is_none_or(|at| at.elapsed().as_secs() >= 1)
                            {
                                last_unsafe_block.set(Some(std::time::Instant::now()));
                                navigation(Event::NavigationBlocked(
                                    id,
                                    NavigationBlock::UnsafeDestination,
                                ));
                            }
                        } else {
                            CERTIFICATE_ERRORS
                                .with(|errors| errors.borrow_mut().remove(&certificate_key));
                        }
                        Ok(())
                    })
                    .inspect_err(|_| {
                        if let Some(view) = sender {
                            let _ = view.Stop();
                        }
                        navigation(Event::Failed(id));
                    })
            })),
            &mut token,
        )?;
        // OS protocol launches can also originate in subframes.
        let last_external_block = Cell::new(None::<std::time::Instant>);
        core.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |sender, args| {
                args.ok_or_else(|| windows::core::Error::from(E_POINTER))
                    .and_then(|args| {
                        args.SetCancel(true)?;
                        let mut canceled = BOOL::default();
                        args.Cancel(&mut canceled)?;
                        if !canceled.as_bool() {
                            return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
                        }
                        Ok(())
                    })
                    .inspect_err(|_| {
                        if let Some(view) = sender {
                            let _ = view.Stop();
                        }
                        // Retire the controller if the runtime could not apply the veto.
                        external(Event::Failed(id));
                    })?;
                // Always cancel the request, even when suppressing a repeated notice.
                if last_external_block
                    .get()
                    .is_none_or(|at| at.elapsed().as_secs() >= 1)
                {
                    last_external_block.set(Some(std::time::Instant::now()));
                    external(Event::NavigationBlocked(id, NavigationBlock::ExternalApp));
                }
                Ok(())
            })),
            &mut token,
        )?;
        // A script opening many blocked windows must not flood the UI queue.
        let last_block = Cell::new(None::<std::time::Instant>);
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                // Suppress the unmanaged window before reading or routing the request.
                let args = args
                    .ok_or_else(|| windows::core::Error::from(E_POINTER))
                    .and_then(|args| {
                        args.SetHandled(true)?;
                        let mut handled = BOOL::default();
                        args.Handled(&mut handled)?;
                        if !handled.as_bool() {
                            return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
                        }
                        Ok(args)
                    })
                    .inspect_err(|_| {
                        if let Some(view) = sender.as_ref() {
                            let _ = view.Stop();
                        }
                        send(Event::Failed(id));
                    })?;
                if site_app {
                    return Ok(());
                }
                let mut gesture = BOOL::default();
                args.IsUserInitiated(&mut gesture)?;
                let mut uri = PWSTR::null();
                let read = args.Uri(&mut uri);
                let mut url = take_pwstr(uri);
                read?;
                let gesture = gesture.as_bool();
                if gesture && external_app_uri(&url) {
                    let request = popup_requester(sender.as_ref(), &args).and_then(|requester| {
                        external_app_request(sender.as_ref(), &popup_page, &url)
                            .filter(|request| request.origin == requester.origin)
                    });
                    if let Some(request) = request {
                        enqueue_external_prompt(&external_prompt, &send, id, request);
                        return Ok(());
                    }
                }
                let check_origin = !gesture
                    && profile.current.try_borrow().is_ok_and(|settings| {
                        settings.block_popups && !settings.popup_exceptions.is_empty()
                    });
                let blank = matches!(url.as_str(), "" | CHECKOUT_BLANK);
                let requester = if check_origin || blank {
                    popup_requester(sender.as_ref(), &args)
                } else {
                    None
                };
                // A settings save or revocation also applies to open tabs.
                // Neither COM calls nor dispatch hold a profile borrow.
                let permitted = profile.current.try_borrow().is_ok_and(|settings| {
                    if blank {
                        blank_checkout_permitted(&url, gesture, requester.as_ref(), &settings)
                    } else {
                        popup_permitted(
                            &url,
                            gesture,
                            requester
                                .as_ref()
                                .map(|requester| requester.origin.as_str()),
                            &settings,
                            profile.https_only.get(),
                        )
                    }
                });
                if permitted {
                    let requester = requester.or_else(|| popup_requester(sender.as_ref(), &args));
                    let requester = requester
                        .as_ref()
                        .map(|requester| requester.origin.as_str());
                    let sign_in = sign_in_destination(&url, requester);
                    let popup = if blank || sign_in || checkout_destination(&url, requester) {
                        let mut source = PWSTR::null();
                        let read = sender.as_ref().ok_or(E_POINTER)?.Source(&mut source);
                        let source = take_pwstr(source);
                        read?;
                        Some(SignInPopup {
                            opener_origin: navigation::origin(&source),
                            sign_in_origin: sign_in.then(|| navigation::origin(&url)),
                            blank_checkout: blank,
                            deferral: args.GetDeferral()?,
                            args,
                        })
                    } else {
                        None
                    };
                    if blank {
                        CHECKOUT_BLANK.clone_into(&mut url);
                    }
                    send(Event::Popup(id, url, popup));
                } else if last_block
                    .get()
                    .is_none_or(|at| at.elapsed().as_secs() >= 1)
                {
                    last_block.set(Some(std::time::Instant::now()));
                    send(Event::Status(id, "Blocked pop-up".into()));
                }
                Ok(())
            })),
            &mut token,
        )?;
        reputation::require(&options)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn close_check_keeps_edit_risk_and_a_valid_scroll_offset() {
        assert_eq!(close_check_result("[false,0]"), (false, Some(0)));
        assert_eq!(close_check_result("[true,620]"), (true, Some(620)));
        assert_eq!(close_check_result("[true,null]"), (true, None));
    }

    #[test]
    fn missing_or_invalid_scroll_does_not_set_edit_risk() {
        for json in [
            "[false,null]",
            "[false,-1]",
            "[false,2.5]",
            "[false,2147483648]",
            "[false,\"0\"]",
        ] {
            assert_eq!(close_check_result(json), (false, None));
        }
        for json in ["null", "false", "[null,620]", "[false]", "[false,620,0]"] {
            assert_eq!(close_check_result(json), (true, None));
        }
    }

    #[test]
    fn blocked_request_retains_only_a_canonical_origin_and_static_advice() {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        let report = certificate_report(
            "https://Bücher.example:8443/private?secret#id",
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED,
        );
        assert!(report.contains("https://xn--bcher-kva.example:8443\n"));
        assert!(report.contains("time zone"));
        assert!(!report.contains("private"));
        assert!(!report.contains("secret"));
        let invalid = certificate_report(
            "https://secret@site.example/",
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED,
        );
        assert!(invalid.contains("Origin unavailable"));
        assert!(invalid.contains("revoked"));
        assert!(!invalid.contains("secret"));
        assert!(
            certificate_report("", COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN)
                .contains("could not validate")
        );
    }

    fn encrypted_event() -> Value {
        json!({"visibleSecurityState": {
            "securityState": "secure",
            "securityStateIssueIds": [],
            "certificateSecurityState": {
                "protocol": "TLS 1.3", "cipher": "AES_128_GCM", "certificate": ["fixture"],
                "modernSSL": true, "certificateHasWeakSignature": false,
                "certificateHasSha1Signature": false, "obsoleteSslProtocol": false,
                "obsoleteSslKeyExchange": false, "obsoleteSslCipher": false,
                "obsoleteSslSignature": false
            }
        }})
    }

    #[test]
    fn connection_identity_is_only_the_canonical_origin() {
        let event = encrypted_event();
        let status = connection_status("https://Bücher.example:8443/path?q=secret#x", Some(&event));
        assert!(status.starts_with("https://xn--bcher-kva.example:8443\n\n"));
        assert!(status.contains("WebView2 reports an encrypted connection"));
        assert!(!status.contains("secret"));
        let http = connection_status("http://localhost:8000/", Some(&event));
        assert!(http.contains("Unencrypted HTTP"));
        for invalid in [
            "https://site.example@other.example/",
            "data:text/plain,value",
            "",
        ] {
            assert!(connection_status(invalid, Some(&event)).starts_with("Unknown origin"));
        }
    }

    #[test]
    fn https_alone_and_incomplete_reports_are_unknown() {
        let source = "https://example.org";
        assert!(connection_status(source, None).contains("unknown"));
        for event in [
            json!({}),
            json!({"visibleSecurityState": "secure"}),
            json!({"visibleSecurityState": {"securityState": "secure"}}),
        ] {
            assert!(connection_status(source, Some(&event)).contains("unknown"));
        }
        for (key, value) in [
            ("securityState", json!("neutral")),
            ("securityState", json!("unrecognized")),
            ("securityStateIssueIds", Value::Null),
            ("certificateSecurityState", json!({})),
            ("certificateSecurityState", json!(false)),
        ] {
            let mut event = encrypted_event();
            event["visibleSecurityState"][key] = value;
            assert!(connection_status(source, Some(&event)).contains("unknown"));
        }
    }

    #[test]
    fn runtime_warnings_override_a_secure_label() {
        let source = "https://example.org";
        for (issue, warning) in [
            ("displayed-mixed-content", "Mixed content"),
            ("ran-mixed-content", "Mixed content"),
            ("contained-mixed-form", "Insecure form"),
            ("ran-content-with-cert-errors", "Certificate error"),
            ("future-issue", "security concern"),
        ] {
            let mut event = encrypted_event();
            event["visibleSecurityState"]["securityStateIssueIds"] = json!([issue]);
            assert!(connection_status(source, Some(&event)).contains(warning));
        }
        let mut event = encrypted_event();
        let cert = &mut event["visibleSecurityState"]["certificateSecurityState"];
        cert["obsoleteSslProtocol"] = json!(true);
        assert!(connection_status(source, Some(&event)).contains("outdated"));
        event["visibleSecurityState"]["certificateSecurityState"]["certificateNetworkError"] =
            json!("net::ERR_CERT_DATE_INVALID");
        assert!(connection_status(source, Some(&event)).contains("Certificate error"));
        let broken = json!({"visibleSecurityState": {"securityState": "insecure-broken"}});
        assert!(
            connection_status(source, Some(&broken)).contains("Certificate or connection error")
        );
    }

    #[test]
    fn google_popup_scope_is_exact() {
        assert!(sign_in_destination(
            "https://accounts.google.com/gsi/select",
            None
        ));
        for url in [
            "http://accounts.google.com/",
            "https://accounts.google.com.example.org/",
            "https://accounts.google.com:444/",
            "https://accounts.google.com@evil.example/",
            "https://www.google.com/",
        ] {
            assert!(!sign_in_destination(url, None));
        }
    }

    #[test]
    fn login_popups_keep_only_expected_relationships() {
        for url in [
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://appleid.apple.com/auth/authorize",
            "https://github.com/login/oauth/authorize?client_id=a",
            "https://discord.com/oauth2/authorize",
            "https://id.twitch.tv/oauth2/authorize",
            "https://www.facebook.com/v21.0/dialog/oauth",
        ] {
            assert!(sign_in_destination(url, None));
        }
        let site = "https://example.org";
        assert!(sign_in_destination(
            "https://example.org/auth/google",
            Some(site)
        ));
        for url in [
            "https://example.org/authors",
            "https://example.org/news?next=/login",
            "https://github.com/repo",
            "https://login.live.com.evil.example/",
            "https://other.org/login",
            "about:blank",
        ] {
            assert!(!sign_in_destination(url, Some(site)));
        }
        assert!(close_allowed(
            "https://example.org/callback",
            site,
            Some("https://login.live.com")
        ));
        assert!(!close_allowed(
            "https://other.org/callback",
            site,
            Some("https://login.live.com")
        ));
    }

    #[test]
    fn checkout_handoff_requires_a_secure_exact_origin_and_path_segment() {
        let site = "https://shop.example:8443";
        for url in [
            "https://shop.example:8443/checkout",
            "https://shop.example:8443/payment/start",
            "https://shop.example:8443/payments/?order=test",
        ] {
            assert!(checkout_destination(url, Some(site)));
            assert!(!checkout_destination(url, None));
        }
        for url in [
            "https://shop.example/checkout",
            "https://other.example:8443/checkout",
            "https://sub.shop.example:8443/checkout",
            "https://shop.example:8443/checkout-help",
            "https://shop.example:8443/account/payment",
            "https://shop.example:8443/?next=/checkout",
            "https://user@shop.example:8443/checkout",
        ] {
            assert!(!checkout_destination(url, Some(site)));
        }
        assert!(!checkout_destination(
            "http://shop.example:8443/checkout",
            Some("http://shop.example:8443")
        ));
        assert!(checkout_destination(
            "http://127.0.0.1:8000/checkout",
            Some("http://127.0.0.1:8000")
        ));
    }

    #[test]
    fn checkout_handoff_keeps_the_popup_gate_and_closes_on_the_opener_origin() {
        let site = "https://shop.example";
        let url = "https://shop.example/checkout";
        let mut settings = Settings::default();
        assert!(!popup_permitted(url, false, Some(site), &settings, true));
        assert!(popup_permitted(url, true, Some(site), &settings, true));
        settings.popup_exceptions.insert(site.into());
        assert!(popup_permitted(url, false, Some(site), &settings, true));
        assert!(close_allowed("https://shop.example/return", site, None));
        for url in [
            "about:blank",
            "https://shop.example:8443/return",
            "https://processor.example/return",
            "https://accounts.google.com/return",
        ] {
            assert!(!close_allowed(url, site, None));
        }
    }

    #[test]
    fn blank_checkout_requires_a_top_level_checkout_and_popup_permission() {
        let site = "https://shop.example";
        let checkout = PopupRequester {
            origin: site.into(),
            checkout_page: true,
        };
        let ordinary = PopupRequester {
            origin: site.into(),
            checkout_page: false,
        };
        let mut settings = Settings::default();
        assert!(!blank_checkout_permitted(
            CHECKOUT_BLANK,
            false,
            Some(&checkout),
            &settings
        ));
        assert!(blank_checkout_permitted(
            CHECKOUT_BLANK,
            true,
            Some(&checkout),
            &settings
        ));
        settings.popup_exceptions.insert(site.into());
        assert!(blank_checkout_permitted(
            "",
            false,
            Some(&checkout),
            &settings
        ));
        assert!(!blank_checkout_permitted(
            CHECKOUT_BLANK,
            true,
            Some(&ordinary),
            &settings
        ));
        assert!(!blank_checkout_permitted(
            CHECKOUT_BLANK,
            true,
            None,
            &settings
        ));
        assert!(!blank_checkout_permitted(
            "about:blank#fragment",
            true,
            Some(&checkout),
            &settings
        ));
    }

    #[test]
    fn blank_checkout_checks_the_first_destination_then_resumes_normal_policy() {
        let pending = || CheckoutStart::Pending {
            opener: 22,
            origin: "https://shop.example".into(),
        };
        let mut start = pending();
        assert!(matches!(
            start.check(CHECKOUT_BLANK),
            CheckoutNavigation::InitialBlank
        ));
        assert!(matches!(
            start.check("https://shop.example/payment/submit"),
            CheckoutNavigation::Normal
        ));
        assert!(!start.allows_blank(CHECKOUT_BLANK));
        assert!(matches!(
            start.check("https://processor.example/redirect"),
            CheckoutNavigation::Normal
        ));

        for rejected in [
            "https://other.example/checkout",
            "https://shop.example:444/checkout",
            "http://shop.example/checkout",
            "https://shop.example/ordinary",
            "data:text/html,blocked",
        ] {
            let mut start = pending();
            assert!(matches!(
                start.check(rejected),
                CheckoutNavigation::Reject(Some(22))
            ));
            assert!(matches!(
                start.check("https://shop.example/payment/submit"),
                CheckoutNavigation::Reject(None)
            ));
        }
    }

    #[test]
    fn popup_blocking_requires_a_gesture_by_default() {
        let block = Settings::default().block_popups;
        assert!(!popup_allowed("https://example.org/", block, false));
        assert!(popup_allowed("https://example.org/", block, true));
        assert!(popup_allowed("http://localhost:8000/", false, false));
    }

    #[test]
    fn popup_exception_follows_exact_opener_and_cannot_override_destination_policy() {
        let mut settings = Settings::default();
        let opener = "https://example.org:8443";
        let target = "https://target.example/";
        settings.popup_exceptions.insert(opener.into());
        assert!(popup_permitted(
            target,
            false,
            Some(opener),
            &settings,
            true
        ));
        for requester in [
            None,
            Some("https://example.org"),
            Some("http://example.org:8443"),
            Some("https://sub.example.org:8443"),
        ] {
            assert!(!popup_permitted(target, false, requester, &settings, false));
        }
        for unsafe_url in ["javascript:void(0)", "https://user@target.example/"] {
            assert!(!popup_permitted(
                unsafe_url,
                false,
                Some(opener),
                &settings,
                false
            ));
        }
        assert!(!popup_permitted(
            "http://target.example/",
            false,
            Some(opener),
            &settings,
            true
        ));
        settings.popup_exceptions.clear();
        assert!(!popup_permitted(
            target,
            false,
            Some(opener),
            &settings,
            false
        ));
    }

    #[test]
    fn a_gesture_or_popup_preference_never_overrides_url_policy() {
        for url in [
            "",
            "about:blank",
            "javascript:void(0)",
            "file:///C:/example.txt",
            "data:text/plain,hello",
            "mailto:test@example.org",
            "https://user@example.org/",
        ] {
            assert!(!popup_allowed(url, true, true));
            assert!(!popup_allowed(url, false, true));
            assert!(!popup_allowed(url, false, false));
        }
    }

    #[test]
    fn external_app_allowlist_accepts_supported_link_schemes() {
        for uri in [
            "MAILTO:contact@example.test?subject=Meeting%20notes",
            "tel:+12025550123",
            "sms:+12025550123",
            "discord://-/channels/123/456",
            "spotify:track:123",
            "zoommtg://zoom.us/join?confno=123456789",
            "msteams:https://teams.microsoft.com/l/meetup-join/abc",
            "slack://open?team=T123456",
        ] {
            assert!(external_app_uri(uri), "{uri}");
        }
    }

    #[test]
    fn external_app_allowlist_rejects_ambiguous_or_unsafe_links() {
        for uri in [
            "mailto:",
            " mailto:contact@example.test",
            "mailto:contact@example.test?subject=%0Atext",
            "mailto:contact@example.test?subject=%00text",
            "mailto:contact@example.test?subject=%22text",
            "mailto:contact@example.test?subject=%5ctext",
            "mailto:contact@example.test?subject=%2Gtext",
            "mailto:contact@example.test?subject=\"text\"",
            "mailto:contact@example.test?subject=\u{202e}text",
            "zoommtg://user:password@zoom.us/join",
            "file:///C:/Windows/explorer.exe",
            "javascript:alert(1)",
            "ms-settings:privacy",
            "ms-appinstaller:?source=https://example.test/sample.msix",
            "unknown:link",
            "https://example.test/",
        ] {
            assert!(!external_app_uri(uri), "{uri}");
        }
        assert!(!external_app_uri(&format!("mailto:{}", "a".repeat(2048))));
    }
}
