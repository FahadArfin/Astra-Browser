//! Profile controls for the native UI. Call on the WebView2 UI apartment.

use std::{cell::Cell, rc::Rc};
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler, ClearBrowsingDataCompletedHandler,
    GetCookiesCompletedHandler, GetNonDefaultPermissionSettingsCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, SetPermissionStateCompletedHandler,
};
use windows::{
    core::{w, Interface, Result, BOOL, HSTRING, PWSTR},
    Win32::Foundation::{E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_POINTER},
};

fn profile<T: Interface>(core: &ICoreWebView2) -> Result<T> {
    unsafe { core.cast::<ICoreWebView2_13>()?.Profile()?.cast() }
}

/// Refuse ambiguous targets, including wildcard permission patterns. Only an
/// exact origin shown by the native site controls may be changed.
fn site_origin(input: &str) -> Result<String> {
    let origin = model::navigation::origin(input);
    if origin.is_empty()
        || origin.contains('*')
        || input.strip_suffix('/').unwrap_or(input) != origin
    {
        return Err(E_INVALIDARG.into());
    }
    Ok(origin)
}

pub fn set_tracking(core: &ICoreWebView2, mode: &str) -> Result<()> {
    let level = match mode.to_ascii_lowercase().as_str() {
        "off" | "none" => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_NONE,
        "basic" => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BASIC,
        "balanced" => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED,
        "strict" => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT,
        _ => return Err(E_INVALIDARG.into()),
    };
    unsafe { profile::<ICoreWebView2Profile3>(core)?.SetPreferredTrackingPreventionLevel(level) }
}

type Completion<T> = Box<dyn FnOnce(Result<T>) -> Result<()>>;

// Dispatch can fail synchronously before WebView2 takes the handler. Deliver
// one result in either case, including a synchronous completion during dispatch.
fn dispatch<T>(
    cb: impl FnOnce(Result<T>) + 'static,
    start: impl FnOnce(Completion<T>) -> Result<()>,
) {
    let pending = Rc::new(Cell::new(Some(cb)));
    let completion = pending.clone();
    let started = start(Box::new(move |result| {
        if let Some(cb) = completion.take() {
            cb(result);
        }
        Ok(())
    }));
    if let Err(error) = started {
        if let Some(cb) = pending.take() {
            cb(Err(error));
        }
    }
}

fn change(cb: impl FnOnce(bool) + 'static, start: impl FnOnce(Completion<()>) -> Result<()>) {
    dispatch(move |result| cb(result.is_ok()), start);
}

/// Clear this engine profile's site data, cache and history. The native
/// browser's own history and download records are managed separately.
pub fn clear(core: &ICoreWebView2, cb: impl FnOnce(bool) + 'static) {
    let kinds = COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE
        | COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE
        | COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY
        | COREWEBVIEW2_BROWSING_DATA_KINDS_DOWNLOAD_HISTORY;
    change(cb, |done| {
        let profile = profile::<ICoreWebView2Profile2>(core)?;
        let handler = ClearBrowsingDataCompletedHandler::create(done);
        unsafe { profile.ClearBrowsingData(kinds, &handler) }
    });
}

pub(super) fn profile_name(private: bool) -> &'static str {
    if private {
        "AstraPrivate"
    } else {
        "Default"
    }
}

pub(super) fn regular_profile(core: &ICoreWebView2) -> Result<ICoreWebView2Profile> {
    checked_profile(core, false)
}

pub(super) fn checked_profile(
    core: &ICoreWebView2,
    expected_private: bool,
) -> Result<ICoreWebView2Profile> {
    let profile = unsafe { core.cast::<ICoreWebView2_13>()?.Profile()? };
    let mut private = BOOL::from(!expected_private);
    unsafe { profile.IsInPrivateModeEnabled(&mut private)? };
    if private.as_bool() != expected_private {
        return Err(E_ACCESSDENIED.into());
    }
    let name =
        unsafe { crate::read_page_text(|out| profile.ProfileName(out), String::from_utf16_lossy)? };
    if name != profile_name(expected_private) {
        return Err(E_ACCESSDENIED.into());
    }
    Ok(profile)
}

/// Change and verify WebView2's profile-wide Save/Update Password preference.
pub fn set_password_saving(core: &ICoreWebView2, enabled: bool) -> Result<()> {
    let profile = regular_profile(core)?.cast::<ICoreWebView2Profile6>()?;
    let mut actual = BOOL::from(!enabled);
    unsafe {
        profile.SetIsPasswordAutosaveEnabled(enabled)?;
        profile.IsPasswordAutosaveEnabled(&mut actual)?;
    }
    if actual.as_bool() != enabled {
        return Err(E_ACCESSDENIED.into());
    }
    Ok(())
}

/// Change and verify general form storage and autofill for a regular profile.
pub fn set_general_autofill(core: &ICoreWebView2, enabled: bool) -> Result<()> {
    let profile = regular_profile(core)?.cast::<ICoreWebView2Profile6>()?;
    let mut actual = BOOL::from(!enabled);
    unsafe {
        profile.SetIsGeneralAutofillEnabled(enabled)?;
        profile.IsGeneralAutofillEnabled(&mut actual)?;
    }
    if actual.as_bool() != enabled {
        return Err(E_ACCESSDENIED.into());
    }
    Ok(())
}

/// Ask WebView2 to remove its saved passwords from the supplied regular profile.
/// The only result is whether WebView2 reported success.
pub fn clear_saved_passwords(core: &ICoreWebView2, cb: impl FnOnce(bool) + 'static) {
    clear_regular_form_data(core, COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE, cb);
}

/// Clear general autofill form data without reading values or touching saved passwords.
pub fn clear_saved_autofill(core: &ICoreWebView2, cb: impl FnOnce(bool) + 'static) {
    clear_regular_form_data(core, COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL, cb);
}

fn clear_regular_form_data(
    core: &ICoreWebView2,
    kind: COREWEBVIEW2_BROWSING_DATA_KINDS,
    cb: impl FnOnce(bool) + 'static,
) {
    change(cb, |done| {
        let profile = regular_profile(core)?.cast::<ICoreWebView2Profile2>()?;
        let handler = ClearBrowsingDataCompletedHandler::create(done);
        unsafe { profile.ClearBrowsingData(kind, &handler) }
    });
}

#[derive(Clone, Copy)]
pub enum SiteStorage {
    LocalStorage,
    IndexedDb,
    CacheStorage,
    ServiceWorkers,
    FileSystems,
    Combined,
}

impl SiteStorage {
    fn params(self, origin: &str) -> Result<serde_json::Value> {
        // Never send "all". Cookies can be shared across schemes, ports and
        // subdomains, so they require their own selection and confirmation.
        let types = match self {
            Self::LocalStorage => "local_storage",
            Self::IndexedDb => "indexeddb",
            Self::CacheStorage => "cache_storage",
            Self::ServiceWorkers => "service_workers",
            Self::FileSystems => "file_systems",
            Self::Combined => "local_storage,indexeddb,cache_storage,service_workers,file_systems",
        };
        Ok(serde_json::json!({"origin": site_origin(origin)?, "storageTypes": types}))
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteStorageUsage {
    pub usage: f64,
    pub quota: f64,
    pub override_active: bool,
    pub usage_breakdown: Vec<StorageTypeUsage>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageTypeUsage {
    pub storage_type: String,
    pub usage: f64,
}

fn parse_storage_usage(body: &str) -> Result<SiteStorageUsage> {
    let data: SiteStorageUsage = serde_json::from_str(body).map_err(|_| E_FAIL)?;
    let mut byte_counts = [data.usage, data.quota]
        .into_iter()
        .chain(data.usage_breakdown.iter().map(|entry| entry.usage));
    if !byte_counts.all(|bytes| bytes.is_finite() && bytes >= 0.0) {
        return Err(E_FAIL.into());
    }
    Ok(data)
}

fn current_storage_origin(core: &ICoreWebView2, origin: &str) -> Result<String> {
    let origin = site_origin(origin)?;
    let mut raw = PWSTR::null();
    let status = unsafe { core.Source(&mut raw) };
    let source = take_pwstr(raw);
    status?;
    if model::navigation::origin(&source) != origin {
        return Err(E_INVALIDARG.into());
    }
    Ok(origin)
}

/// Read the engine's quota accounting for this exact first-party origin.
pub fn site_storage_usage(
    core: &ICoreWebView2,
    origin: &str,
    cb: impl FnOnce(Option<SiteStorageUsage>) + 'static,
) {
    dispatch(
        move |result| cb(result.ok()),
        |done| {
            let params = serde_json::json!({"origin": current_storage_origin(core, origin)?});
            let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                move |status, body| done(status.and_then(|()| parse_storage_usage(&body))),
            ));
            unsafe {
                core.CallDevToolsProtocolMethod(
                    w!("Storage.getUsageAndQuota"),
                    &HSTRING::from(params.to_string()),
                    &handler,
                )
            }
        },
    );
}

pub fn clear_site(core: &ICoreWebView2, origin: &str, cb: impl FnOnce(bool) + 'static) {
    clear_storage(core, origin, SiteStorage::Combined, cb);
}

/// Never fall back to clearing an entire profile when a site cannot be cleared.
pub fn clear_storage(
    core: &ICoreWebView2,
    origin: &str,
    storage: SiteStorage,
    cb: impl FnOnce(bool) + 'static,
) {
    change(cb, |done| {
        let params = storage.params(&current_storage_origin(core, origin)?)?;
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
                done(result)
            }));
        unsafe {
            core.CallDevToolsProtocolMethod(
                w!("Storage.clearDataForOrigin"),
                &HSTRING::from(params.to_string()),
                &handler,
            )
        }
    });
}

fn session_cookie_matches(host: &str, domain: &str, session: bool) -> bool {
    session && !domain.is_empty() && !domain.starts_with('.') && host.eq_ignore_ascii_case(domain)
}

pub struct PageCookieList {
    pub manager: ICoreWebView2CookieManager,
    pub list: ICoreWebView2CookieList,
    pub host: String,
}

/// Query only an exact page URL in its own profile. An empty URI would list
/// cookies across the whole profile, so invalid page URLs fail before dispatch.
pub fn page_cookies(
    core: &ICoreWebView2,
    source: &str,
    cb: impl FnOnce(Result<PageCookieList>) + 'static,
) {
    dispatch(cb, |done| {
        let mut uri = model::navigation::web_url(source).ok_or(E_INVALIDARG)?;
        site_origin(&uri.origin().ascii_serialization())?;
        uri.set_query(None);
        uri.set_fragment(None);
        let host = uri.host_str().ok_or(E_INVALIDARG)?.to_owned();
        let manager = unsafe { profile::<ICoreWebView2Profile5>(core)?.CookieManager()? };
        let active_manager = manager.clone();
        let handler = GetCookiesCompletedHandler::create(Box::new(move |status, list| {
            done(status.and_then(|()| {
                Ok(PageCookieList {
                    manager: active_manager,
                    list: list.ok_or(E_POINTER)?,
                    host,
                })
            }))
        }));
        unsafe { manager.GetCookies(&HSTRING::from(uri.as_str()), &handler) }
    });
}

/// WebView2 offers no atomic "delete only if still a session cookie".
/// Return just a count and host. Never retain a handle for bulk deletion.
pub fn page_session_cookie_count(
    core: &ICoreWebView2,
    source: &str,
    cb: impl FnOnce(Option<(String, u32)>) + 'static,
) {
    page_cookies(core, source, move |result| {
        let summary = result.and_then(|PageCookieList { list, host, .. }| {
            let mut count = 0;
            unsafe { list.Count(&mut count)? };
            let mut matches = 0;
            for index in 0..count {
                let cookie = unsafe { list.GetValueAtIndex(index)? };
                let mut raw = PWSTR::null();
                let result = unsafe { cookie.Domain(&mut raw) };
                let domain = take_pwstr(raw);
                result?;
                let mut session = BOOL::default();
                unsafe { cookie.IsSession(&mut session)? };
                if session_cookie_matches(&host, &domain, session.as_bool()) {
                    matches += 1;
                }
            }
            Ok((host, matches))
        });
        cb(summary.ok());
    });
}

const KINDS: &[(&str, COREWEBVIEW2_PERMISSION_KIND)] = &[
    ("Camera", COREWEBVIEW2_PERMISSION_KIND_CAMERA),
    ("Microphone", COREWEBVIEW2_PERMISSION_KIND_MICROPHONE),
    ("Location", COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION),
    ("Notifications", COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS),
    ("Autoplay", COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY),
    ("Clipboard", COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ),
];

fn permission_kind(name: &str) -> Result<COREWEBVIEW2_PERMISSION_KIND> {
    let name = match name.to_ascii_lowercase().as_str() {
        "geolocation" => "Location",
        "clipboard read" => "Clipboard",
        _ => name,
    };
    KINDS
        .iter()
        .find(|(label, _)| label.eq_ignore_ascii_case(name))
        .map(|&(_, kind)| kind)
        .ok_or_else(|| E_INVALIDARG.into())
}

fn permission_state(choice: &str) -> Result<COREWEBVIEW2_PERMISSION_STATE> {
    match choice.to_ascii_lowercase().as_str() {
        "reset" | "ask" | "default" => Ok(COREWEBVIEW2_PERMISSION_STATE_DEFAULT),
        "allow" => Ok(COREWEBVIEW2_PERMISSION_STATE_ALLOW),
        "deny" | "block" => Ok(COREWEBVIEW2_PERMISSION_STATE_DENY),
        _ => Err(E_INVALIDARG.into()),
    }
}

fn site_decisions(
    settings: ICoreWebView2PermissionSettingCollectionView,
    origin: &str,
) -> Result<Vec<(String, String)>> {
    let mut decisions = Vec::new();
    let mut count = 0;
    unsafe {
        settings.Count(&mut count)?;
        for i in 0..count {
            let setting = settings.GetValueAtIndex(i)?;
            let mut raw = PWSTR::null();
            let read = setting.PermissionOrigin(&mut raw);
            let site = take_pwstr(raw);
            read?;
            if site.strip_suffix('/').unwrap_or(&site) != origin {
                continue;
            }
            let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
            setting.PermissionKind(&mut kind)?;
            let Some(&(name, _)) = KINDS.iter().find(|(_, value)| *value == kind) else {
                continue;
            };
            let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
            setting.PermissionState(&mut state)?;
            let choice = match state {
                COREWEBVIEW2_PERMISSION_STATE_ALLOW => "Allow",
                COREWEBVIEW2_PERMISSION_STATE_DENY => "Deny",
                _ => continue,
            };
            decisions.push((name.to_owned(), choice.to_owned()));
        }
    }
    Ok(decisions)
}

/// Return only stored decisions for this origin. None indicates a read failure,
/// while Some with no entries means all supported permissions use defaults.
pub fn permissions(
    core: &ICoreWebView2,
    origin: &str,
    cb: impl FnOnce(Option<Vec<(String, String)>>) + 'static,
) {
    dispatch(
        move |result| cb(result.ok()),
        |done| {
            let origin = site_origin(origin)?;
            let profile = profile::<ICoreWebView2Profile4>(core)?;
            let handler = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
                move |result, settings| {
                    done(result.and_then(|()| site_decisions(settings.ok_or(E_POINTER)?, &origin)))
                },
            ));
            unsafe { profile.GetNonDefaultPermissionSettings(&handler) }
        },
    );
}

/// Changes a stored site decision. Reset returns control to WebView2 prompts.
pub fn permission(
    core: &ICoreWebView2,
    origin: &str,
    kind: &str,
    choice: &str,
    cb: impl FnOnce(bool) + 'static,
) {
    change(cb, |done| {
        let origin = site_origin(origin)?;
        let kind = permission_kind(kind)?;
        let state = permission_state(choice)?;
        let profile = profile::<ICoreWebView2Profile4>(core)?;
        let handler = SetPermissionStateCompletedHandler::create(done);
        unsafe { profile.SetPermissionState(kind, &HSTRING::from(origin), state, &handler) }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_scope_excludes_cookies_and_preserves_the_origin_port() {
        use SiteStorage::*;
        let origin = "https://example.org:8443";
        for (scope, expected) in [
            (LocalStorage, "local_storage"),
            (IndexedDb, "indexeddb"),
            (CacheStorage, "cache_storage"),
            (ServiceWorkers, "service_workers"),
            (FileSystems, "file_systems"),
            (
                Combined,
                "local_storage,indexeddb,cache_storage,service_workers,file_systems",
            ),
        ] {
            assert_eq!(
                scope.params(origin).unwrap(),
                serde_json::json!({"origin": origin, "storageTypes": expected})
            );
            assert!(scope.params("https://*.example.org").is_err());
            assert!(scope.params("https://example.org/path").is_err());
        }
    }

    #[test]
    fn session_count_excludes_shared_domains_other_hosts_and_persistent_cookies() {
        let host = "shop.example.org";
        assert!(session_cookie_matches(host, "SHOP.example.org", true));
        assert!(!session_cookie_matches(host, host, false));
        for domain in [
            "",
            ".shop.example.org",
            ".example.org",
            "example.org",
            "a.shop.example.org",
            "shop.example.org.evil",
        ] {
            assert!(!session_cookie_matches(host, domain, true), "{domain}");
        }
    }

    #[test]
    fn only_known_permissions_and_explicit_decisions_are_accepted() {
        for &(label, kind) in KINDS {
            assert_eq!(permission_kind(label).unwrap(), kind);
        }
        assert!(permission_kind("All").is_err());
        assert!(permission_kind("Screen capture").is_err());
        assert!(permission_state("").is_err());
        assert!(permission_state("Allow once").is_err());
        assert_eq!(
            permission_state("Allow").unwrap(),
            COREWEBVIEW2_PERMISSION_STATE_ALLOW
        );
        assert_eq!(
            permission_state("Deny").unwrap(),
            COREWEBVIEW2_PERMISSION_STATE_DENY
        );
        assert_eq!(
            permission_state("Reset").unwrap(),
            COREWEBVIEW2_PERMISSION_STATE_DEFAULT
        );
    }

    #[test]
    fn site_changes_only_accept_exact_web_origins() {
        for origin in ["https://example.org", "http://[::1]:8080"] {
            assert_eq!(site_origin(origin).unwrap(), origin);
            assert_eq!(site_origin(&format!("{origin}/")).unwrap(), origin);
        }
        for origin in [
            "",
            "null",
            "file:///example",
            "blob:https://example.org/id",
            "https://*.example.org",
            "https://a.example@b.example",
            "https://a.example/path",
            "https://a.example?x",
            "https://a.example\0",
        ] {
            assert!(site_origin(origin).is_err(), "{origin:?}");
        }
    }

    #[test]
    fn dispatch_failure_and_completion_are_mutually_exclusive() {
        let calls = Rc::new(Cell::new(0));
        let counter = calls.clone();
        change(
            move |ok| {
                assert!(!ok);
                counter.set(counter.get() + 1);
            },
            |_| Err(E_INVALIDARG.into()),
        );
        assert_eq!(calls.get(), 1);
        let counter = calls.clone();
        change(
            move |ok| {
                assert!(ok);
                counter.set(counter.get() + 1);
            },
            |done| {
                done(Ok(()))?;
                Err(E_INVALIDARG.into())
            },
        );
        assert_eq!(calls.get(), 2);
    }
}
