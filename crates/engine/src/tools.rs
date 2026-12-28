use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Environment15, ICoreWebView2_16, ICoreWebView2_2, ICoreWebView2_25,
    ICoreWebView2_28, ICoreWebView2_9, COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
    COREWEBVIEW2_PRINT_DIALOG_KIND, COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER,
    COREWEBVIEW2_PRINT_DIALOG_KIND_SYSTEM, COREWEBVIEW2_SAVE_AS_UI_RESULT_CANCELLED,
    COREWEBVIEW2_SAVE_AS_UI_RESULT_FILE_ALREADY_EXISTS,
    COREWEBVIEW2_SAVE_AS_UI_RESULT_INVALID_PATH, COREWEBVIEW2_SAVE_AS_UI_RESULT_KIND_NOT_SUPPORTED,
    COREWEBVIEW2_SAVE_AS_UI_RESULT_SUCCESS,
};
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler,
    DevToolsProtocolEventReceivedEventHandler, ExecuteScriptCompletedHandler,
    FindStartCompletedHandler, NavigationStartingEventHandler, ShowSaveAsUICompletedHandler,
};
use windows::core::{w, Error, Interface, Result, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_CANCELLED, E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, SYSTEMTIME,
};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::System::Variant::VariantTimeToSystemTime;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_sys::Win32::Security::Cryptography::{
    CertCreateCertificateContext, CertFreeCertificateContext, CertGetCertificateContextProperty,
    CERT_SHA256_HASH_PROP_ID, X509_ASN_ENCODING,
};

mod previews;
pub use previews::{preview_player_route, tab_thumbnail, thumbnail};
#[cfg(test)]
mod preview_smoke;

/// An empty term opens the WebView2 Find bar for interactive input.
pub fn find(core: &ICoreWebView2, text: &str) -> Result<()> {
    find_with_completion(core, text, |_| {})
}

pub fn find_with_completion(
    core: &ICoreWebView2,
    text: &str,
    complete: impl FnOnce(Result<()>) + 'static,
) -> Result<()> {
    if text.contains('\0') {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let view = core.cast::<ICoreWebView2_28>()?;
    let environment = unsafe { core.cast::<ICoreWebView2_2>()?.Environment()? };
    let environment = environment.cast::<ICoreWebView2Environment15>()?;
    let completed = FindStartCompletedHandler::create(Box::new(move |status| {
        complete(status);
        Ok(())
    }));
    unsafe {
        let options = environment.CreateFindOptions()?;
        if !text.is_empty() {
            let term: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            options.SetFindTerm(PCWSTR(term.as_ptr()))?;
        }
        options.SetSuppressDefaultFindDialog(false)?;
        view.Find()?.Start(&options, &completed)
    }
}

pub fn find_match(
    core: &ICoreWebView2,
    previous: bool,
    on_start: impl FnOnce(Result<()>) + 'static,
) -> Result<()> {
    let find = unsafe { core.cast::<ICoreWebView2_28>()?.Find()? };
    let result = unsafe {
        if previous {
            find.FindPrevious()
        } else {
            find.FindNext()
        }
    };
    match result {
        Err(error) if error.code() == E_FAIL => find_with_completion(core, "", on_start),
        result => result,
    }
}

pub fn stop_find(core: &ICoreWebView2) -> Result<()> {
    unsafe { core.cast::<ICoreWebView2_28>()?.Find()?.Stop() }
}

pub fn print(core: &ICoreWebView2) -> Result<()> {
    show_print_ui(core, COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER)
}

pub fn print_system_dialog(core: &ICoreWebView2) -> Result<()> {
    show_print_ui(core, COREWEBVIEW2_PRINT_DIALOG_KIND_SYSTEM)
}

fn show_print_ui(core: &ICoreWebView2, kind: COREWEBVIEW2_PRINT_DIALOG_KIND) -> Result<()> {
    unsafe { core.cast::<ICoreWebView2_16>()?.ShowPrintUI(kind) }
}

mod printing;
pub use printing::print_to_pdf;

/// Opens the native Save As dialog from a user action. Cancellation is a successful dismissal.
pub fn save(core: &ICoreWebView2, cb: impl FnOnce(std::result::Result<(), String>) + 'static) {
    let Ok(view) = core.cast::<ICoreWebView2_25>() else {
        cb(Err(
            "Save As is unavailable in this WebView2 Runtime.".to_owned()
        ));
        return;
    };
    let callback = Rc::new(Cell::new(Some(cb)));
    let on_completion = Rc::clone(&callback);
    let cancelled = HRESULT::from_win32(ERROR_CANCELLED.0);
    let completed = ShowSaveAsUICompletedHandler::create(Box::new(move |status, result| {
        let outcome = match (status, result) {
            (_, COREWEBVIEW2_SAVE_AS_UI_RESULT_CANCELLED) => Ok(()),
            (Err(error), _) if error.code() == cancelled => Ok(()),
            (_, COREWEBVIEW2_SAVE_AS_UI_RESULT_INVALID_PATH) => {
                Err("Choose a valid location for the saved page.")
            }
            (_, COREWEBVIEW2_SAVE_AS_UI_RESULT_FILE_ALREADY_EXISTS) => {
                Err("A file with that name already exists. Choose a different name.")
            }
            (_, COREWEBVIEW2_SAVE_AS_UI_RESULT_KIND_NOT_SUPPORTED) => {
                Err("This page cannot be saved in the selected format.")
            }
            (Ok(()), COREWEBVIEW2_SAVE_AS_UI_RESULT_SUCCESS) => Ok(()),
            _ => Err("WebView2 could not save this page."),
        };
        if let Some(cb) = on_completion.take() {
            cb(outcome.map_err(str::to_owned));
        }
        Ok(())
    }));
    let started = unsafe { view.ShowSaveAsUI(&completed) };
    let Err(error) = started else {
        return;
    };
    if let Some(cb) = callback.take() {
        if error.code() == cancelled {
            cb(Ok(()));
        } else {
            cb(Err(
                "WebView2 could not open the Save As dialog for this page.".to_owned(),
            ));
        }
    }
}

pub fn hard_reload(core: &ICoreWebView2) -> Result<()> {
    let completed =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|status, _| status));
    unsafe {
        core.CallDevToolsProtocolMethod(
            w!("Page.reload"),
            w!(r#"{"ignoreCache":true}"#),
            &completed,
        )
    }
}

pub fn downloads(core: &ICoreWebView2) -> Result<()> {
    unsafe { core.cast::<ICoreWebView2_9>()?.OpenDefaultDownloadDialog() }
}

/// Captures the currently visible WebView content as PNG after the first ContentLoading event.
pub fn screenshot(
    core: &ICoreWebView2,
    path: &Path,
    cb: impl FnOnce(bool) + 'static,
) -> Result<()> {
    if path.file_name().is_none() {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let path = path.to_owned();
    capture_png(core, move |stream| {
        cb(stream.is_some_and(|stream| save_png(stream, &path).is_ok()));
    })
}

fn capture_png(core: &ICoreWebView2, cb: impl FnOnce(Option<&IStream>) + 'static) -> Result<()> {
    let stream =
        unsafe { SHCreateMemStream(None) }.ok_or_else(|| Error::from_hresult(E_OUTOFMEMORY))?;
    let output = stream.clone();
    let completed = CapturePreviewCompletedHandler::create(Box::new(move |status| {
        cb(status.is_ok().then_some(&output));
        Ok(())
    }));
    unsafe {
        core.CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &completed,
        )
    }
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn save_png(stream: &IStream, path: &Path) -> io::Result<()> {
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(io::Error::other)?;
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let temporary = path.with_file_name(format!(
        ".astra-capture-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        let mut file = file;
        let mut buffer = [0_u8; 16 * 1024];
        let mut bytes_read = 0;
        let mut first_read = true;
        loop {
            unsafe {
                stream.Read(
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    Some(&mut bytes_read),
                )
            }
            .ok()
            .map_err(io::Error::other)?;
            let bytes = &buffer[..bytes_read as usize];
            if first_read && !bytes.starts_with(PNG_SIGNATURE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid PNG capture",
                ));
            }
            first_read = false;
            if bytes.is_empty() {
                return Ok(());
            }
            file.write_all(bytes)?;
        }
    })()
    .and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn current_source(core: &ICoreWebView2) -> Result<String> {
    let mut source = PWSTR::null();
    unsafe { core.Source(&mut source)? };
    Ok(take_pwstr(source))
}

thread_local! {
    static CERTIFICATE_REQUESTS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

struct CertificateRequest {
    core: ICoreWebView2,
    changed: Rc<Cell<bool>>,
    token: i64,
}

impl CertificateRequest {
    fn start(core: &ICoreWebView2) -> Result<Self> {
        let key = core.as_raw() as usize;
        if !CERTIFICATE_REQUESTS.with(|requests| requests.borrow_mut().insert(key)) {
            return Err(Error::new(
                E_FAIL,
                "Certificate information is already loading for this page.",
            ));
        }
        // A reload or a trip away and back can leave Source unchanged.
        let changed = Rc::new(Cell::new(false));
        let flag = changed.clone();
        let listener = NavigationStartingEventHandler::create(Box::new(move |_, _| {
            flag.set(true);
            Ok(())
        }));
        let mut token = 0;
        if let Err(err) = unsafe { core.add_NavigationStarting(&listener, &mut token) } {
            CERTIFICATE_REQUESTS.with(|requests| requests.borrow_mut().remove(&key));
            return Err(err);
        }
        Ok(Self {
            core: core.clone(),
            changed,
            token,
        })
    }
}

impl Drop for CertificateRequest {
    fn drop(&mut self) {
        let _ = unsafe { self.core.remove_NavigationStarting(self.token) };
        let key = self.core.as_raw() as usize;
        let _ = CERTIFICATE_REQUESTS.try_with(|requests| requests.borrow_mut().remove(&key));
    }
}

/// Reads public TLS metadata for the active, Astra-owned top-level WebView.
/// Older runtimes may omit the experimental visible security state event or some of its fields.
pub fn certificate(core: &ICoreWebView2, cb: impl FnOnce(String) + 'static) -> Result<()> {
    read_connection(core, true, cb)
}

/// Use the same native evidence as the certificate dialog without displaying
/// the certificate fields. HTTP addresses need no DevTools request.
pub fn connection_information(
    core: &ICoreWebView2,
    cb: impl FnOnce(String) + 'static,
) -> Result<()> {
    read_connection(core, false, cb)
}

fn read_connection(
    core: &ICoreWebView2,
    show_certificate: bool,
    cb: impl FnOnce(String) + 'static,
) -> Result<()> {
    let source = current_source(core)?;
    let origin = model::navigation::origin(&source);
    if !origin.starts_with("https://") {
        cb(if show_certificate {
            "This page has no HTTPS server certificate.".to_owned()
        } else {
            crate::security::connection_status(&source, None)
        });
        return Ok(());
    }
    let request = CertificateRequest::start(core)?;
    let receiver = unsafe {
        core.GetDevToolsProtocolEventReceiver(w!("Security.visibleSecurityStateChanged"))?
    };
    let state = Rc::new(RefCell::<Option<Value>>::new(None));
    let event_state = Rc::clone(&state);
    let listener = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
        // A malformed update must invalidate any earlier, positive report.
        event_state.borrow_mut().take();
        if let Some(args) = args {
            let mut json = PWSTR::null();
            unsafe { args.ParameterObjectAsJson(&mut json)? };
            *event_state.borrow_mut() = serde_json::from_str(&take_pwstr(json)).ok();
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { receiver.add_DevToolsProtocolEventReceived(&listener, &mut token)? };

    let active_view = core.clone();
    let cleanup_receiver = receiver.clone();
    let completed =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
            let _ = unsafe { cleanup_receiver.remove_DevToolsProtocolEventReceived(token) };
            let details = status.ok().and_then(|()| state.borrow_mut().take());
            let reply = if show_certificate {
                describe_certificate(&origin, details.as_ref())
            } else {
                crate::security::connection_status(&origin, details.as_ref())
            };
            // Complete only after disabling monitoring so repeated requests receive a fresh initial event.
            let deliver = move || {
                let unchanged = current_source(&request.core).ok().as_deref()
                    == Some(source.as_str())
                    && !request.changed.get();
                drop(request);
                cb(if unchanged {
                    reply
                } else {
                    "The page changed while reading connection information.".to_owned()
                });
            };
            let reply = Rc::new(RefCell::new(Some(deliver)));
            let finish_reply = Rc::clone(&reply);
            let finish =
                CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_, _| {
                    if let Some(deliver) = finish_reply.borrow_mut().take() {
                        deliver();
                    }
                    Ok(())
                }));
            if unsafe {
                active_view.CallDevToolsProtocolMethod(w!("Security.disable"), w!("{}"), &finish)
            }
            .is_err()
            {
                if let Some(deliver) = reply.borrow_mut().take() {
                    deliver();
                }
            }
            Ok(())
        }));
    let started =
        unsafe { core.CallDevToolsProtocolMethod(w!("Security.enable"), w!("{}"), &completed) };
    if started.is_err() {
        let _ = unsafe { receiver.remove_DevToolsProtocolEventReceived(token) };
    }
    started
}

fn describe_certificate(origin: &str, result: Option<&Value>) -> String {
    let mut description = crate::security::connection_status(origin, result);
    let certificate = result
        .and_then(|event| event.pointer("/visibleSecurityState/certificateSecurityState"))
        .unwrap_or(&Value::Null);
    let status_length = description.len();
    for (label, field) in [
        ("Subject", "subjectName"),
        ("Issuer", "issuer"),
        ("Protocol", "protocol"),
        ("Cipher", "cipher"),
        ("Certificate error", "certificateNetworkError"),
    ] {
        if let Some(value) = certificate.get(field).and_then(Value::as_str) {
            let safe_text: String = value
                .chars()
                .filter(|&c| {
                    !c.is_control()
                        && !matches!(
                            c,
                            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                        )
                })
                .take(512)
                .collect();
            if !safe_text.is_empty() {
                description.push_str(&format!("\n{label}: {safe_text}"));
            }
        }
    }
    for (label, field) in [("Valid from", "validFrom"), ("Valid until", "validTo")] {
        if let Some(time) = certificate
            .get(field)
            .and_then(Value::as_f64)
            .and_then(format_utc)
        {
            description.push_str(&format!("\n{label}: {time}"));
        }
    }
    if let Some(fingerprint) = leaf_fingerprint(certificate) {
        description.push_str("\nSHA-256 fingerprint: ");
        description.push_str(&fingerprint);
    }
    if description.len() == status_length {
        description.push_str("\n\nWebView2 did not report certificate details for this page.");
    }
    description
}

fn leaf_fingerprint(certificate: &Value) -> Option<String> {
    // WebView2 reports the DER chain as Base64, with the server leaf first.
    // Use a temporary certificate context solely to read its fingerprint.
    let leaf = certificate
        .get("certificate")?
        .as_array()?
        .first()?
        .as_str()?;
    if leaf.is_empty() || leaf.len() > 128 * 1024 {
        return None;
    }
    let der = STANDARD.decode(leaf).ok()?;
    let context =
        unsafe { CertCreateCertificateContext(X509_ASN_ENCODING, der.as_ptr(), der.len() as u32) };
    if context.is_null() {
        return None;
    }

    let mut digest = [0u8; 32];
    let mut length = digest.len() as u32;
    let success = unsafe {
        let success = CertGetCertificateContextProperty(
            context,
            CERT_SHA256_HASH_PROP_ID,
            digest.as_mut_ptr().cast(),
            &mut length,
        );
        CertFreeCertificateContext(context);
        success
    };
    if success == 0 || length != digest.len() as u32 {
        return None;
    }

    let mut fingerprint = String::with_capacity(64);
    for byte in digest {
        let _ = write!(fingerprint, "{byte:02X}");
    }
    Some(fingerprint)
}

fn format_utc(unix_seconds: f64) -> Option<String> {
    let ole_days = 25_569.0 + unix_seconds / 86_400.0;
    if !ole_days.is_finite() || ole_days < 0.0 {
        return None;
    }
    let mut date = SYSTEMTIME::default();
    if unsafe { VariantTimeToSystemTime(ole_days, &mut date) } == 0 {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        date.wYear, date.wMonth, date.wDay, date.wHour, date.wMinute, date.wSecond,
    ))
}

/// Extracts rendered text from a semantic article or main element without modifying the page.
pub fn reader(core: &ICoreWebView2, cb: impl FnOnce(String) + 'static) -> Result<()> {
    const SCRIPT: PCWSTR = w!(r#"(() => {
        const visibleText = selector => {
            for (const element of document.querySelectorAll(selector)) {
                if (!element.getClientRects().length || getComputedStyle(element).visibility !== 'visible') {
                    continue;
                }
                const text = element.innerText?.trim();
                if (text) return text;
            }
            return '';
        };
        const text = visibleText('article') || visibleText('main, [role=main]');
        if (!text) return null;
        const title = document.title.trim().slice(0, 512).toWellFormed();
        const limit = 50000;
        const preview = text.length > limit ? text.slice(0, limit) + '\n\n[Excerpt]' : text;
        const safePreview = preview.toWellFormed();
        return title ? title + '\n\n' + safePreview : safePreview;
    })()"#);
    let source = current_source(core)?;
    let active_view = core.clone();
    let completed = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        let text = if current_source(&active_view).ok().as_deref() != Some(source.as_str()) {
            "The page changed while opening Reader view.".to_owned()
        } else {
            status
                .ok()
                .and_then(|()| serde_json::from_str::<String>(&json).ok())
                .filter(|text| !text.trim().is_empty())
                .map(|text| text.chars().filter(|&c| c != '\0').take(51_000).collect())
                .unwrap_or_else(|| {
                    "Reader view could not find a readable article on this page.".to_owned()
                })
        };
        cb(text);
        Ok(())
    }));
    unsafe { core.ExecuteScript(SCRIPT, &completed) }
}

#[cfg(test)]
mod certificate_tests {
    use super::*;

    #[test]
    fn certificate_and_connection_dialogs_agree_even_when_the_report_is_incomplete() {
        let source = "https://example.org";
        let event = serde_json::json!({"visibleSecurityState": {
            "securityState": "secure",
            "securityStateIssueIds": [],
            "certificateSecurityState": {
                "certificateNetworkError": "net::ERR_CERT_DATE_INVALID",
                "subjectName": "example.org\u{2028}\u{202e}\r\n"
            }
        }});
        let details = describe_certificate(source, Some(&event));
        assert!(details.starts_with(&crate::security::connection_status(source, Some(&event))));
        assert!(details.contains("Certificate error reported by WebView2"));
        assert!(details
            .contains("\nSubject: example.org\nCertificate error: net::ERR_CERT_DATE_INVALID"));
        let unavailable = describe_certificate(source, None);
        assert!(unavailable.contains("Connection security is unknown"));
        assert!(unavailable.contains("did not report certificate details"));
    }

    #[test]
    fn windows_fingerprints_only_the_first_certificate_in_a_chain() {
        // ISRG Root X2 public DER from the Mozilla CA bundle. Used only as
        // fixed certificate data, with no trust or current-validity check.
        let der = concat!(
            "MIICGzCCAaGgAwIBAgIQQdKd0XLq7qeAwSxs6S+HUjAKBggqhkjOPQQDAzBPMQsw",
            "CQYDVQQGEwJVUzEpMCcGA1UEChMgSW50ZXJuZXQgU2VjdXJpdHkgUmVzZWFyY2gg",
            "R3JvdXAxFTATBgNVBAMTDElTUkcgUm9vdCBYMjAeFw0yMDA5MDQwMDAwMDBaFw00",
            "MDA5MTcxNjAwMDBaME8xCzAJBgNVBAYTAlVTMSkwJwYDVQQKEyBJbnRlcm5ldCBT",
            "ZWN1cml0eSBSZXNlYXJjaCBHcm91cDEVMBMGA1UEAxMMSVNSRyBSb290IFgyMHYw",
            "EAYHKoZIzj0CAQYFK4EEACIDYgAEzZvVn4CDCuwJSvMWSj5cz3es3mcFDR0HttwW",
            "+1qLFNvicWDEukWVEYmO6gbf9yoWHKS5xcUy4APgHoIYOIvXRdgKam7mAHf7AlF9",
            "ItgKbppbd9/w+kHsOdx1ymgHDB/qo0IwQDAOBgNVHQ8BAf8EBAMCAQYwDwYDVR0T",
            "AQH/BAUwAwEB/zAdBgNVHQ4EFgQUfEKWrt5LSDv6kviejM9ti6lyN5UwCgYIKoZI",
            "zj0EAwMDaAAwZQIwe3lORlCEwkSHRhtFcP9Ymd70/aTSVaYgLXTWNLxBo1BfASdW",
            "tL4ndQavEi51mI38AjEAi/V3bNTIZargCyzuFJ0nN6T5U6VR5CmD1/iQMVtCnwr1",
            "/q4AaOeMSQ+2b1tbFfLn",
        );
        let expected =
            "SHA-256 fingerprint: 69729B8E15A86EFC177A57AFB7171DFC64ADD28C2FCA8CF1507E34453CCB1470";
        let details_for = |chain| {
            let event = serde_json::json!({"visibleSecurityState": {
                "certificateSecurityState": {"certificate": chain}
            }});
            describe_certificate("https://example.org", Some(&event))
        };
        assert!(details_for(serde_json::json!([der, "%%%"]))
            .lines()
            .any(|line| line == expected));

        for chain in [
            serde_json::json!(["%%%", der]),
            serde_json::json!({"0": der}),
        ] {
            assert!(!details_for(chain).contains("SHA-256 fingerprint:"));
        }
    }

    #[test]
    fn unusable_certificate_data_does_not_display_a_fingerprint() {
        for chain in [
            serde_json::json!([]),
            serde_json::json!(["%%%"]),
            serde_json::json!(["YWJj"]),
            serde_json::json!(["A".repeat(128 * 1024 + 4)]),
        ] {
            let event = serde_json::json!({"visibleSecurityState": {
                "certificateSecurityState": {"certificate": chain}
            }});
            let details = describe_certificate("https://example.org", Some(&event));
            assert!(details.contains("did not report certificate details"));
            assert!(!details.contains("SHA-256 fingerprint"));
        }
    }
}
