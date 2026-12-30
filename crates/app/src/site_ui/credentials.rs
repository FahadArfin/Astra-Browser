//! Profile password and form autofill controls and handoff to Windows Credential Manager.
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
const ADDRESS_AUTOFILL_TITLE: &str = "Address autofill";
const PAYMENT_AUTOFILL_UNAVAILABLE: &str = "Payment card autofill is unavailable in WebView2.";
pub(crate) const STATUS_TITLE: &str = "Built-in password and autofill status";
const REMOVE_TITLE: &str = "Remove saved WebView2 passwords";
const REMOVE_AUTOFILL_TITLE: &str = "Remove saved WebView2 form data";
const EXISTING_PASSWORDS: &str =
    "WebView2 can still autofill previously saved passwords when password autosave is off.";

#[derive(Clone, Copy)]
pub(crate) enum AutofillPreference {
    PasswordSaving,
    GeneralAutofill,
}

impl AutofillPreference {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::PasswordSaving => "WebView2 password saving",
            Self::GeneralAutofill => "WebView2 general autofill",
        }
    }

    fn prompt(self, profile_name: &str, enabled: bool) -> String {
        match self {
            Self::PasswordSaving => saving_prompt(profile_name, enabled),
            Self::GeneralAutofill => autofill_prompt(profile_name, enabled),
        }
    }

    fn action(self, state: PreferenceState) -> String {
        match (state.current, state.saved) {
            (true, _) => format!("Turn off {}…", self.title()),
            (false, true) => format!("Keep {} off after restart…", self.title()),
            (false, false) => format!("Turn on {}…", self.title()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PreferenceState {
    pub current: bool,
    pub saved: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct ProfileOptions<'a> {
    pub name: &'a str,
    pub password_saving: PreferenceState,
    pub general_autofill: PreferenceState,
}

pub(crate) enum PasswordManagerAction {
    ViewStatus,
    OpenExtension,
    Extensions,
    ClearSavedPasswords,
    ClearSavedAutofill,
    SetAutofill(AutofillPreference, bool),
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
        }) => "WebView2 password autosave and general autofill are both on for this profile.",
        Some(BrowserAutofill {
            password_autosave: true,
            ..
        }) => "WebView2 password autosave is on. General autofill is off.",
        Some(_) => "WebView2 password autosave is off. General autofill is on.",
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

/// Only regular profiles expose WebView2 form saving and removal.
pub(crate) fn show_profile(
    hwnd: HWND,
    core: Option<&ICoreWebView2>,
    profile: Option<ProfileOptions<'_>>,
) -> Option<PasswordManagerAction> {
    let mut actions = vec![
        "View built-in password and autofill status".into(),
        "Open password manager extension…".into(),
        "Open Extensions to review a password manager…".into(),
        "Open Windows Credential Manager…".into(),
    ];
    if let Some(profile) = profile {
        actions.push(format!("{REMOVE_TITLE}…"));
        actions.push(AutofillPreference::PasswordSaving.action(profile.password_saving));
        actions.push(format!("{REMOVE_AUTOFILL_TITLE}…"));
        actions.push(AutofillPreference::GeneralAutofill.action(profile.general_autofill));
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
                let confirmed = profile.is_some_and(|profile| {
                    confirm(hwnd, REMOVE_TITLE, &remove_prompt(profile.name))
                });
                if confirmed {
                    return Some(PasswordManagerAction::ClearSavedPasswords);
                }
            }
            Some(6) => {
                if let Some(action) = confirm_autofill_removal(hwnd, profile?.name) {
                    return Some(action);
                }
            }
            Some(index @ (5 | 7)) => {
                let profile = profile?;
                let (preference, state) = if index == 5 {
                    (AutofillPreference::PasswordSaving, profile.password_saving)
                } else {
                    (
                        AutofillPreference::GeneralAutofill,
                        profile.general_autofill,
                    )
                };
                if let Some(action) = confirm_preference(hwnd, profile.name, preference, state) {
                    return Some(action);
                }
            }
            _ => return None,
        }
    }
}

pub(crate) fn show_address_autofill(
    hwnd: HWND,
    profile: ProfileOptions<'_>,
) -> Option<PasswordManagerAction> {
    let preference = AutofillPreference::GeneralAutofill;
    let actions = [
        preference.action(profile.general_autofill),
        format!("{REMOVE_AUTOFILL_TITLE}…"),
    ];
    loop {
        let action = match pick(hwnd, ADDRESS_AUTOFILL_TITLE, &actions) {
            Some(0) => confirm_preference(hwnd, profile.name, preference, profile.general_autofill),
            Some(1) => confirm_autofill_removal(hwnd, profile.name),
            _ => return None,
        };
        if action.is_some() {
            return action;
        }
    }
}

fn confirm_preference(
    hwnd: HWND,
    profile_name: &str,
    preference: AutofillPreference,
    state: PreferenceState,
) -> Option<PasswordManagerAction> {
    let enable = !state.current && !state.saved;
    confirm(
        hwnd,
        preference.title(),
        &preference.prompt(profile_name, enable),
    )
    .then_some(PasswordManagerAction::SetAutofill(preference, enable))
}

fn confirm_autofill_removal(hwnd: HWND, profile_name: &str) -> Option<PasswordManagerAction> {
    confirm(
        hwnd,
        REMOVE_AUTOFILL_TITLE,
        &remove_autofill_prompt(profile_name),
    )
    .then_some(PasswordManagerAction::ClearSavedAutofill)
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

fn autofill_prompt(profile_name: &str, enabled: bool) -> String {
    if enabled {
        format!(
            "Turn on WebView2 general autofill for the Astra profile {profile_name}? This applies \
             to every website in this profile. WebView2 can save names, street and email addresses, \
             phone numbers, and other form entries, and offer them when you fill out forms. \
             Password saving has its own setting. {PAYMENT_AUTOFILL_UNAVAILABLE}"
        )
    } else {
        format!(
            "Turn off WebView2 general autofill for the Astra profile {profile_name}? WebView2 \
             stops saving and suggesting general form entries. You can remove existing entries \
             using {REMOVE_AUTOFILL_TITLE}."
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

fn remove_autofill_prompt(profile_name: &str) -> String {
    format!(
        "Remove all saved WebView2 general autofill entries from the Astra profile {profile_name}? \
         This applies to every website in this profile and cannot be undone.\n\nIf general autofill \
         stays on, WebView2 can save new form entries. It stores saved passwords separately."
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

pub(crate) fn report_saved_autofill_cleanup(hwnd: HWND, ok: bool) {
    let message = if ok {
        "WebView2 reported that saved general autofill entries were cleared for this profile."
    } else {
        "WebView2 could not confirm that it cleared saved general autofill entries for this profile."
    };
    info(hwnd, REMOVE_AUTOFILL_TITLE, message);
}

pub(crate) fn status_report(core: &ICoreWebView2) -> String {
    profile_report(browser_autofill(core))
}

fn profile_report(state: Option<BrowserAutofill>) -> String {
    let profile = profile_status(state);
    format!(
        "{profile}\n\n{EXISTING_PASSWORDS} Select {REMOVE_TITLE} in {PROFILE_TITLE} to clear \
         those entries. Use {REMOVE_AUTOFILL_TITLE} to clear general form entries, including \
         saved addresses and contact details. {PAYMENT_AUTOFILL_UNAVAILABLE}\n\n\
         Astra has no built-in password vault. A trusted extension may provide its \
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
        assert!(profile_status(state(true, true)).contains("are both on"));
        assert!(profile_status(state(false, true))
            .contains("password autosave is off. General autofill is on."));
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

    #[test]
    fn general_autofill_confirmations_identify_independent_storage() {
        let enable = autofill_prompt("Work Profile", true);
        assert!(enable
            .starts_with("Turn on WebView2 general autofill for the Astra profile Work Profile?"));
        assert!(enable.contains("every website in this profile"));
        assert!(enable.contains("street and email addresses"));
        assert!(enable.contains("Password saving has its own setting"));
        assert!(enable.contains("Payment card autofill is unavailable in WebView2."));

        let disable = autofill_prompt("Work Profile", false);
        assert!(disable.contains("stops saving and suggesting general form entries"));
        assert!(disable.contains(REMOVE_AUTOFILL_TITLE));

        let remove = remove_autofill_prompt("Work Profile");
        assert!(remove.contains("from the Astra profile Work Profile"));
        assert!(remove.contains("cannot be undone"));
        assert!(remove.contains("It stores saved passwords separately."));
    }
}
