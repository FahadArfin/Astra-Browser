//! Native site controls for the current tab and its WebView2 document when available.

mod cookies;
mod credentials;
mod engine_choice;
mod passkeys;
mod popup;
mod preferences;

pub(crate) use credentials::{
    report_saved_autofill_cleanup, report_saved_password_cleanup, show_address_autofill,
    show_profile as show_password_managers, status_report as password_status_report,
    AutofillPreference, PasswordManagerAction, PreferenceState, ProfileOptions,
    STATUS_TITLE as PASSWORD_STATUS_TITLE,
};
pub(crate) use engine_choice::{show_without_webview, EnginePreference, UnobservedSite};
pub(crate) use preferences::{SiteSetting, SiteSettings};

use std::rc::Rc;

use engine::{
    privacy::{self, SiteStorage, SiteStorageUsage},
    tools, DocumentStamp,
};
use model::navigation;
use ui::dialog::{confirm, info, pick, pick_with_selection, report};
use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::ICoreWebView2};
use windows::core::PWSTR;
use windows_sys::Win32::{
    Foundation::HWND,
    Globalization::{GetStringTypeW, C2_ARABICNUMBER, C2_RIGHTTOLEFT, CT_CTYPE2},
    UI::WindowsAndMessaging::IsWindow,
};

type Post = Rc<dyn Fn(Box<dyn FnOnce()>)>;

const CERTIFICATE_ERROR_TITLE: &str = "Most recent blocked certificate request";
const COMPATIBILITY_TITLE: &str = "Compatibility mode";

pub(crate) fn show_connection_failure(hwnd: HWND, failure: engine::ConnectionFailure) {
    use engine::ConnectionFailure;

    let (title, guidance) = match failure {
        ConnectionFailure::Disconnected => (
            "Internet connection lost",
            "Check Wi-Fi, Ethernet and airplane mode in Windows Settings → Network & internet. \
             If you joined a public network, check whether it requires you to sign in.",
        ),
        ConnectionFailure::NameNotResolved => (
            "Website address could not be resolved",
            "Check the spelling in the address bar and open another website. If several addresses \
             fail, check your network connection and DNS settings.",
        ),
        ConnectionFailure::TimedOut => (
            "Connection timed out",
            "Open another website to check whether the delay affects your connection. If only this \
             site is affected, give it a few minutes before opening it again.",
        ),
        ConnectionFailure::Unreachable => (
            "Website could not be reached",
            "Check the address and open another website. If this is an internal site, connect to the \
             network or VPN you normally use to reach it.",
        ),
        ConnectionFailure::Interrupted => (
            "Connection was interrupted",
            "Check whether your Wi-Fi or VPN connection just changed. If the page was submitting a \
             form or payment, check whether it went through before submitting it again.",
        ),
    };
    info(hwnd, title, guidance);
}

fn site_address_details(source: &str) -> Option<String> {
    // Use the same strict origin policy as permissions and storage.
    let address = navigation::web_url(source)?;
    let origin = address.origin().ascii_serialization();
    let host = address.host_str()?;
    let scheme = address.scheme().to_ascii_uppercase();
    let port = address.port_or_known_default()?;
    let port_kind = if address.port().is_some() {
        "non-default"
    } else {
        "default"
    };
    let mut details = format!(
        "Origin · {origin}\nASCII host · {host}\nScheme · {scheme}\nPort · {port} ({port_kind})"
    );
    if let Some(domain) = address.domain() {
        if domain.split('.').any(|label| label.starts_with("xn--")) {
            details.push_str(
                "\n\nThis internationalized name can resemble another domain. Compare the ASCII host.",
            );
            let unicode = url::quirks::domain_to_unicode(domain);
            if unicode.is_ascii() || url::quirks::domain_to_ascii(&unicode) != domain {
                details.push_str("\nUnicode spelling could not be confirmed.");
            } else if unicode_display_needs_escaping(&unicode) {
                let escaped = unicode.escape_default();
                details.push_str(&format!(
                    "\nUnicode spelling in code points · {escaped}\nEscapes keep the label order visible."
                ));
            } else {
                details.push_str(&format!("\nUnicode spelling · {unicode}"));
            }
        }
        if domain.ends_with('.') {
            details.push_str("\n\nThe final dot is part of this origin's host spelling.");
        }
    }
    Some(details)
}

fn unicode_display_needs_escaping(host: &str) -> bool {
    if host.chars().any(|character| {
        character.len_utf16() > 1
            || !(character.is_alphanumeric() || matches!(character, '-' | '.'))
    }) {
        return true;
    }
    let wide: Vec<u16> = host.encode_utf16().collect();
    let Ok(length) = i32::try_from(wide.len()) else {
        return true;
    };
    let mut types = vec![0u16; wide.len()];
    // GetStringTypeW writes one classification per UTF-16 code unit.
    let classified =
        unsafe { GetStringTypeW(CT_CTYPE2, wide.as_ptr(), length, types.as_mut_ptr()) };
    classified == 0
        || types
            .iter()
            .any(|&kind| matches!(u32::from(kind), C2_RIGHTTOLEFT | C2_ARABICNUMBER))
}

const STORAGE: &[(SiteStorage, &str)] = &[
    (SiteStorage::LocalStorage, "Local storage"),
    (SiteStorage::IndexedDb, "IndexedDB databases"),
    (SiteStorage::CacheStorage, "Cache Storage"),
    (SiteStorage::ServiceWorkers, "Service worker registrations"),
    (SiteStorage::FileSystems, "Origin-private files"),
    (
        SiteStorage::Combined,
        "Local storage, IndexedDB, Cache Storage, service workers and origin-private files",
    ),
];

fn storage_size(bytes: f64) -> String {
    if bytes < 1024.0 {
        return format!("{bytes:.0} B");
    }
    let mut size = bytes / 1024.0;
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB"] {
        if size < 1024.0 {
            return format!("{size:.1} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.1} EiB")
}

fn storage_total(usage: &SiteStorageUsage) -> String {
    format!(
        "{} used · {} quota",
        storage_size(usage.usage),
        storage_size(usage.quota)
    )
}

fn storage_details(usage: &SiteStorageUsage) -> String {
    let mut lines = vec![storage_total(usage)];
    if usage.override_active {
        lines.push("A quota override is active.".into());
    }
    for entry in &usage.usage_breakdown {
        let label = match entry.storage_type.as_str() {
            "file_systems" => "Origin-private files",
            "indexeddb" => "IndexedDB",
            "cache_storage" => "Cache Storage",
            "service_workers" => "Service worker data",
            "local_storage" => "Local storage",
            "cookies" => "Cookies",
            "shader_cache" => "Shader cache",
            "websql" => "Web SQL",
            "storage_buckets" => "Storage buckets",
            _ => "Other storage",
        };
        lines.push(format!("{label} · {}", storage_size(entry.usage)));
    }
    if usage.usage_breakdown.is_empty() {
        lines.push("Per-type usage unavailable.".into());
    }
    lines.push(
        "\nWebView2 estimates for quota-managed storage in this site's first-party context.".into(),
    );
    lines.join("\n")
}

const KINDS: &[&str] = &[
    "Camera",
    "Microphone",
    "Location",
    "Notifications",
    "Clipboard",
];
const CALL_DEVICES: &[&str] = &["Camera", "Microphone"];

fn permission_label(kind: &str) -> &str {
    match kind {
        "Clipboard" => "Clipboard reads",
        _ => kind,
    }
}

fn permission_default(kind: &str) -> &'static str {
    match kind {
        "Autoplay" => "Default",
        _ => "Ask",
    }
}

fn permission_status(states: Option<&[(String, String)]>, kind: &str) -> &'static str {
    let Some(states) = states else {
        return "Status unavailable";
    };
    match states
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(kind))
        .map(|(_, value)| value.as_str())
    {
        None => permission_default(kind),
        Some("Deny") => "Block",
        Some("Allow") => "Allow",
        Some(_) => "Status unavailable",
    }
}

fn permission_summary(kinds: &[&str], choice: &str, states: Option<&[(String, String)]>) -> String {
    let mut rows = Vec::new();
    for kind in kinds {
        let actual = permission_status(states, kind);
        let kind = permission_label(kind);
        if actual == choice {
            rows.push(format!("{kind} · {actual}"));
        } else {
            rows.push(format!("{kind} · {actual} (could not confirm {choice})"));
        }
    }
    rows.join("\n")
}

#[derive(Clone)]
pub(crate) struct Compatibility {
    pub enabled: bool,
    pub document: DocumentStamp,
    pub set_enabled: Rc<dyn Fn(bool, DocumentStamp)>,
}

pub(crate) struct SitePreferences {
    pub share_blocked: Option<bool>,
    pub set_share_blocked: Rc<dyn Fn(bool)>,
    pub compatibility: Option<Compatibility>,
    pub settings: Option<SiteSettings>,
    pub open_history: Option<Rc<dyn Fn(String)>>,
    pub engine: Option<EnginePreference>,
}

#[derive(Clone)]
struct Site {
    hwnd: HWND,
    core: ICoreWebView2,
    origin: String,
    post: Post,
    share_blocked: Option<bool>,
    document: Option<DocumentStamp>,
    set_share_blocked: Rc<dyn Fn(bool)>,
    compatibility: Option<Compatibility>,
    settings: Option<SiteSettings>,
    open_history: Option<Rc<dyn Fn(String)>>,
    engine: Option<EnginePreference>,
}

impl Site {
    // WebView2 callbacks must unwind before opening a modal native dialog.
    fn defer(&self, run: impl FnOnce(Self) + 'static) {
        let site = self.clone();
        (self.post)(Box::new(move || {
            if unsafe { IsWindow(site.hwnd) } != 0 {
                run(site);
            }
        }));
    }

    fn source(&self) -> Option<String> {
        let mut source = PWSTR::null();
        let result = unsafe { self.core.Source(&mut source) };
        let source = take_pwstr(source);
        result.ok().map(|_| source)
    }

    fn source_at_origin(&self) -> Option<String> {
        self.source()
            .filter(|source| navigation::origin(source) == self.origin)
    }

    fn checked_source(&self) -> Option<String> {
        let source = self.source_at_origin();
        if source.is_none() {
            self.show_changed();
        }
        source
    }

    fn show_changed(&self) {
        info(
            self.hwnd,
            "Site information",
            "The site changed. Open Site information again.",
        );
    }

    fn menu(self) {
        use popup::{AvailableActions, Page, SiteAction};

        let mut page = Page::Overview;
        let address = navigation::web_url(&self.origin);
        loop {
            let observed_address = address
                .as_ref()
                .filter(|_| self.source_at_origin().is_some());
            let has_certificate_error =
                engine::security::last_certificate_error(&self.core).is_some();
            // A canceled TLS navigation can leave WebView2 on the previous document.
            // The tab's blocked-request report is scoped separately from page controls.
            if !self.origin.is_empty()
                && observed_address.is_none()
                && !has_certificate_error
                && self.engine.is_none()
            {
                return self.show_changed();
            }
            let Some(anchor) = popup::anchor(self.hwnd) else {
                return;
            };
            let unobserved = (observed_address.is_none() && !self.origin.is_empty())
                .then_some(UnobservedSite::WebView2Unavailable);
            let Some(action) = popup::show(
                self.hwnd,
                anchor,
                page,
                &self.origin,
                address.as_ref(),
                AvailableActions {
                    certificate_error: has_certificate_error,
                    compatibility_mode: self.compatibility.as_ref().map(|mode| mode.enabled),
                    settings: self.settings.is_some(),
                    history: self.open_history.is_some(),
                    engine: self.engine.as_ref().map(|engine| engine.current),
                    unobserved,
                },
            ) else {
                return;
            };
            if !matches!(action, SiteAction::Engine(_) | SiteAction::CertificateError)
                && (observed_address.is_none() || self.checked_source().is_none())
            {
                return;
            }
            page = match action {
                SiteAction::Back => Page::Overview,
                SiteAction::CookiesAndData => Page::CookiesAndData,
                SiteAction::More => Page::More,
                SiteAction::History => {
                    if let Some(open) = self.open_history {
                        open(self.origin);
                    }
                    return;
                }
                SiteAction::Connection => return self.connection(false),
                SiteAction::Certificate => return self.connection(true),
                SiteAction::Permissions => return self.permissions(),
                SiteAction::Settings => return self.site_settings(),
                SiteAction::Cookies => return cookies::show(self),
                SiteAction::Storage => return self.storage(),
                SiteAction::Passkeys => return passkeys::show(self),
                SiteAction::Credentials => return credentials::show(&self),
                SiteAction::Address => return self.site_address(),
                SiteAction::SmartScreen => return self.reputation(),
                SiteAction::CertificateError => return self.show_certificate_error(),
                SiteAction::CompatibilityMode(enabled) => return self.set_compatibility(!enabled),
                SiteAction::Engine(_) => {
                    if let Some(engine) = &self.engine {
                        engine.choose(self.hwnd, &self.origin);
                    }
                    return;
                }
            };
        }
    }

    fn set_compatibility(&self, enabled: bool) {
        let Some(mode) = &self.compatibility else {
            return;
        };
        if !mode.document.is_current() {
            return self.show_changed();
        }
        let prompt = if enabled {
            format!(
                "Turn on compatibility mode for {} and reload this tab?\n\n\
                 Astra relaxes ad, tracker, and preview artwork filtering for page requests. \
                 It also pauses automatic tab sleep and automatic opening in the native video player.",
                self.origin
            )
        } else {
            format!(
                "Turn off compatibility mode for {} and reload this tab with your usual settings?",
                self.origin
            )
        };
        if confirm(self.hwnd, COMPATIBILITY_TITLE, &prompt) && self.checked_source().is_some() {
            if !mode.document.is_current() {
                return self.show_changed();
            }
            (mode.set_enabled)(enabled, mode.document.clone());
        }
    }

    fn show_certificate_error(&self) {
        let report = engine::security::last_certificate_error(&self.core);
        info(
            self.hwnd,
            CERTIFICATE_ERROR_TITLE,
            report
                .as_deref()
                .unwrap_or("There is no recent blocked certificate request."),
        );
    }

    fn site_address(&self) {
        if let Some(source) = self.checked_source() {
            let details = site_address_details(&source);
            info(
                self.hwnd,
                "Site address",
                details
                    .as_deref()
                    .unwrap_or("Site address details are unavailable."),
            );
        }
    }

    fn reputation(self) {
        let status = match engine::reputation_checks_required(&self.core) {
            Ok(true) => "This tab requires SmartScreen reputation checks.",
            Ok(false) => "This tab does not require SmartScreen reputation checks.",
            Err(_) => "Astra could not read this tab’s SmartScreen setting.",
        };
        if self.checked_source().is_none() {
            return;
        }
        info(
            self.hwnd,
            "Phishing and malware protection",
            &format!(
                "{}\n\n{status} Windows can override this setting. Astra cannot confirm \
                 whether SmartScreen checked this page or whether it is safe.\n\n\
                 Microsoft Defender SmartScreen helps detect phishing and malware. It sends \
                 information about sites and downloads it checks to Microsoft.",
                self.origin
            ),
        );
    }

    fn permissions(self) {
        if self.checked_source().is_none() {
            return;
        }
        let app = self.clone();
        privacy::permissions(&self.core, &self.origin, move |states| {
            app.defer(move |site| site.choose_permission(states));
        });
    }

    fn choose_permission(self, states: Option<Vec<(String, String)>>) {
        if self.checked_source().is_none() {
            return;
        }
        let mut rows: Vec<_> = KINDS
            .iter()
            .map(|kind| {
                let state = permission_status(states.as_deref(), kind);
                format!("{} · {state}", permission_label(kind))
            })
            .collect();
        let sharing = match self.share_blocked {
            Some(_) if engine::View::screen_sharing_paused() => "Paused for all sites",
            Some(true) => "Block",
            Some(false) => "Ask",
            None => "Unavailable",
        };
        rows.push(format!("Screen sharing · {sharing}"));
        if self.share_blocked.is_some() {
            rows.push("Block all listed permissions…".into());
        }
        let reset_devices = CALL_DEVICES.iter().any(|kind| {
            matches!(
                permission_status(states.as_deref(), kind),
                "Allow" | "Block"
            )
        });
        let reset_index = rows.len();
        if reset_devices {
            rows.push("Reset camera and microphone to Ask…".into());
        }
        let help_index = rows.len();
        rows.push("Troubleshoot calls and screen sharing".into());
        let title = format!("Site permissions · {}", self.origin);
        let Some(index) = pick(self.hwnd, &title, &rows) else {
            return;
        };
        if index == KINDS.len() {
            return self.screen_sharing();
        }
        if index == KINDS.len() + 1 && self.share_blocked.is_some() {
            let prompt = format!(
                "Block camera, microphone, location, notifications, clipboard reads and new \
                 screen sharing requests for {} in this profile?\n\nThis replaces saved \
                 decisions. Active streams may continue. Some settings may fail to update.",
                self.origin
            );
            if self.checked_source().is_some()
                && confirm(self.hwnd, "Block all listed permissions", &prompt)
                && self.checked_source().is_some()
            {
                (self.set_share_blocked)(true);
                self.apply_permissions(KINDS, "Block", 0, None);
            }
            return;
        }
        if reset_devices && index == reset_index {
            let prompt = format!(
                "Reset camera and microphone permissions for {} in this profile?\n\n\
                 This clears saved choices so the site can ask again. Try the camera or \
                 microphone again from the meeting’s pre-join screen.",
                self.origin
            );
            if self.checked_source().is_some()
                && confirm(self.hwnd, "Reset call permissions", &prompt)
                && self.checked_source().is_some()
            {
                self.apply_permissions(CALL_DEVICES, "Ask", 0, None);
            }
            return;
        }
        if index == help_index {
            if self.checked_source().is_some() {
                info(
                    self.hwnd,
                    "Troubleshoot calls and screen sharing",
                    &format!(
                        "{}\n\nFor Google Meet, Microsoft Teams and other web calls, open the \
                         meeting in its own tab. If Camera or Microphone is set to Block, \
                         change it to Ask and retry from the meeting’s pre-join screen. Check \
                         the selected device in the meeting and its access in Windows Settings \
                         under Privacy & security. In Teams, also check App permissions if \
                         the Teams app asks for device access.\n\nFor screen sharing, set Screen \
                         sharing to Ask and resume requests if paused. Choose Share from the \
                         meeting, then select what to share in the picker.",
                        self.origin
                    ),
                );
            }
            return;
        }
        let Some(kinds) = KINDS.get(index..=index) else {
            return;
        };
        self.choose_permission_value(kinds, states.as_deref(), None);
    }

    fn choose_permission_value(
        self,
        kinds: &'static [&'static str],
        states: Option<&[(String, String)]>,
        document: Option<DocumentStamp>,
    ) {
        let values = [permission_default(kinds[0]), "Block", "Allow"];
        let labels = values.map(|value| {
            let label = if value == "Default" {
                "Use browser default"
            } else {
                value
            };
            format!("{label} · {}", self.origin)
        });
        let title = format!("{} permission", permission_label(kinds[0]));
        let current = permission_status(states, kinds[0]);
        let selected = values.iter().position(|&value| value == current);
        let Some(&choice) = pick_with_selection(self.hwnd, &title, &labels, selected)
            .and_then(|index| values.get(index))
        else {
            return;
        };
        self.apply_permissions(kinds, choice, 0, document);
    }

    fn apply_permissions(
        self,
        kinds: &'static [&'static str],
        choice: &'static str,
        next: usize,
        document: Option<DocumentStamp>,
    ) {
        let app = self.clone();
        if let Some(kind) = kinds.get(next) {
            if self
                .source()
                .is_none_or(|source| navigation::origin(&source) != self.origin)
                || document.as_ref().is_some_and(|stamp| !stamp.is_current())
            {
                let message = format!(
                    "{}\n\nThe site changed. Astra stopped applying settings. \
                     Review any earlier changes in Site permissions.",
                    self.origin
                );
                info(self.hwnd, "Site permissions", &message);
                return;
            }
            // Continue through independent failures, then report each setting
            // from the profile. A successful dispatch alone proves no change.
            privacy::permission(&self.core, &self.origin, kind, choice, move |_| {
                app.defer(move |site| site.apply_permissions(kinds, choice, next + 1, document));
            });
            return;
        }
        privacy::permissions(&self.core, &self.origin, move |states| {
            app.defer(move |site| {
                let mut result = permission_summary(kinds, choice, states.as_deref());
                if kinds == KINDS {
                    result.push_str("\nScreen sharing · Block requested separately. Reopen Site permissions to check.");
                }
                info(
                    site.hwnd,
                    "Site permissions",
                    &format!("{}\n\n{result}", site.origin),
                );
            });
        });
    }

    fn screen_sharing(self) {
        const TITLE: &str = "Screen sharing permission";
        if self.checked_source().is_none() {
            return;
        }
        let Some(blocked) = self.share_blocked else {
            info(
                self.hwnd,
                TITLE,
                "Screen sharing controls are unavailable in this WebView2 runtime.",
            );
            return;
        };
        // Keep the current setting first. Ask preserves the native picker for
        // each request. No choice can grant capture without a user prompt.
        let options = [blocked, !blocked];
        let paused = engine::View::screen_sharing_paused();
        let mut rows = Vec::from(options.map(|block| {
            let label = if block { "Block" } else { "Ask" };
            let suffix = if paused { " (when resumed)" } else { "" };
            format!("{label} · {}{suffix}", self.origin)
        }));
        rows.push(if paused {
            "Resume using site settings for all sites…".into()
        } else {
            "Pause new requests for all sites until exit…".into()
        });
        rows.push("How screen sharing works".into());
        let Some(index) = pick(self.hwnd, TITLE, &rows) else {
            return;
        };
        if self.checked_source().is_none() {
            return;
        }
        if let Some(&block) = options.get(index) {
            if block != blocked {
                (self.set_share_blocked)(block);
            }
        } else if index == options.len() {
            let prompt = if paused {
                "Resume using saved site settings in this Astra session?\n\n\
                 Blocked sites stay blocked. Sites set to Ask can open the screen picker."
            } else {
                "Pause new screen sharing requests for all sites until you resume or exit Astra?\n\n\
                 This applies to tabs with screen sharing controls in this Astra session. \
                 Existing shares and open pickers may continue. Saved settings stay unchanged."
            };
            if confirm(self.hwnd, TITLE, prompt) && self.checked_source().is_some() {
                engine::View::pause_screen_sharing_requests(!paused);
            }
        } else {
            info(
                self.hwnd,
                TITLE,
                "Ask lets the main page open WebView2’s picker. You choose what to share each time. \
                 Astra blocks requests from embedded pages.\n\n\
                 Block and Pause prevent new requests. To end an active share, stop sharing \
                 in the meeting or close the sharing tab.",
            );
        }
    }

    fn storage(self) {
        if self.checked_source().is_none() {
            return;
        }
        let app = self.clone();
        privacy::site_storage_usage(&self.core, &self.origin, move |usage| {
            app.defer(move |site| site.storage_actions(usage));
        });
    }

    fn storage_actions(self, usage: Option<SiteStorageUsage>) {
        let Some(source) = self.checked_source() else {
            return;
        };
        let usage_row = match &usage {
            Some(usage) => format!("Usage details · {}", storage_total(usage)),
            None => "Usage details · unavailable".into(),
        };
        let mut rows = vec![usage_row];
        rows.extend(STORAGE.iter().map(|(scope, label)| match scope {
            SiteStorage::Combined => "Clear listed storage types…".into(),
            _ => format!("Clear {label}…"),
        }));
        let session_index = rows.len();
        rows.push("Count session cookies for this page · host only".into());
        let cookies_index = rows.len();
        rows.push("Review individual cookies · includes shared domains".into());
        let title = format!("Site data and storage · {}", self.origin);
        let Some(index) = pick(self.hwnd, &title, &rows) else {
            return;
        };
        if self.source().as_deref() != Some(source.as_str()) {
            self.show_changed();
            return;
        }
        if index == 0 {
            let details = match usage {
                Some(usage) => storage_details(&usage),
                None => "WebView2 could not report storage usage and quota for this origin.".into(),
            };
            report(
                self.hwnd,
                "Storage usage",
                &format!("{}\n\n{details}", self.origin),
            );
            return;
        }
        if index == session_index {
            let app = self.clone();
            let expected = source.clone();
            privacy::page_session_cookie_count(&self.core, &source, move |summary| {
                app.defer(move |site| site.show_session_count(&expected, summary));
            });
            return;
        }
        if index == cookies_index {
            return cookies::show(self);
        }
        let Some(&(scope, label)) = STORAGE.get(index - 1) else {
            return;
        };
        let prompt = format!(
            "Clear the following first-party storage for {}?\n\n{label}\n\nThis can affect other tabs \
             for the same origin in this profile and may sign you out.",
            self.origin
        );
        if !confirm(self.hwnd, "Clear site data", &prompt) || self.checked_source().is_none() {
            return;
        }

        let app = self.clone();
        privacy::clear_storage(&self.core, &self.origin, scope, move |ok| {
            app.defer(move |site| site.storage_cleared(label, ok));
        });
    }

    fn storage_cleared(self, label: &'static str, ok: bool) {
        const TITLE: &str = "Clear site data";
        if self.checked_source().is_none() {
            return;
        }
        if !ok {
            info(
                self.hwnd,
                TITLE,
                &format!(
                    "{}\n\n{label}\n\nCould not clear the selected data.",
                    self.origin
                ),
            );
            return;
        }
        let app = self.clone();
        privacy::site_storage_usage(&self.core, &self.origin, move |usage| {
            app.defer(move |site| {
                if site.checked_source().is_none() {
                    return;
                }
                let status = usage.as_ref().map_or_else(
                    || "Current quota-managed usage is unavailable.".into(),
                    |usage| format!("Current quota-managed storage · {}", storage_total(usage)),
                );
                info(
                    site.hwnd,
                    TITLE,
                    &format!(
                        "{}\n\n{label}\n\nWebView2 completed the clear request. Open pages may \
                         recreate data.\n\n{status}",
                        site.origin
                    ),
                );
            });
        });
    }

    fn show_session_count(self, source: &str, summary: Option<(String, u32)>) {
        const TITLE: &str = "Session cookies";
        if self.source().as_deref() != Some(source) {
            self.show_changed();
            return;
        }
        let Some((host, total)) = summary else {
            info(self.hwnd, TITLE, "Could not load cookies for this page.");
            return;
        };
        let noun = if total == 1 { "cookie" } else { "cookies" };
        let message = format!(
            "{host}\n\n{total} host-only session {noun} for this page. This count excludes \
             persistent cookies and shared domain cookies.\n\nCookies can be shared across ports \
             and between HTTP and HTTPS. Use Site information → Cookies and site data to review individual cookies."
        );
        info(self.hwnd, TITLE, &message);
    }

    fn connection(self, show_certificate: bool) {
        let Some(source) = self.checked_source() else {
            return;
        };
        let title = if show_certificate {
            "Server certificate"
        } else {
            "Connection information"
        };
        let app = self.clone();
        let display = move |details: String| {
            app.defer(move |site| {
                if site.source().as_deref() == Some(source.as_str()) {
                    info(site.hwnd, title, &details);
                } else {
                    site.show_changed();
                }
            });
        };
        let started = if show_certificate {
            tools::certificate(&self.core, display)
        } else {
            tools::connection_information(&self.core, display)
        };
        if started.is_err() {
            info(
                self.hwnd,
                title,
                &format!(
                    "{}\n\nConnection security is unknown. Certificate details are unavailable for this page.",
                    self.origin
                ),
            );
        }
    }
}

pub(crate) fn show(
    hwnd: HWND,
    core: &ICoreWebView2,
    url: &str,
    post: Post,
    document: Option<DocumentStamp>,
    preferences: SitePreferences,
) {
    let site = Site {
        hwnd,
        core: core.clone(),
        origin: navigation::origin(url),
        post,
        share_blocked: preferences.share_blocked,
        document,
        set_share_blocked: preferences.set_share_blocked,
        compatibility: preferences.compatibility,
        settings: preferences.settings,
        open_history: preferences.open_history,
        engine: preferences.engine,
    };
    site.defer(Site::menu);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_address_keeps_the_full_ascii_host_and_non_default_port() {
        let details =
            site_address_details("https://Bücher.example:8443/private?q=secret#fragment").unwrap();
        assert!(details.contains("Origin · https://xn--bcher-kva.example:8443"));
        assert!(details.contains("ASCII host · xn--bcher-kva.example"));
        assert!(details.contains("Unicode spelling · bücher.example"));
        assert!(details.contains("Port · 8443 (non-default)"));
        assert!(!details.contains("private"));
        assert!(!details.contains("secret"));
        assert!(!details.contains("fragment"));
        assert!(site_address_details("https://user:secret@example.com/").is_none());
    }

    #[test]
    fn site_address_escapes_right_to_left_unicode_labels() {
        let details = site_address_details("https://مثال.example/").unwrap();
        assert!(details.contains("ASCII host · xn--"));
        assert!(details.contains("Unicode spelling in code points · \\u{645}"));
        assert!(!details.contains("مثال"));
    }

    #[test]
    fn notification_readback_distinguishes_revocation_from_a_failed_read() {
        let states = vec![("Notifications".to_string(), "Allow".to_string())];
        assert_eq!(
            permission_summary(&["Notifications"], "Allow", Some(&states)),
            "Notifications · Allow"
        );
        assert_eq!(
            permission_summary(&["Notifications"], "Ask", Some(&[])),
            "Notifications · Ask"
        );
        assert_eq!(
            permission_summary(&["Notifications"], "Ask", None),
            "Notifications · Status unavailable (could not confirm Ask)"
        );
    }

    #[test]
    fn partial_block_reports_each_decision_and_does_not_claim_screen_sharing() {
        let states = vec![
            ("Camera".to_string(), "Deny".to_string()),
            ("Notifications".to_string(), "Allow".to_string()),
        ];
        let result = permission_summary(KINDS, "Block", Some(&states));
        assert_eq!(result.lines().count(), KINDS.len());
        assert!(result.contains("Camera · Block"));
        assert!(result.contains("Notifications · Allow (could not confirm Block)"));
        assert!(result.contains("Clipboard reads · Ask (could not confirm Block)"));
        assert!(!result.contains("Screen sharing"));
    }

    #[test]
    fn clipboard_readback_uses_the_engine_key_and_names_the_limited_permission() {
        let states = vec![("Clipboard".to_string(), "Deny".to_string())];
        assert_eq!(
            permission_summary(&["Clipboard"], "Block", Some(&states)),
            "Clipboard reads · Block"
        );
    }
}
