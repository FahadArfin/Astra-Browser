//! Operations on unpacked extensions in the current WebView2 profile.

mod host;
pub use host::{open_panel, Panel};
mod pages;
pub use pages::{PageKind, Pages};
mod password_manager;
mod review_guard;

pub use password_manager::{browser_autofill, is_password_manager_candidate, BrowserAutofill};

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::rc::Rc;

use serde::Deserialize;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2BrowserExtension, ICoreWebView2BrowserExtensionList,
    ICoreWebView2Profile7, ICoreWebView2_13, ICoreWebView2_2,
};
use webview2_com::{
    take_pwstr, BrowserExtensionEnableCompletedHandler, BrowserExtensionRemoveCompletedHandler,
    ProfileAddBrowserExtensionCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler,
};
use windows::core::{Interface, BOOL, PCWSTR, PWSTR};

/// An installed extension and its state as of the most recent list operation.
#[derive(Clone)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    extension: ICoreWebView2BrowserExtension,
}

impl Item {
    pub fn is_runtime_component(&self) -> bool {
        // WebView2 also lists its clipboard and PDF component extensions. Its
        // API has no component flag, and Enable can succeed with no change.
        matches!(
            self.id.as_str(),
            "dgiklkfkllikcanfonkcabmbdfmgleag" | "mhjfbmdgcfjbbpaeojofohoefgiehjai"
        )
    }

    pub fn enable(&self, on: bool, callback: impl FnOnce(Result<(), String>) + 'static) {
        if self.is_runtime_component() {
            return callback(Err("WebView2 manages this built-in extension.".into()));
        }
        let finish = completion(callback);
        let completed = finish.clone();
        let handler = BrowserExtensionEnableCompletedHandler::create(Box::new(move |status| {
            completed(status.map_err(|error| format!("Change extension state: {error}")));
            Ok(())
        }));
        if let Err(error) = unsafe { self.extension.Enable(on, &handler) } {
            finish(Err(format!("Change extension state: {error}")));
        }
    }

    pub fn remove(&self, callback: impl FnOnce(Result<(), String>) + 'static) {
        if self.is_runtime_component() {
            return callback(Err("WebView2 manages this built-in extension.".into()));
        }
        let finish = completion(callback);
        let completed = finish.clone();
        let handler = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |status| {
            completed(status.map_err(|error| format!("Remove extension: {error}")));
            Ok(())
        }));
        if let Err(error) = unsafe { self.extension.Remove(&handler) } {
            finish(Err(format!("Remove extension: {error}")));
        }
    }
}

/// Call on the WebView2 STA. Setup errors can complete immediately on that thread.
pub fn list(core: &ICoreWebView2, callback: impl FnOnce(Result<Vec<Item>, String>) + 'static) {
    let profile = match extension_profile(core) {
        Ok(profile) => profile,
        Err(error) => return callback(Err(error)),
    };
    let finish = completion(callback);
    let completed = finish.clone();
    let handler =
        ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |status, extensions| {
            let result = status
                .map_err(|error| format!("List extensions: {error}"))
                .and_then(|()| {
                    let extensions = extensions.ok_or("WebView2 returned no extension list.")?;
                    read_items(&extensions).map_err(|error| format!("Read extension list: {error}"))
                });
            completed(result);
            Ok(())
        }));
    if let Err(error) = unsafe { profile.GetBrowserExtensions(&handler) } {
        finish(Err(format!("List extensions: {error}")));
    }
}

/// Query the environment that owns the current profile, even with multiple runtimes installed.
pub fn runtime_version(core: &ICoreWebView2) -> Option<String> {
    let env = unsafe { core.cast::<ICoreWebView2_2>().ok()?.Environment().ok()? };
    let mut version = PWSTR::null();
    unsafe { env.BrowserVersionString(&mut version).ok()? };
    let version = take_pwstr(version);
    (!version.trim().is_empty()).then_some(version)
}

/// Summarize the permissions and site access declared by the local manifest.
pub fn review(dir: &Path) -> Result<String, String> {
    review_guard::open(dir, None, None).map(|review| review.summary)
}

/// Review an unpacked package against a snapshot of Astra's active shortcuts.
pub fn review_with_shortcuts(
    dir: &Path,
    shortcut_settings: &model::Settings,
) -> Result<String, String> {
    review_guard::open(dir, None, Some(shortcut_settings)).map(|review| review.summary)
}

/// Compare an unpacked package's declared identity to a WebView2 inventory item.
pub fn review_against_id(
    dir: &Path,
    installed_id: &str,
    shortcut_settings: &model::Settings,
) -> Result<String, String> {
    review_guard::open(dir, Some(installed_id), Some(shortcut_settings))
        .map(|review| review.summary)
}

fn summary(manifest: &Manifest, name: &str, shortcut_settings: Option<&model::Settings>) -> String {
    let mut summary = format!(
        "{}\nVersion {} (Manifest V{})\n\nInstall only from a trusted source. Extensions may read or change pages they can access.\n\nThis review shows permissions declared by the selected package. Current runtime grants are unavailable here.",
        name.escape_debug(),
        manifest.version.escape_debug(),
        manifest.manifest_version,
    );
    append_sensitive_access(
        &mut summary,
        "Requested access",
        &manifest.permissions,
        &manifest.host_permissions,
    );
    append_sensitive_access(
        &mut summary,
        "Optional access the extension may request later",
        &manifest.optional_permissions,
        &manifest.optional_host_permissions,
    );
    password_manager::append_review(manifest, name, shortcut_settings, &mut summary);
    if manifest
        .content_scripts
        .iter()
        .any(|script| script.matches.iter().any(|site| broad_site(site)))
    {
        summary.push_str("\n\nContent scripts target a broad range of sites. Check the filters for each rule below.");
    }
    append_values(&mut summary, "Permissions", &manifest.permissions);
    append_values(&mut summary, "Site access", &manifest.host_permissions);
    append_values(
        &mut summary,
        "Optional permissions",
        &manifest.optional_permissions,
    );
    append_values(
        &mut summary,
        "Optional site access",
        &manifest.optional_host_permissions,
    );
    if let Some(oauth) = &manifest.oauth2 {
        append_values(&mut summary, "OAuth account scopes", &oauth.scopes);
    }
    if manifest.content_scripts.is_empty() {
        summary.push_str("\n\nNo static content scripts declared.");
    }
    for (index, script) in manifest.content_scripts.iter().enumerate() {
        script.append_scope(&mut summary, index + 1);
    }
    if let Some(external) = &manifest.externally_connectable {
        append_values(
            &mut summary,
            "Sites that can message this extension",
            &external.matches,
        );
        append_values(
            &mut summary,
            "Other extensions that can message this extension",
            &external.ids,
        );
    }
    if let Some(resources) = &manifest.web_accessible_resources {
        resources.append_scope(&mut summary);
    }
    manifest.append_compatibility(&mut summary);
    summary
}

fn broad_site(pattern: &str) -> bool {
    pattern == "<all_urls>"
        || pattern
            .split_once("://")
            .is_some_and(|(_, rest)| rest.starts_with("*/") || rest.starts_with("*:"))
}

fn append_sensitive_access(
    out: &mut String,
    label: &str,
    permissions: &[String],
    hosts: &[String],
) {
    let start = out.len();
    let mut warn = |message: &str| {
        if out.len() == start {
            let _ = write!(out, "\n\n{label}");
        }
        let _ = write!(out, "\n• {message}");
    };
    if hosts.iter().chain(permissions).any(|v| broad_site(v)) {
        warn("Access across many sites. Check the exact patterns below.");
    }
    if !hosts.is_empty() || permissions.iter().any(|value| value.contains("://")) {
        warn(
            "Host permissions can cover an entire site even when a pattern lists a specific path.",
        );
    }
    if hosts
        .iter()
        .chain(permissions)
        .any(|v| v.starts_with("file://") || v == "<all_urls>")
    {
        warn("Targets local file URLs where the runtime permits access.");
    }
    let has = |key: &str| permissions.iter().any(|p| p == key);
    if has("activeTab") {
        warn("Request temporary access to the active tab after a user action.");
    }
    if has("cookies") {
        warn("Read or change cookies on permitted sites.");
    }
    if has("history") || has("tabs") || has("bookmarks") {
        warn("Access browsing information such as URLs or saved pages.");
    }
    if has("scripting") || has("userScripts") {
        warn("Run scripts on permitted pages.");
    }
    if has("clipboardRead") {
        warn("Read clipboard contents.");
    }
    if has("clipboardWrite") {
        warn("Replace clipboard contents.");
    }
    if has("nativeMessaging") {
        warn("Exchange messages with a desktop program. Host integration is unverified.");
    }
    if has("debugger") {
        warn("Inspect and control attached tabs.");
    }
    if has("webRequest")
        || has("proxy")
        || has("declarativeNetRequest")
        || has("declarativeNetRequestWithHostAccess")
    {
        warn("Inspect or affect network traffic.");
    }
    if has("management") {
        warn("Access information about other extensions.");
    }
    if has("tabCapture") || has("desktopCapture") {
        warn("Request capture of a tab or screen.");
    }
    if has("downloads") {
        warn("Start and manage downloads.");
    }
    if has("privacy") || has("contentSettings") || has("browsingData") {
        warn("Change browser privacy settings, site settings or saved browsing data.");
    }
    if has("geolocation") {
        warn("Request access to your location.");
    }
    if has("webAuthenticationProxy") {
        warn("Handle authentication requests on behalf of sites.");
    }
}

/// Install a reviewed folder without retaining the runtime's extension ID.
pub fn add_reviewed(
    core: &ICoreWebView2,
    dir: &Path,
    approved: &str,
    callback: impl FnOnce(Result<(), String>) + 'static,
) {
    add_reviewed_with_id(core, dir, approved, None, move |result| {
        callback(result.map(|_| ()));
    });
}

/// Install a reviewed folder and return the exact new extension ID when readable.
/// WebView2 enables the extension immediately. Compare both the displayed
/// declarations and the folder-bound manifest digest before handing it over.
/// Use the same shortcut snapshot that produced the approved review.
pub fn add_reviewed_with_id(
    core: &ICoreWebView2,
    dir: &Path,
    approved: &str,
    shortcut_settings: Option<&model::Settings>,
    callback: impl FnOnce(Result<Option<String>, String>) + 'static,
) {
    add_reviewed_with_pages(core, dir, approved, shortcut_settings, move |result| {
        callback(result.map(|installed| installed.map(|(id, _)| id)))
    });
}

/// Pair the runtime-issued ID with exactly the declarations the user reviewed.
pub fn add_reviewed_with_pages(
    core: &ICoreWebView2,
    dir: &Path,
    approved: &str,
    shortcut_settings: Option<&model::Settings>,
    callback: impl FnOnce(Result<Option<(String, Pages)>, String>) + 'static,
) {
    let profile = match extension_profile(core) {
        Ok(profile) => profile,
        Err(error) => return callback(Err(error)),
    };
    let reviewed = match review_guard::open(dir, None, shortcut_settings) {
        Ok(current) if current.summary != approved => {
            return callback(Err(
                "The extension has changed. Review its permissions again.".into(),
            ));
        }
        Ok(current) => current,
        Err(error) => return callback(Err(error)),
    };
    let mut path = reviewed
        .folder
        .as_os_str()
        .encode_wide()
        .collect::<Vec<_>>();
    path.push(0);

    // WebView2 opens the manifest asynchronously. Keep the checked path and
    // read-only manifest pinned through completion, including synchronous errors.
    let finish = completion(move |result: Result<Option<String>, String>| {
        let pages = reviewed.pages.clone();
        drop(reviewed);
        callback(result.map(|id| id.map(|id| (id, pages))));
    });
    let completed = finish.clone();
    let handler =
        ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |status, extension| {
            let result = status
                .map_err(|error| format!("Install extension: {error}"))
                .and_then(|()| {
                    extension
                        .map(|extension| extension_id(&extension).ok().filter(|id| !id.is_empty()))
                        .ok_or_else(|| "WebView2 returned no installed extension.".into())
                });
            completed(result);
            Ok(())
        }));
    if let Err(error) = unsafe { profile.AddBrowserExtension(PCWSTR(path.as_ptr()), &handler) } {
        finish(Err(format!("Install extension: {error}")));
    }
}

fn extension_profile(core: &ICoreWebView2) -> Result<ICoreWebView2Profile7, String> {
    let core: ICoreWebView2_13 = core
        .cast()
        .map_err(|error| format!("WebView2 profile access is unavailable: {error}"))?;
    let profile =
        unsafe { core.Profile() }.map_err(|error| format!("Open the WebView2 profile: {error}"))?;
    profile
        .cast()
        .map_err(|error| format!("This WebView2 runtime cannot manage extensions: {error}"))
}

fn read_items(extensions: &ICoreWebView2BrowserExtensionList) -> windows::core::Result<Vec<Item>> {
    let mut count = 0;
    unsafe { extensions.Count(&mut count)? };
    (0..count)
        .map(|index| {
            let extension = unsafe { extensions.GetValueAtIndex(index)? };
            let id = extension_id(&extension)?;
            let mut name = PWSTR::null();
            let mut enabled = BOOL::default();
            unsafe { extension.Name(&mut name)? };
            let name = take_pwstr(name);
            unsafe { extension.IsEnabled(&mut enabled)? };
            Ok(Item {
                id,
                name,
                enabled: enabled.as_bool(),
                extension,
            })
        })
        .collect()
}

fn extension_id(extension: &ICoreWebView2BrowserExtension) -> windows::core::Result<String> {
    let mut id = PWSTR::null();
    let result = unsafe { extension.Id(&mut id) };
    let id = take_pwstr(id);
    result.map(|()| id)
}

// A COM call can reject synchronously or complete through its handler.
fn completion<T>(
    callback: impl FnOnce(Result<T, String>) + 'static,
) -> impl Fn(Result<T, String>) + Clone {
    let callback = Rc::new(RefCell::new(Some(callback)));
    move |result| {
        let callback = callback.borrow_mut().take();
        if let Some(callback) = callback {
            callback(result);
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
    manifest_version: u32,
    key: Option<String>,
    #[serde(flatten)]
    options: password_manager::OptionsPage,
    default_locale: Option<String>,
    #[serde(default)]
    commands: std::collections::BTreeMap<String, password_manager::Command>,
    minimum_chrome_version: Option<String>,
    background: Option<Background>,
    action: Option<Action>,
    declarative_net_request: Option<NetworkRules>,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    host_permissions: Vec<String>,
    #[serde(default)]
    optional_permissions: Vec<String>,
    #[serde(default)]
    optional_host_permissions: Vec<String>,
    oauth2: Option<OAuth>,
    #[serde(default)]
    content_scripts: Vec<ContentScript>,
    externally_connectable: Option<ExternallyConnectable>,
    web_accessible_resources: Option<WebAccessibleResources>,
}

impl Manifest {
    fn append_compatibility(&self, out: &mut String) {
        out.push_str("\n\nWebView2 compatibility\nAstra checks declarations only. Test this build’s features separately.");
        if self.manifest_version != 3 {
            out.push_str("\nThis package uses a different manifest version. Prefer a publisher’s Manifest V3 build.");
        }
        if let Some(version) = &self.minimum_chrome_version {
            let _ = write!(
                out,
                "\nMinimum Chrome version requested  {}",
                version.escape_debug()
            );
        }
        let pages = Pages::from_manifest(self);
        if let Some(action) = &self.action {
            out.push_str("\nAstra has no extension toolbar. Features that use toolbar clicks or badges may be unavailable.");
            if let Some(popup) = &action.default_popup {
                let _ = write!(
                    out,
                    "\nToolbar popup unavailable in WebView2  {}",
                    popup.escape_debug()
                );
                if pages.has(PageKind::Popup) {
                    out.push_str("\nThis declaration can be registered as an Astra action page after installation. Page behavior depends on the extension and runtime.");
                } else {
                    out.push_str(
                        "\nAstra cannot register this popup declaration as an action page.",
                    );
                }
            }
        }
        if let Some(options) = self.options.declared_path() {
            let _ = write!(out, "\nDeclared settings page  {}", options.escape_debug());
            if pages.has(PageKind::Options) {
                out.push_str("\nThis declaration can be registered as an Astra settings page after installation.");
            } else {
                out.push_str("\nAstra cannot register this settings page declaration.");
            }
        }
        if let Some(worker) = self
            .background
            .as_ref()
            .and_then(|bg| bg.service_worker.as_ref())
        {
            let _ = write!(
                out,
                "\nBackground service worker  {}",
                worker.escape_debug()
            );
        }
        if let Some(rules) = &self.declarative_net_request {
            let total = rules.rule_resources.len();
            let enabled = rules
                .rule_resources
                .iter()
                .filter(|rule| rule.enabled)
                .count();
            let _ = write!(out, "\nStatic network rulesets  {enabled} of {total} enabled by default. Verify filtering on a test page.");
            for rule in &rules.rule_resources {
                let state = if rule.enabled { "On" } else { "Off" };
                let _ = write!(
                    out,
                    "\n• {state}  \"{}\"  \"{}\"",
                    rule.id.escape_debug(),
                    rule.path.escape_debug()
                );
            }
        }
    }

    fn localized_name(&self, dir: &Path, guard: &mut review_guard::Pins) -> Option<String> {
        let key = self.name.strip_prefix("__MSG_")?.strip_suffix("__")?;
        let locale = self.default_locale.as_deref()?;
        if locale.is_empty()
            || !locale
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return None;
        }
        let path = dir.join("_locales");
        guard.directory(&path).ok()?;
        let path = path.join(locale);
        guard.directory(&path).ok()?;
        let bytes = guard.read(&path.join("messages.json")).ok()?;
        let messages: HashMap<String, LocaleMessage> = review_guard::parse(&bytes).ok()?;
        messages
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .and_then(|(_, value)| value.message)
    }
}

#[derive(Deserialize)]
struct LocaleMessage {
    message: Option<String>,
}

#[derive(Deserialize)]
struct OAuth {
    scopes: Vec<String>,
}

#[derive(Deserialize)]
struct Action {
    default_popup: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WebAccessibleResources {
    Scoped(Vec<WebAccessibleRule>),
    Legacy(Vec<String>),
}

#[derive(Deserialize)]
struct WebAccessibleRule {
    resources: Vec<String>,
    #[serde(default)]
    matches: Vec<String>,
    #[serde(default)]
    extension_ids: Vec<String>,
}

impl WebAccessibleResources {
    fn append_scope(&self, out: &mut String) {
        match self {
            Self::Scoped(rules) => {
                for (index, rule) in rules.iter().enumerate() {
                    let _ = write!(out, "\n\nExposed extension resources · rule {}", index + 1);
                    append_values(out, "Files exposed by this rule", &rule.resources);
                    append_values(out, "Sites that can load these files", &rule.matches);
                    append_values(
                        out,
                        "Extensions that can load these files",
                        &rule.extension_ids,
                    );
                }
            }
            Self::Legacy(files) if !files.is_empty() => {
                append_values(out, "Extension resources exposed to all sites", files);
            }
            Self::Legacy(_) => {}
        }
    }
}

#[derive(Deserialize)]
struct Background {
    service_worker: Option<String>,
}

#[derive(Deserialize)]
struct NetworkRules {
    rule_resources: Vec<Ruleset>,
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    path: String,
    enabled: bool,
}

#[derive(Deserialize)]
struct ContentScript {
    matches: Vec<String>,
    #[serde(default)]
    exclude_matches: Vec<String>,
    #[serde(default)]
    include_globs: Vec<String>,
    #[serde(default)]
    exclude_globs: Vec<String>,
    #[serde(default)]
    all_frames: bool,
    #[serde(default)]
    match_about_blank: bool,
    #[serde(default)]
    match_origin_as_fallback: bool,
    run_at: Option<String>,
    world: Option<String>,
    #[serde(default)]
    js: Vec<String>,
    #[serde(default)]
    css: Vec<String>,
}

impl ContentScript {
    fn append_scope(&self, out: &mut String, index: usize) {
        // Keep each rule intact. An exclusion applies only to its own match list.
        let frames = if self.all_frames {
            "All matching frames"
        } else {
            "Top frame only"
        };
        let _ = write!(
            out,
            "\n\nContent script {index} · {frames}\nTiming  {}  ·  World  {}",
            self.run_at
                .as_deref()
                .unwrap_or("document_idle")
                .escape_debug(),
            self.world.as_deref().unwrap_or("ISOLATED").escape_debug(),
        );
        if self.match_about_blank {
            out.push_str("\nIncludes related about:blank pages.");
        }
        if self.match_origin_as_fallback {
            out.push_str("\nMay match related frames by their initiating origin.");
        }
        append_values(out, "Content script sites", &self.matches);
        for (label, patterns) in [
            ("Excluded sites", &self.exclude_matches),
            ("Include globs", &self.include_globs),
            ("Exclude globs", &self.exclude_globs),
        ] {
            if !patterns.is_empty() {
                append_values(out, label, patterns);
            }
        }
        for (label, files) in [("JavaScript", &self.js), ("CSS", &self.css)] {
            for file in files {
                let _ = write!(out, "\n{label}  \"{}\"", file.escape_debug());
            }
        }
    }
}

#[derive(Deserialize)]
struct ExternallyConnectable {
    #[serde(default)]
    matches: Vec<String>,
    #[serde(default)]
    ids: Vec<String>,
}

fn append_values(summary: &mut String, label: &str, values: &[String]) {
    summary.push_str("\n\n");
    summary.push_str(label);
    summary.push('\n');
    if values.is_empty() {
        summary.push_str("None declared");
        return;
    }
    let mut values = values.iter().map(String::as_str).collect::<Vec<_>>();
    values.sort_unstable();
    values.dedup();
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            summary.push_str(", ");
        }
        summary.push('"');
        summary.extend(value.escape_debug());
        summary.push('"');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn report(fields: Value) -> String {
        let mut data = json!({"name": "Fixture", "version": "1.0", "manifest_version": 3});
        data.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let manifest: Manifest = serde_json::from_value(data).unwrap();
        summary(&manifest, &manifest.name, None)
    }

    #[test]
    fn keeps_optional_high_impact_requests_separate() {
        let review = report(json!({
            "permissions": ["scripting", "storage"],
            "host_permissions": ["https://*.example.org/*"],
            "optional_permissions": ["nativeMessaging", "cookies", "clipboardRead"],
            "optional_host_permissions": ["<all_urls>"]
        }));
        let (required, optional) = review
            .split_once("Optional access the extension may request later")
            .unwrap();
        assert!(required.contains("Run scripts"));
        assert!(!required.contains("many sites"));
        assert!(!required.contains("cookies"));
        assert!(optional.contains("many sites"));
        assert!(optional.contains("change cookies"));
        assert!(optional.contains("clipboard contents"));
        assert!(optional.contains("Host integration is unverified"));
        assert!(review.contains("https://*.example.org/*"));
        assert!(review.contains("storage"));
    }

    #[test]
    fn script_scope_changes_invalidate_the_reviewed_summary() {
        let mut rules = json!({"content_scripts": [
            {"matches": ["https://*/*"], "exclude_matches": ["https://private.example/*"],
             "include_globs": ["*docs*"], "exclude_globs": ["*secret*"], "js": ["one.js"]},
            {"matches": ["https://private.example/*"], "css": ["two.css"],
             "world": "MAIN", "run_at": "document_start", "all_frames": true,
             "match_about_blank": true, "match_origin_as_fallback": true}
        ]});
        let approved = report(rules.clone());
        let (first, second) = approved.split_once("Content script 2").unwrap();
        for field in [
            "broad range",
            "Top frame only",
            "one.js",
            "Excluded sites",
            "*docs*",
            "*secret*",
        ] {
            assert!(first.contains(field), "{field}");
            assert!(!second.contains(field), "{field}");
        }
        for field in [
            "All matching frames",
            "two.css",
            "MAIN",
            "document_start",
            "about:blank",
            "initiating origin",
        ] {
            assert!(second.contains(field), "{field}");
        }
        rules["content_scripts"][0]["exclude_matches"] = json!([]);
        assert_ne!(approved, report(rules.clone()));
        let changed = report(rules.clone());
        rules["content_scripts"][1]["all_frames"] = json!(false);
        assert_ne!(changed, report(rules));
    }

    #[test]
    fn keeps_exposed_extension_resource_scopes_together() {
        let review = report(json!({
            "web_accessible_resources": [
                {"resources": ["catalog.json"], "matches": ["https://example.test/*"]},
                {"resources": ["icon.png"], "extension_ids": ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]}
            ]
        }));
        let (first, second) = review
            .split_once("Exposed extension resources · rule 2")
            .unwrap();
        assert!(first.contains("Files exposed by this rule\n\"catalog.json\""));
        assert!(first.contains("Sites that can load these files\n\"https://example.test/*\""));
        assert!(first.contains("Extensions that can load these files\nNone declared"));
        assert!(second.contains("Files exposed by this rule\n\"icon.png\""));
        assert!(second.contains("Sites that can load these files\nNone declared"));
        assert!(second.contains(
            "Extensions that can load these files\n\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\""
        ));
    }

    #[test]
    fn reports_legacy_exposed_resources_as_available_to_all_sites() {
        let review = report(json!({
            "manifest_version": 2,
            "web_accessible_resources": ["images/*"]
        }));
        assert!(review.contains("Extension resources exposed to all sites\n\"images/*\""));
    }

    #[test]
    fn describes_declared_features_without_claiming_runtime_support() {
        let review = report(json!({
            "minimum_chrome_version": "124",
            "background": {"service_worker": "worker.js"},
            "action": {"default_popup": "menu.html"},
            "declarative_net_request": {"rule_resources": [
                {"id": "ads", "path": "rules/ads.json", "enabled": true},
                {"id": "other", "path": "rules/other.json", "enabled": false}
            ]}
        }));
        for field in [
            "Manifest V3",
            "124",
            "worker.js",
            "Toolbar popup unavailable",
            "menu.html",
            "1 of 2 enabled by default",
            "On  \"ads\"  \"rules/ads.json\"",
            "Off  \"other\"  \"rules/other.json\"",
        ] {
            assert!(review.contains(field), "{field}");
        }
        let plain = report(json!({}));
        assert!(!plain.contains("Toolbar popup"));
        assert!(!plain.contains("network rulesets"));
        assert!(report(json!({"manifest_version": 2})).contains("different manifest version"));
    }

    #[test]
    fn manifest_text_cannot_insert_headings_or_truncate_the_prompt() {
        let review = report(json!({
            "name": "Fake\nOptional access",
            "background": {"service_worker": "worker\u{0}x.js"},
            "content_scripts": [{"matches": ["https://example.org/*"], "js": ["fake\r\nHeading"]}],
            "externally_connectable": {"matches": ["https://other.example/*"]}
        }));
        assert!(!review.contains("Fake\nOptional"));
        assert!(!review.contains('\0'));
        assert!(!review.contains("\nHeading"));
        assert!(review.contains("https://other.example/*"));
    }
}
