//! Local declarations only. Never dispatch a vault command or inspect form data.

use super::{broad_site, extension_profile, review_guard::sha256, Item, Manifest};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use std::fmt::Write;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::core::BOOL;

/// Built-in WebView2 preferences for the same profile as the listed extension.
pub struct BrowserAutofill {
    pub password_autosave: bool,
    pub general_autofill: bool,
}

pub fn browser_autofill(core: &ICoreWebView2) -> Option<BrowserAutofill> {
    let profile = extension_profile(core).ok()?;
    let mut password_autosave = BOOL::default();
    let mut general_autofill = BOOL::default();
    unsafe {
        profile
            .IsPasswordAutosaveEnabled(&mut password_autosave)
            .ok()?;
        profile
            .IsGeneralAutofillEnabled(&mut general_autofill)
            .ok()?;
    }
    Some(BrowserAutofill {
        password_autosave: password_autosave.as_bool(),
        general_autofill: general_autofill.as_bool(),
    })
}

#[derive(Deserialize)]
pub(super) struct Command {
    suggested_key: Option<Suggestion>,
    #[serde(default)]
    global: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Suggestion {
    Common(String),
    ByPlatform {
        windows: Option<String>,
        default: Option<String>,
    },
}

#[derive(Deserialize)]
pub(super) struct OptionsPage {
    options_ui: Option<OptionsUi>,
    options_page: Option<String>,
}

#[derive(Deserialize)]
struct OptionsUi {
    page: Option<String>,
    #[serde(default)]
    open_in_tab: bool,
}

impl OptionsPage {
    fn append_review(&self, out: &mut String, show_when_absent: bool) {
        let modern = self.options_ui.as_ref();
        let current = modern.and_then(|ui| ui.page.as_deref());
        let legacy = self.options_page.as_deref();
        if !show_when_absent && modern.is_none() && legacy.is_none() {
            return;
        }

        out.push_str("\n\nExtension settings declaration");
        if let Some(page) = current.filter(|page| !page.trim().is_empty()) {
            let mode = if modern.is_some_and(|ui| ui.open_in_tab) {
                "requests a separate tab"
            } else {
                "requests a browser-hosted options panel"
            };
            let _ = write!(out, "\nOptions page  \"{}\" · {mode}", page.escape_debug());
        } else if modern.is_some() {
            out.push_str("\nThe options declaration has no page path.");
        }
        if let Some(page) = legacy.filter(|page| !page.trim().is_empty()) {
            let _ = write!(out, "\nLegacy options page  \"{}\"", page.escape_debug());
        } else if legacy.is_some() {
            out.push_str("\nThe legacy options declaration has an empty path.");
        }
        if modern.is_none() && legacy.is_none() {
            out.push_str("\nThis package declares no browser options page.");
        } else {
            out.push_str("\nAstra can review this declaration. Opening extension options requires a supported browser entry point.");
        }
    }
}

fn password_manager_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "bitwarden",
        "1password",
        "dashlane",
        "keepassxc-browser",
        "lastpass",
        "nordpass",
        "password manager",
        "proton pass",
    ]
    .into_iter()
    .any(|label| name.contains(label))
}

/// A runtime-reported display name suggests extra review without identifying a publisher.
pub fn is_password_manager_candidate(item: &Item) -> bool {
    !item.is_runtime_component() && password_manager_name(&item.name)
}

pub(super) fn append_folder_identity(key: Option<&str>, installed_id: &str, out: &mut String) {
    let _ = write!(
        out,
        "\n\nExtension ID comparison\nInstalled ID  {}",
        installed_id.escape_debug(),
    );
    let Some(key) = key else {
        out.push_str(
            "\nThe selected manifest declares no key. A folder-derived ID cannot be compared here.",
        );
        return;
    };
    let Some(id) = declared_extension_id(key) else {
        out.push_str("\nThe selected manifest key could not be used to derive an extension ID.");
        return;
    };
    let result = if id == installed_id {
        "matches the installed ID"
    } else {
        "differs from the installed ID"
    };
    let _ = write!(out, "\nDeclared key ID  {id} · {result}");
    out.push_str("\nThe comparison verifies the ID only. A manifest public key can be copied.");
}

fn declared_extension_id(key: &str) -> Option<String> {
    // The unpacked manifest's key uses base64-encoded public key bytes.
    // Chromium represents the first 16 SHA-256 bytes with letters a through p.
    if key.is_empty() || key.len() > 16 * 1024 {
        return None;
    }
    let key = STANDARD.decode(key).ok()?;
    let digest = sha256(&key)?;
    Some(
        digest[..16]
            .iter()
            .flat_map(|&byte| {
                [
                    char::from(b'a' + (byte >> 4)),
                    char::from(b'a' + (byte & 15)),
                ]
            })
            .collect(),
    )
}

impl Command {
    fn windows_key(&self) -> Option<&str> {
        match self.suggested_key.as_ref()? {
            Suggestion::Common(key) => Some(key.as_str()),
            Suggestion::ByPlatform { windows, default } => {
                windows.as_deref().or(default.as_deref())
            }
        }
        .filter(|key| !key.trim().is_empty())
    }
}

pub(super) fn append_review(manifest: &Manifest, name: &str, out: &mut String) {
    let password_manager = password_manager_name(name)
        || manifest.commands.keys().any(|id| {
            let id = id.to_ascii_lowercase().replace(['-', '_'], "");
            id.contains("autofill") || id.contains("lockvault") || id.contains("generatepassword")
        });
    if password_manager {
        append_vault_review(manifest, out);
    }
    manifest.options.append_review(out, password_manager);

    if manifest.commands.is_empty() {
        return;
    }
    out.push_str("\n\nExtension commands · Windows suggestions\nWebView2 command handling is unverified. Compare with your bindings under Settings → Shortcuts.");
    let defaults = model::Settings::default();
    // The model checks a proposed binding against all actions except the
    // one being rebound. Extensions itself has no default accelerator.
    for (id, command) in &manifest.commands {
        let _ = write!(out, "\n• \"{}\"", id.escape_debug());
        if command.global {
            out.push_str(" · requests a global shortcut");
        }
        if let Some(key) = command.windows_key() {
            let _ = write!(out, " · \"{}\"", key.escape_debug());
            if let Some(action) = model::shortcuts::conflict("Extensions", key, &defaults) {
                let _ = write!(out, " · Astra default for {action}");
                if action == "Paste and go" {
                    out.push_str(" (may navigate using clipboard contents)");
                }
            }
        } else {
            out.push_str(" · no Windows shortcut suggested");
        }
    }
}

fn append_vault_review(manifest: &Manifest, out: &mut String) {
    out.push_str("\n\nPassword manager review\nVerify the publisher independently. Vault access, locking and autofill are unverified.");
    if manifest
        .action
        .as_ref()
        .is_some_and(|action| action.default_popup.is_some())
    {
        out.push_str("\nA popup is declared. Confirm there is a way to open and lock the vault without the toolbar.");
    }
    let permission = |key: &str| {
        if manifest.permissions.iter().any(|p| p == key) {
            "required"
        } else if manifest.optional_permissions.iter().any(|p| p == key) {
            "optional"
        } else {
            "not declared"
        }
    };
    let _ = write!(
        out,
        "\nDesktop messaging · {}\nClipboard read · {} · write · {}\nWeb authentication proxy · {}",
        permission("nativeMessaging"),
        permission("clipboardRead"),
        permission("clipboardWrite"),
        permission("webAuthenticationProxy")
    );
    for (label, hosts, permissions) in [
        (
            "Required",
            &manifest.host_permissions,
            &manifest.permissions,
        ),
        (
            "Optional",
            &manifest.optional_host_permissions,
            &manifest.optional_permissions,
        ),
    ] {
        let patterns = hosts
            .iter()
            .chain(permissions)
            .filter(|p| p.as_str() == "<all_urls>" || p.contains("://"));
        let broad = patterns.clone().any(|p| broad_site(p));
        let _ = write!(out, "\n{label} host patterns · {}", patterns.count());
        if broad {
            out.push_str(" · includes a broad site pattern");
        }
    }
    let mut any_scripts = false;
    for (index, script) in manifest.content_scripts.iter().enumerate() {
        if script.js.is_empty() {
            continue;
        }
        any_scripts = true;
        let frames = if script.all_frames {
            "includes matching subframes"
        } else {
            "top frame only"
        };
        let _ = write!(out, "\nJavaScript rule {} · {frames}", index + 1);
        if script.match_origin_as_fallback || script.match_about_blank {
            out.push_str(" · related documents");
        }
        if script.world.as_deref() == Some("MAIN") {
            out.push_str(" · shares the page’s script environment");
        }
        if script
            .matches
            .iter()
            .any(|p| p == "<all_urls>" || p.starts_with("*://") || p.starts_with("http://"))
        {
            out.push_str(" · check HTTP matches and exclusions");
        }
    }
    if !any_scripts {
        out.push_str("\nNo static JavaScript rules. Dynamic injection cannot be assessed here.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reviews_credential_scope_and_windows_overrides() {
        let manifest = serde_json::from_value(json!({
            "name": "Bitwarden fixture", "version": "1", "manifest_version": 3,
            "optional_permissions": ["nativeMessaging"],
            "host_permissions": ["<all_urls>"],
            "content_scripts": [
                {"matches": ["https://example.org/*"], "css": ["page.css"]},
                {"matches": ["*://*/*"], "all_frames": true, "js": ["form.js"]}
            ],
            "commands": {
                "auto-fill": {"suggested_key": {"default": "Ctrl+T", "windows": "Ctrl+Shift+L"}},
                "lock\nvault": {"global": true, "suggested_key": {"mac": "Command+L"}}
            }
        }))
        .unwrap();
        let mut review = String::new();
        append_review(&manifest, "Bitwarden fixture", &mut review);
        assert!(review.contains("Desktop messaging · optional"));
        assert!(review.contains("Required host patterns · 1 · includes a broad"));
        assert!(review.contains("JavaScript rule 2 · includes matching subframes"));
        assert!(!review.contains("JavaScript rule 1"));
        assert!(review.contains("Astra default for Paste and go"));
        assert!(!review.contains("Ctrl+T"));
        assert!(review.contains("lock\\nvault"));
        assert!(review.contains("requests a global shortcut · no Windows shortcut suggested"));
    }
}
