//! Profile password controls and a confirmed handoff to Windows Credential Manager.
use super::{confirm, info, pick, Site};
use engine::extensions::{browser_autofill, BrowserAutofill};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::Shell::{IOpenControlPanel, OpenControlPanel},
    },
};
use windows_sys::Win32::Foundation::HWND;

pub(super) const TITLE: &str = "Password storage and Windows Credential Manager";
const PROFILE_TITLE: &str = "Passwords and autofill";
pub(crate) const STATUS_TITLE: &str = "Built-in password and autofill status";
const REMOVE_TITLE: &str = "Remove saved WebView2 passwords";
pub(crate) const SAVING_TITLE: &str = "WebView2 password saving";
const EXISTING_PASSWORDS: &str =
    "WebView2 can still autofill previously saved passwords when password autosave is off.";

pub(crate) enum PasswordManagerAction {
    ViewStatus,
    OpenExtension,
    Extensions,
    ClearSavedPasswords,
    SetPasswordSaving(bool),
}

fn profile_status(state: Option<BrowserAutofill>) -> &'static str {
    match state {
        None => "Astra could not verify this profile's password and autofill preferences.",
        Some(BrowserAutofill {
            password_autosave: false,
            general_autofill: false,
        }) => "WebView2 password autosave and general autofill are off for this profile.",
        Some(BrowserAutofill {
            password_autosave: true,
            general_autofill: true,
        }) => "Warning. WebView2 password autosave and general autofill are both on.",
        Some(BrowserAutofill {
            password_autosave: true,
            ..
        }) => "WebView2 password autosave is on. General autofill is off.",
        Some(_) => "Warning. General autofill is on. WebView2 password autosave is off.",
    }
}

fn prompt(state: Option<BrowserAutofill>) -> String {
    let profile = profile_status(state);
    format!(
        "{profile}\n\n{EXISTING_PASSWORDS}\n\n\
         Windows Credential Manager lets you add and manage credentials for your \
         Windows account across apps and profiles. Astra does not read those entries or use \
         them to fill website forms.\n\nOpen Windows Credential Manager?"
    )
}

/// Only regular profiles expose password saving and removal.
pub(crate) fn show_profile(
    hwnd: HWND,
    core: Option<&ICoreWebView2>,
    profile: Option<(&str, bool, bool)>,
) -> Option<PasswordManagerAction> {
    let mut actions = vec![
        "View built-in password and autofill status".into(),
        "Open password manager extension…".into(),
        "Open Extensions to review a password manager…".into(),
        "Open Windows Credential Manager…".into(),
    ];
    if let Some((_, current, saved)) = profile {
        actions.push(format!("{REMOVE_TITLE}…"));
        let change = match (current, saved) {
            (true, _) => "Turn off WebView2 password saving…",
            (false, true) => "Keep WebView2 password saving off after restart…",
            (false, false) => "Turn on WebView2 password saving…",
        };
        actions.push(change.into());
    }
    loop {
        match pick(hwnd, PROFILE_TITLE, &actions) {
            Some(0) => return Some(PasswordManagerAction::ViewStatus),
            Some(1) => return Some(PasswordManagerAction::OpenExtension),
            Some(2) => return Some(PasswordManagerAction::Extensions),
            Some(3) => {
                if confirm(hwnd, TITLE, &prompt(core.and_then(browser_autofill))) {
                    open_or_report(hwnd);
                    return None;
                }
            }
            Some(4) => {
                let confirmed = profile
                    .is_some_and(|(name, ..)| confirm(hwnd, REMOVE_TITLE, &remove_prompt(name)));
                if confirmed {
                    return Some(PasswordManagerAction::ClearSavedPasswords);
                }
            }
            Some(5) => {
                if let Some((name, current, saved)) = profile {
                    let enable = !current && !saved;
                    if confirm(hwnd, SAVING_TITLE, &saving_prompt(name, enable)) {
                        return Some(PasswordManagerAction::SetPasswordSaving(enable));
                    }
                }
            }
            _ => return None,
        }
    }
}

fn saving_prompt(profile_name: &str, enabled: bool) -> String {
    if enabled {
        format!(
            "Turn on WebView2 password saving for the Astra profile {profile_name}? This applies \
             to every website in this profile. WebView2 can offer to save passwords after sign-in \
             and autofill saved passwords on matching sites."
        )
    } else {
        format!(
            "Turn off WebView2 password saving for the Astra profile {profile_name}? WebView2 \
             stops offering to save new passwords. {EXISTING_PASSWORDS}"
        )
    }
}

fn remove_prompt(profile_name: &str) -> String {
    format!(
        "Remove all saved WebView2 passwords from the Astra profile {profile_name}? This applies \
         to every website in this profile and cannot be undone.\n\nOther Astra profiles, Windows \
         Credential Manager, and password manager extensions keep their own entries."
    )
}

pub(crate) fn report_saved_password_cleanup(hwnd: HWND, ok: bool) {
    let message = if ok {
        "WebView2 reported that saved passwords were cleared for this profile."
    } else {
        "WebView2 could not confirm that it cleared saved passwords for this profile."
    };
    info(hwnd, REMOVE_TITLE, message);
}

pub(crate) fn status_report(core: &ICoreWebView2) -> String {
    profile_report(browser_autofill(core))
}

fn profile_report(state: Option<BrowserAutofill>) -> String {
    let profile = profile_status(state);
    format!(
        "{profile}\n\n{EXISTING_PASSWORDS} Select {REMOVE_TITLE} in {PROFILE_TITLE} to clear \
         those entries.\n\nAstra has no built-in password vault. A trusted extension may provide its \
         own vault and website autofill, depending on WebView2 compatibility.\n\nWindows Credential \
         Manager stores entries for your Windows account across apps and profiles. Its entries \
         are not used for Astra website autofill."
    )
}

pub(super) fn show(site: &Site) {
    if site.checked_source().is_none() {
        return;
    }
    let message = prompt(browser_autofill(&site.core));
    if confirm(site.hwnd, TITLE, &message) && site.checked_source().is_some() {
        open_or_report(site.hwnd);
    }
}

fn open_or_report(hwnd: HWND) {
    if open_manager().is_err() {
        info(
            hwnd,
            TITLE,
            "Windows could not open Credential Manager. Look for it in Control Panel.",
        );
    }
}

// No site address, username, profile identifier or page-supplied arguments.
fn open_manager() -> windows::core::Result<()> {
    // SAFETY: The browser UI thread has initialized COM. The fixed canonical
    // name is static and the panel interface stays on the calling apartment.
    unsafe {
        let panel: IOpenControlPanel =
            CoCreateInstance(&OpenControlPanel, None, CLSCTX_INPROC_SERVER)?;
        panel.Open(w!("Microsoft.CredentialManager"), PCWSTR::null(), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_preferences_are_not_reported_as_disabled() {
        assert!(prompt(None).contains("could not verify"));
        let disabled = prompt(Some(BrowserAutofill {
            password_autosave: false,
            general_autofill: false,
        }));
        assert!(disabled.contains("are off"));
        assert!(disabled.contains(EXISTING_PASSWORDS));
        assert!(disabled.contains("across apps and profiles"));
        assert!(disabled.contains("does not read"));
    }

    #[test]
    fn password_saving_is_independent_of_general_autofill() {
        let state = |password_autosave, general_autofill| {
            Some(BrowserAutofill {
                password_autosave,
                general_autofill,
            })
        };
        assert!(profile_status(state(true, false))
            .contains("password autosave is on. General autofill is off."));
        for saving in [true, false] {
            assert!(profile_status(state(saving, true)).starts_with("Warning"));
        }
    }

    #[test]
    fn saving_confirmation_explains_profile_scope_and_existing_passwords() {
        let enable = saving_prompt("Work Profile", true);
        assert!(enable
            .starts_with("Turn on WebView2 password saving for the Astra profile Work Profile?"));
        assert!(enable.contains("every website in this profile"));
        assert!(enable.contains("offer to save passwords after sign-in"));
        let disable = saving_prompt("Work Profile", false);
        assert!(disable
            .starts_with("Turn off WebView2 password saving for the Astra profile Work Profile?"));
        assert!(disable.contains(EXISTING_PASSWORDS));
    }

    #[test]
    fn failed_preference_read_reports_unavailable_status_and_storage_scope() {
        let report = profile_report(None);
        assert!(report.starts_with("Astra could not verify"));
        assert!(report.contains(EXISTING_PASSWORDS));
        assert!(report.contains("Select Remove saved WebView2 passwords in Passwords and autofill"));
        assert!(report.contains("across apps and profiles"));
        assert!(report.contains("depending on WebView2 compatibility"));
        assert!(report.contains("are not used for Astra website autofill"));
    }

    #[test]
    fn cleanup_confirmation_identifies_the_profile_and_affected_entries() {
        let prompt = remove_prompt("Work Profile");
        assert!(prompt.starts_with(
            "Remove all saved WebView2 passwords from the Astra profile Work Profile?"
        ));
        assert!(prompt.contains("every website in this profile and cannot be undone"));
        assert!(prompt.contains(
            "Other Astra profiles, Windows Credential Manager, and password manager extensions keep their own entries."
        ));
    }
}
