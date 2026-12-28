//! Native site controls for the current WebView2 page.

mod cookies;
mod credentials;
mod passkeys;

pub(crate) use credentials::{
    report_saved_password_cleanup, show_profile as show_password_managers,
    status_report as password_status_report, PasswordManagerAction,
    SAVING_TITLE as PASSWORD_SAVING_TITLE, STATUS_TITLE as PASSWORD_STATUS_TITLE,
};

use std::rc::Rc;

use engine::{
    privacy::{self, SiteStorage, SiteStorageUsage},
    tools, DocumentStamp,
};
use model::navigation;
use ui::dialog::{confirm, info, pick, report};
use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::ICoreWebView2};
use windows::core::PWSTR;
use windows_sys::Win32::{
    Foundation::HWND,
    Globalization::{GetStringTypeW, C2_ARABICNUMBER, C2_RIGHTTOLEFT, CT_CTYPE2},
    UI::WindowsAndMessaging::IsWindow,
};

type Post = Rc<dyn Fn(Box<dyn FnOnce()>)>;

const CERTIFICATE_ERROR_TITLE: &str = "Most recent blocked certificate request";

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

fn permission_label(kind: &str) -> &str {
    match kind {
        "Clipboard" => "Clipboard reads",
        _ => kind,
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
        None => "Ask",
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
struct Site {
    hwnd: HWND,
    core: ICoreWebView2,
    origin: String,
    post: Post,
    share_blocked: Option<bool>,
    document: Option<DocumentStamp>,
    set_share_blocked: Rc<dyn Fn(bool)>,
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

    fn checked_source(&self) -> Option<String> {
        let source = self
            .source()
            .filter(|source| navigation::origin(source) == self.origin);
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
        let certificate_error = engine::security::last_certificate_error(&self.core);
        if self.origin.is_empty()
            || self
                .source()
                .is_none_or(|source| navigation::origin(&source) != self.origin)
        {
            if let Some(report) = certificate_error {
                info(self.hwnd, CERTIFICATE_ERROR_TITLE, &report);
            } else if self.origin.is_empty() {
                info(
                    self.hwnd,
                    "Site information",
                    "Open an HTTP or HTTPS website without embedded credentials to see its site information.",
                );
            } else {
                self.show_changed();
            }
            return;
        }

        let https = self.origin.starts_with("https://");
        let mut actions = vec![
            format!("Connection information · {}", self.origin),
            "Site permissions".into(),
            "Site data and storage".into(),
        ];
        if https {
            actions.push("View server certificate".into());
        }
        let reputation_index = actions.len();
        actions.push("Phishing and malware protection · SmartScreen".into());
        let cookies_index = actions.len();
        actions.push("Cookies".into());
        let passkeys_index = actions.len();
        actions.push(passkeys::TITLE.into());
        let address_index = actions.len();
        actions.push(format!("Site address · {}", self.origin));
        let certificate_error_index = certificate_error.is_some().then(|| {
            let index = actions.len();
            actions.push(CERTIFICATE_ERROR_TITLE.into());
            index
        });
        let credentials_index = actions.len();
        actions.push(credentials::TITLE.into());
        match pick(self.hwnd, "Site information", &actions) {
            Some(0) => self.connection(false),
            Some(1) => self.permissions(),
            Some(2) => self.storage(),
            Some(3) if https => self.connection(true),
            Some(index) if index == reputation_index => self.reputation(),
            Some(index) if index == cookies_index => cookies::show(self),
            Some(index) if index == passkeys_index => passkeys::show(self),
            Some(index) if index == credentials_index => credentials::show(&self),
            Some(index) if index == address_index => self.site_address(),
            Some(index) if Some(index) == certificate_error_index => {
                let report = engine::security::last_certificate_error(&self.core);
                info(
                    self.hwnd,
                    CERTIFICATE_ERROR_TITLE,
                    report
                        .as_deref()
                        .unwrap_or("There is no recent blocked certificate request."),
                );
            }
            _ => {}
        }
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
        const CHOICES: [&str; 3] = ["Ask", "Block", "Allow"];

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
                self.apply_permissions(KINDS, "Block", 0);
            }
            return;
        }
        let Some(kinds) = KINDS.get(index..=index) else {
            return;
        };
        let choices = CHOICES.map(|choice| format!("{choice} · {}", self.origin));
        let title = format!("{} permission", permission_label(kinds[0]));
        let Some(&choice) = pick(self.hwnd, &title, &choices).and_then(|index| CHOICES.get(index))
        else {
            return;
        };
        self.apply_permissions(kinds, choice, 0);
    }

    fn apply_permissions(self, kinds: &'static [&'static str], choice: &'static str, next: usize) {
        let app = self.clone();
        if let Some(kind) = kinds.get(next) {
            if self
                .source()
                .is_none_or(|source| navigation::origin(&source) != self.origin)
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
                app.defer(move |site| site.apply_permissions(kinds, choice, next + 1));
            });
            return;
        }
        privacy::permissions(&self.core, &self.origin, move |states| {
            app.defer(move |site| {
                let mut result = permission_summary(kinds, choice, states.as_deref());
                if kinds.len() > 1 {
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
             and between HTTP and HTTPS. Use Site information → Cookies to review individual cookies."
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

pub fn show(
    hwnd: HWND,
    core: &ICoreWebView2,
    url: &str,
    post: Post,
    share_blocked: Option<bool>,
    document: Option<DocumentStamp>,
    set_share_blocked: Rc<dyn Fn(bool)>,
) {
    let site = Site {
        hwnd,
        core: core.clone(),
        origin: navigation::origin(url),
        post,
        share_blocked,
        document,
        set_share_blocked,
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
