//! Only query capability. WebView2 and Windows own registration and sign-in.

use super::Site;
use engine::{extensions, DocumentStamp};
use serde_json::{json, Value};
use std::mem::size_of_val;
use std::ptr::{null, null_mut};
use ui::dialog::{confirm, info};
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::{w, HSTRING, PCWSTR};
use windows_sys::{
    core::{BOOL, HRESULT},
    Win32::{
        Foundation::{FreeLibrary, HWND, S_OK},
        System::{
            LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            Registry::{
                RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
                RRF_SUBKEY_WOW6464KEY,
            },
        },
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
};

pub(super) const TITLE: &str = "Passkeys and Windows Hello";
const PROBE: &str = r#"(async () => {
    if (!window.isSecureContext) return "insecure";
    if (typeof PublicKeyCredential !== "function" ||
        typeof navigator.credentials?.create !== "function" ||
        typeof navigator.credentials?.get !== "function") return "unsupported";
    async function capability(method) {
        if (typeof PublicKeyCredential[method] !== "function") return "unknown";
        try {
            return await PublicKeyCredential[method]();
        } catch {
            return "failed";
        }
    }
    const [platform, autofill] = await Promise.all([
        capability("isUserVerifyingPlatformAuthenticatorAvailable"),
        capability("isConditionalMediationAvailable"),
    ]);
    return {platform, autofill};
})()"#;

#[derive(Clone)]
struct Check {
    site: Site,
    source: String,
}

pub(super) fn show(site: Site) {
    if site.document.is_none() {
        return info(
            site.hwnd,
            TITLE,
            "Wait for the webpage to finish loading and reopen Site information.",
        );
    }
    let Some(source) = site.checked_source() else {
        return;
    };
    let check = Check { site, source };
    if check.ensure_current() {
        check.call(w!("Page.getFrameTree"), json!({}), Check::isolate);
    }
}

impl Check {
    fn ensure_current(&self) -> bool {
        // A reload can replace the document without changing the source URL.
        let current = self.site.source().as_deref() == Some(self.source.as_str())
            && self
                .site
                .document
                .as_ref()
                .is_some_and(DocumentStamp::is_current);
        if !current {
            self.site.show_changed();
        }
        current
    }

    fn call(self, method: PCWSTR, parameters: Value, next: fn(Self, Value)) {
        let core = self.site.core.clone();
        let fallback = self.clone();
        let Self { site, source } = self;
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
                let result = status.ok().and_then(|()| serde_json::from_str(&body).ok());
                site.defer(move |site| Self { site, source }.complete(result, next));
                Ok(())
            }));
        let args = HSTRING::from(parameters.to_string());
        if unsafe { core.CallDevToolsProtocolMethod(method, &args, &completed) }.is_err() {
            fallback.complete(None, next);
        }
    }

    fn complete(self, result: Option<Value>, next: fn(Self, Value)) {
        if self.ensure_current() {
            if let Some(value) = result {
                next(self, value);
            } else {
                display(&self, Status::Failed, None);
            }
        }
    }

    fn isolate(self, tree: Value) {
        let Some(frame) = tree["frameTree"]["frame"]["id"].as_str() else {
            return display(&self, Status::Failed, None);
        };
        // A page can replace WebAuthn in its own JS world. Use a separate
        // top-level world without universal access or any host objects.
        self.call(
            w!("Page.createIsolatedWorld"),
            json!({"frameId": frame, "worldName": "AstraPasskeyCheck"}),
            Self::evaluate,
        );
    }

    fn evaluate(self, world: Value) {
        let Some(context) = world["executionContextId"].as_u64() else {
            return display(&self, Status::Failed, None);
        };
        self.call(
            w!("Runtime.evaluate"),
            json!({
                "contextId": context, "expression": PROBE,
                "awaitPromise": true, "returnByValue": true, "silent": true,
                "userGesture": false, "timeout": 5000
            }),
            |check, reply| {
                let (status, autofill) = classify(&reply);
                display(&check, status, autofill);
            },
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Status {
    Insecure,
    Unsupported,
    Unknown,
    Available,
    NoPlatform,
    Failed,
}

fn classify(reply: &Value) -> (Status, Option<bool>) {
    if reply.get("exceptionDetails").is_some() {
        return (Status::Failed, None);
    }
    let value = &reply["result"]["value"];
    match value.as_str() {
        Some("insecure") => return (Status::Insecure, None),
        Some("unsupported") => return (Status::Unsupported, None),
        _ => {}
    }
    let platform = match &value["platform"] {
        Value::Bool(true) => Status::Available,
        Value::Bool(false) => Status::NoPlatform,
        Value::String(s) if s == "unknown" => Status::Unknown,
        _ => Status::Failed,
    };
    (platform, value["autofill"].as_bool())
}

fn display(check: &Check, status: Status, autofill: Option<bool>) {
    let site = &check.site;
    let detail = match status {
        Status::Insecure => "Passkeys require a secure context. Try opening the HTTPS version of this page.",
        Status::Unsupported => "WebView2 does not expose WebAuthn on this page.",
        Status::Unknown => "WebAuthn is supported, but this runtime cannot check for a built-in authenticator.",
        Status::Available => "A built-in authenticator such as Windows Hello is available.",
        Status::NoPlatform => "WebAuthn is supported, but no built-in authenticator is available. The site may still let you use a phone or a security key.",
        Status::Failed => "Could not check WebAuthn availability in this page's WebView2 context.",
    };
    let windows = windows_authenticator_status();
    let runtime = extensions::runtime_version(&site.core).unwrap_or_else(|| "unavailable".into());
    let autofill = match autofill {
        Some(true) => "Available on compatible sign-in forms.",
        Some(false) => {
            "The browser reports that passkey suggestions are unavailable in this context."
        }
        None if matches!(status, Status::Insecure | Status::Unsupported) => {
            "This page cannot use passkey suggestions through WebAuthn."
        }
        None => "The browser could not confirm support for passkey suggestions.",
    };
    let retry = if site.origin == "https://accounts.google.com" {
        "If a saved passkey suggestion fails, cancel the prompt, enter your email, and choose Next."
    } else {
        "If a saved passkey suggestion fails, cancel the prompt and try the site's passkey button or another sign-in option."
    };
    let offer_settings = settings_supported();
    if !check.ensure_current() {
        return;
    }
    let message = format!(
        "{}\nWebView2 runtime · {runtime}\n\nBrowser capability\n{detail}\n\n\
         Windows capability\n{windows}\n\nPasskey autofill\n{autofill}\n\n\
         Website sign-in\n{retry} This check does not look for saved passkeys.",
        site.origin
    );
    if !offer_settings {
        info(site.hwnd, TITLE, &message);
    } else if confirm(
        site.hwnd,
        TITLE,
        &format!("{message}\n\nOpen Windows Settings to manage passkeys for all sites?"),
    ) && check.ensure_current()
        && !open_settings(site.hwnd)
    {
        info(site.hwnd, TITLE, "Could not open Windows passkey settings.");
    }
}

fn windows_authenticator_status() -> &'static str {
    type Availability = unsafe extern "system" fn(*mut BOOL) -> HRESULT;

    // Resolve the optional system API on demand. Keep the library loaded only
    // for the capability query, which does not invoke an authentication prompt.
    let module = unsafe {
        LoadLibraryExW(
            windows_sys::w!("webauthn.dll"),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    const API_UNAVAILABLE: &str = "The Windows authenticator availability API could not be loaded.";
    if module.is_null() {
        return API_UNAVAILABLE;
    }
    let export = unsafe {
        GetProcAddress(
            module,
            windows_sys::s!("WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable"),
        )
    };
    let status = export.map_or(API_UNAVAILABLE, |export| {
        // Signature from webauthn.h. The module reference outlives this call.
        let available = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Availability>(export)
        };
        let mut present = 0;
        match unsafe { available(&mut present) } {
            S_OK if present != 0 => "Windows reports an available built-in authenticator.",
            S_OK => "Windows reports no available built-in authenticator. To check Windows Hello setup, go to Windows Settings → Accounts → Sign-in options.",
            _ => "Windows could not check built-in authenticator availability.",
        }
    });
    unsafe { FreeLibrary(module) };
    status
}

// Windows 11 22H2 KB5030310 introduced the native passkey manager.
fn has_manager(build: u32, revision: u32) -> bool {
    (build, revision) >= (22621, 2361)
}

fn settings_supported() -> bool {
    use windows_sys::w;
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let mut digits = [0u16; 16];
    let mut bytes = size_of_val(&digits) as u32;
    let mut revision = 0u32;
    let mut revision_size = size_of_val(&revision) as u32;
    unsafe {
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            digits.as_mut_ptr().cast(),
            &mut bytes,
        ) != 0
            || RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key,
                w!("UBR"),
                RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
                null_mut(),
                (&mut revision as *mut u32).cast(),
                &mut revision_size,
            ) != 0
        {
            return false;
        }
    }
    String::from_utf16_lossy(&digits)
        .trim_end_matches('\0')
        .parse()
        .is_ok_and(|build| has_manager(build, revision))
}

fn open_settings(hwnd: HWND) -> bool {
    unsafe {
        ShellExecuteW(
            hwnd,
            windows_sys::w!("open"),
            windows_sys::w!("ms-settings:passkeys"),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            > 32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_platform_availability_from_webauthn_support() {
        for (value, expected) in [
            (
                json!({"platform": true, "autofill": false}),
                (Status::Available, Some(false)),
            ),
            (
                json!({"platform": false, "autofill": true}),
                (Status::NoPlatform, Some(true)),
            ),
            (json!("insecure"), (Status::Insecure, None)),
            (json!("unsupported"), (Status::Unsupported, None)),
            (
                json!({"platform": "unknown", "autofill": true}),
                (Status::Unknown, Some(true)),
            ),
            (
                json!({"platform": "failed", "autofill": true}),
                (Status::Failed, Some(true)),
            ),
            (
                json!({"platform": true, "autofill": "failed"}),
                (Status::Available, None),
            ),
            (json!("true"), (Status::Failed, None)),
            (Value::Null, (Status::Failed, None)),
        ] {
            assert_eq!(classify(&json!({"result":{"value":value}})), expected);
        }
        assert_eq!(
            classify(
                &json!({"exceptionDetails": {}, "result":{"value":{"platform":true,"autofill":true}}})
            ),
            (Status::Failed, None)
        );
    }

    #[test]
    fn manager_requires_windows_passkey_update() {
        assert!(!has_manager(19045, 9999));
        assert!(!has_manager(22621, 2360));
        assert!(has_manager(22621, 2361));
        assert!(has_manager(26100, 1));
    }
}
