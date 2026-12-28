//! Local sign-in organizer for sites already open in this Astra profile.

use crate::platform;
use model::{navigation, State};
use std::collections::BTreeMap;
use std::mem::size_of;
use std::ptr::null_mut;
use ui::dialog::{confirm, info, pick};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Controls::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CANCEL_BUTTON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TDF_USE_COMMAND_LINKS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::IDCANCEL;

const TITLE: &str = "Sign in to your sites";
const GUIDANCE: &str = "Imported tabs carry page addresses. Sign-ins stay with the original browser profile. Use the website’s sign-in flow to start a session in Astra. Your Astra profile can keep you signed in when the site allows it.";

struct Site {
    preferred_tab: u64,
    preference: (bool, bool),
    tabs: usize,
}

#[repr(i32)]
#[derive(Clone, Copy)]
enum Choice {
    Existing = 100,
    New = 101,
    External = 102,
}

pub fn show(hwnd: HWND, state: &mut State, wid: u64) -> Option<u64> {
    let sites: Vec<_> = workspace_sites(state, wid).into_iter().collect();
    if sites.is_empty() {
        info(
            hwnd,
            TITLE,
            "Open or import HTTPS pages to find their sites here. Imported tabs carry page addresses. Sign-ins stay with the original browser profile.",
        );
        return None;
    }

    let labels: Vec<_> = sites
        .iter()
        .map(|(origin, site)| {
            let unit = if site.tabs == 1 { "tab" } else { "tabs" };
            format!("{origin} · {} {unit}", site.tabs)
        })
        .collect();
    let (origin, site) = sites.get(pick(hwnd, TITLE, &labels)?)?;
    let home = format!("{origin}/");
    match choose_action(hwnd, origin)? {
        Choice::Existing => select_existing(state, site),
        Choice::New => open_home(state, wid, home),
        Choice::External => {
            let prompt = format!(
                "Open this site in your default browser? Windows will hand off only the site’s home address.\n\n{home}"
            );
            if confirm(hwnd, "Open in default browser", &prompt)
                && !platform::open_external(hwnd, &home)
            {
                info(hwnd, TITLE, "Windows could not open the default browser.");
            }
            None
        }
    }
}

pub fn has_sites(state: &State) -> bool {
    state
        .session
        .windows
        .iter()
        .flat_map(|window| &window.tabs)
        .any(|tab| site_url(&tab.url).is_some())
}

fn site_url(input: &str) -> Option<url::Url> {
    navigation::web_url(input).filter(|url| url.scheme() == "https")
}

fn workspace_sites(state: &State, wid: u64) -> BTreeMap<String, Site> {
    let mut sites: BTreeMap<String, Site> = BTreeMap::new();
    for window in &state.session.windows {
        for tab in &window.tabs {
            let Some(url) = site_url(&tab.url) else {
                continue;
            };
            // Prefer a selected tab so returning to a site can resume work in progress.
            // Within the same rank, favor this window and keep the first tab on ties.
            let preference = (window.active == tab.id, window.id == wid);
            let site = sites
                .entry(url.origin().ascii_serialization())
                .or_insert(Site {
                    preferred_tab: tab.id,
                    preference,
                    tabs: 0,
                });
            site.tabs += 1;
            if preference > site.preference {
                site.preferred_tab = tab.id;
                site.preference = preference;
            }
        }
    }
    sites
}

fn select_existing(state: &mut State, site: &Site) -> Option<u64> {
    state.session.tab(site.preferred_tab)?;
    state.session.select(site.preferred_tab);
    Some(site.preferred_tab)
}

fn open_home(state: &mut State, wid: u64, home: String) -> Option<u64> {
    let id = state.session.new_tab(wid, home, true);
    (id != 0).then_some(id)
}

fn choose_action(hwnd: HWND, origin: &str) -> Option<Choice> {
    let options = [
        (
            Choice::Existing,
            "Return to a tab in Astra\nContinue in an open tab for this site.",
        ),
        (
            Choice::New,
            "Open the site in a new Astra tab\nStart at the site’s home page and follow its sign-in flow.",
        ),
        (
            Choice::External,
            "Open the site in your default browser\nContinue there with that browser’s profile and sign-ins.",
        ),
    ];
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let title = wide(TITLE);
    let heading = wide(origin);
    let guidance = wide(GUIDANCE);
    let labels = options.map(|(_, label)| wide(label));
    let buttons: [_; 3] = std::array::from_fn(|index| TASKDIALOG_BUTTON {
        nButtonID: options[index].0 as i32,
        pszButtonText: labels[index].as_ptr(),
    });
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: hwnd,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION
            | TDF_POSITION_RELATIVE_TO_WINDOW
            | TDF_USE_COMMAND_LINKS,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: title.as_ptr(),
        pszMainInstruction: heading.as_ptr(),
        pszContent: guidance.as_ptr(),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL,
        cxWidth: 310,
        ..TASKDIALOGCONFIG::default()
    };
    let mut selected = IDCANCEL;
    let result = unsafe { TaskDialogIndirect(&config, &mut selected, null_mut(), null_mut()) };
    if result < 0 {
        info(hwnd, TITLE, "Windows could not open the sign-in options.");
        return None;
    }
    options
        .iter()
        .find_map(|(choice, _)| (*choice as i32 == selected).then_some(*choice))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_group_canonical_origins_and_keep_ports_distinct() {
        let mut state = State::default();
        let window = state
            .session
            .new_window("https://EXAMPLE.test:443/inbox?code=secret".into());
        let first_tab = state.session.window(window).unwrap().active;
        state
            .session
            .new_tab(window, "https://example.test/billing#private".into(), false);
        state
            .session
            .new_tab(window, "https://example.test:8443/settings".into(), false);
        state
            .session
            .new_tab(window, "https://dev.example.test/".into(), false);
        state
            .session
            .new_tab(window, "https://[::1]:8443/".into(), false);
        state
            .session
            .new_tab(window, "http://example.test/".into(), false);
        state.session.new_tab(
            window,
            "https://someone:password@private.test/".into(),
            false,
        );
        state
            .session
            .new_tab(window, "file:///C:/private".into(), false);
        state.session.new_tab(window, String::new(), false);
        state
            .session
            .new_window("https://example.test/other-window".into());

        let sites = workspace_sites(&state, window);
        assert_eq!(sites.len(), 4);
        assert_eq!(sites["https://example.test"].tabs, 3);
        assert_eq!(sites["https://example.test"].preferred_tab, first_tab);
        assert_eq!(sites["https://example.test:8443"].tabs, 1);
        assert_eq!(sites["https://dev.example.test"].tabs, 1);
        assert_eq!(sites["https://[::1]:8443"].tabs, 1);
    }

    #[test]
    fn returning_to_a_site_prefers_selected_tabs_then_the_current_window() {
        let mut state = State::default();
        let earlier = state.session.new_window("https://elsewhere.test/".into());
        let remote = state
            .session
            .new_tab(earlier, "https://example.test/return".into(), false);
        let current = state
            .session
            .new_window("https://example.test:8443/".into());
        let local_first =
            state
                .session
                .new_tab(current, "https://example.test/inbox".into(), false);
        let local_later =
            state
                .session
                .new_tab(current, "https://example.test/settings".into(), false);
        let origin = "https://example.test";

        let sites = workspace_sites(&state, current);
        assert_eq!(sites[origin].tabs, 3);
        assert_eq!(sites[origin].preferred_tab, local_first);

        state.session.select(remote);
        let sites = workspace_sites(&state, current);
        assert_eq!(select_existing(&mut state, &sites[origin]), Some(remote));

        state.session.select(local_later);
        let sites = workspace_sites(&state, current);
        assert_eq!(
            select_existing(&mut state, &sites[origin]),
            Some(local_later)
        );
    }

    #[test]
    fn selecting_an_existing_tab_and_starting_at_home_preserve_original_addresses() {
        let mut state = State::default();
        let original = "https://example.test:8443/return-to?view=grid#section";
        let other = state.session.new_window("https://elsewhere.test/".into());
        let window = state.session.new_window(original.into());
        let first_tab = state.session.window(window).unwrap().active;
        let recent = state
            .session
            .new_tab(window, "https://example.test:8443/recent".into(), true);
        let (origin, site) = workspace_sites(&state, other)
            .remove_entry("https://example.test:8443")
            .unwrap();

        assert_eq!(select_existing(&mut state, &site), Some(recent));
        assert_eq!(state.session.window(window).unwrap().active, recent);
        let tab = open_home(&mut state, other, format!("{origin}/")).unwrap();
        assert_eq!(state.session.window(other).unwrap().active, tab);
        assert_eq!(
            state.session.tab(tab).unwrap().url,
            "https://example.test:8443/"
        );
        assert_eq!(state.session.tab(first_tab).unwrap().url, original);
    }
}
