//! Windows owns the credential editor. Astra only reads profile preferences.
use super::{confirm, info, Site};
use engine::extensions::{browser_autofill, BrowserAutofill};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::Shell::{IOpenControlPanel, OpenControlPanel},
    },
};

pub(super) const TITLE: &str = "Password storage and Windows Credential Manager";

fn prompt(state: Option<BrowserAutofill>) -> String {
    let profile = match state {
        None => "Astra could not verify this profile's password and autofill preferences.",
        Some(BrowserAutofill {
            password_autosave: false,
            general_autofill: false,
        }) => "Built-in password saving and general autofill are off for this profile.",
        Some(BrowserAutofill {
            password_autosave: true,
            general_autofill: true,
        }) => "Warning. Built-in password saving and general autofill are both on.",
        Some(BrowserAutofill {
            password_autosave: true,
            ..
        }) => "Warning. Built-in password saving is on. General autofill is off.",
        Some(_) => "Warning. General autofill is on. Built-in password saving is off.",
    };
    format!(
        "{profile}\n\nWindows Credential Manager lets you add and manage credentials for your \
         Windows account across apps and profiles. Astra does not read those entries or use \
         them to fill website forms.\n\nOpen Windows Credential Manager?"
    )
}

pub(super) fn show(site: &Site) {
    if site.checked_source().is_none() {
        return;
    }
    let message = prompt(browser_autofill(&site.core));
    if confirm(site.hwnd, TITLE, &message)
        && site.checked_source().is_some()
        && open_manager().is_err()
    {
        info(
            site.hwnd,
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
        assert!(disabled.contains("across apps and profiles"));
        assert!(disabled.contains("does not read"));
    }

    #[test]
    fn unexpected_runtime_preferences_get_a_warning() {
        for (password_autosave, general_autofill) in [(true, false), (false, true), (true, true)] {
            let message = prompt(Some(BrowserAutofill {
                password_autosave,
                general_autofill,
            }));
            assert!(message.contains("Warning"));
        }
    }
}
