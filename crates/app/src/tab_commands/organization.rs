use model::{navigation, tabs::SiteGroupSuggestion, Session};
use std::collections::HashSet;
use ui::dialog::{self, ChoiceIcon};
use windows_sys::Win32::Foundation::HWND;

const TITLE: &str = "Suggested tab groups";

pub(super) fn review(hwnd: HWND, session: &mut Session, wid: u64) {
    let suggestions = session.suggest_site_groups(wid);
    if suggestions.is_empty() {
        dialog::info(
            hwnd,
            TITLE,
            "No unpinned, ungrouped tabs share a hostname in this workspace.",
        );
        return;
    }

    let mut rows: Vec<_> = suggestions.iter().map(site_row).collect();
    let mut icons = vec![ChoiceIcon::Folder; rows.len()];
    let has_all = rows.len() > 1;
    if has_all {
        rows.insert(0, format!("Review all {} groups…", rows.len()));
        icons.insert(0, ChoiceIcon::Add);
    }

    while let Some(choice) = dialog::choose_with_icons(
        hwnd,
        TITLE,
        "Choose a site to review the tabs Astra can group in this workspace.",
        &rows,
        None,
        &icons,
    ) {
        let approved = if has_all && choice == 0 {
            suggestions.as_slice()
        } else if let Some(suggestion) = suggestions.get(choice - usize::from(has_all)) {
            std::slice::from_ref(suggestion)
        } else {
            return;
        };
        let (question, detail) = match approved {
            [site] => (
                "Create tab group?",
                format!(
                    "{}\n\n{}",
                    site_row(site),
                    member_labels(session, wid, site)
                ),
            ),
            _ => (
                "Create suggested tab groups?",
                approved.iter().map(site_row).collect::<Vec<_>>().join("\n"),
            ),
        };
        if dialog::confirm(hwnd, question, &detail) {
            let created = session.apply_site_groups(wid, approved);
            if created != approved.len() {
                dialog::info(
                    hwnd,
                    TITLE,
                    &format!("Created {created} of {} selected groups. Review the updated suggestions to group any remaining tabs.", approved.len()),
                );
            }
            break;
        }
    }
}

fn site_row(site: &SiteGroupSuggestion) -> String {
    format!("{}  ·  {} tabs", site.host, site.tabs.len())
}

fn member_labels(session: &Session, wid: u64, site: &SiteGroupSuggestion) -> String {
    let members: HashSet<_> = site.tabs.iter().copied().collect();
    session
        .window(wid)
        .into_iter()
        .flat_map(|window| &window.tabs)
        .filter(|tab| members.contains(&tab.id))
        .map(|tab| {
            let title = if navigation::credentials::sensitive_title(&tab.title) {
                ""
            } else {
                &tab.title
            };
            let url = navigation::storable_url(&tab.url);
            let destination = url.as_ref().map_or(site.host.as_str(), |url| url.as_str());
            crate::library::title_or_url(title, destination)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
