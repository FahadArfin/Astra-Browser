//! Choose which saved pages can start before creating any WebView.
use model::{Session, Tab, Window};
use std::ptr::null_mut;
use ui::dialog;

pub(super) fn restore(session: &mut Session, interactive: bool) -> Result<(), String> {
    let tabs = session.windows.iter().map(|w| w.tabs.len()).sum();
    match interactive.then(|| dialog::restore_tabs(tabs)).flatten() {
        Some(true) => {} // Normal restore loads visible pages only.
        Some(false) => {
            let before =
                session.closed.len() + session.closed_windows.len() + session.windows.len();
            session.closed_windows.append(&mut session.windows);
            session.trim_closed();
            let omitted = before - session.closed.len() - session.closed_windows.len();
            if omitted > 0 && !dialog::confirm(
                null_mut(),
                "Some windows or tabs would be lost",
                &format!(
                    "Starting fresh will remove {omitted} entries from recently closed tabs and windows. Continue?"
                ),
            ) {
                // Abort before saving so the original session is still recoverable.
                return Err("Recovery canceled. Reopen Astra to restore your tabs.".into());
            }
        }
        None => pause(session),
    }
    Ok(())
}

fn pause(session: &mut Session) {
    // Only active and split panes create controllers during restore. Keep the
    // original tabs, groups and streaming pairs, and reuse a native start page
    // where possible so repeated crashes don't accumulate blank tabs.
    let blank_id = |window: &Window| {
        window
            .tabs
            .iter()
            .find(|tab| {
                tab.workspace == window.workspace && tab.url.is_empty() && tab.group.is_none()
            })
            .map(|tab| tab.id)
    };
    let needed = session
        .windows
        .iter()
        .filter(|window| blank_id(window).is_none())
        .count();
    let mut ids = if needed == 0 {
        Vec::new()
    } else {
        session.alloc_many(needed)
    }
    .into_iter();
    for window in &mut session.windows {
        window.split = None;
        if let Some(id) = blank_id(window) {
            window.active = id;
        } else {
            let id = ids.next().expect("one reserved ID per window");
            window.tabs.push(Tab {
                id,
                workspace: window.workspace.clone(),
                ..Tab::default()
            });
            window.active = id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismissed_recovery_pauses_split_panes_without_duplicating_blank_tabs() {
        let mut session = Session::default();
        let first = session.new_window("https://one.invalid/".into());
        let second = session.new_window("https://two.invalid/".into());
        let other = session.new_tab(first, "https://three.invalid/".into(), false);
        session.toggle_split(first, other);
        restore(&mut session, false).unwrap();
        assert!(session.windows.iter().all(|w| w.split.is_none()));
        assert!(session
            .window(second)
            .unwrap()
            .active_tab()
            .unwrap()
            .url
            .is_empty());
        restore(&mut session, false).unwrap();
        let paused_ids: Vec<_> = session.windows.iter().map(|window| window.active).collect();
        restore(&mut session, false).unwrap();
        assert_eq!(
            session
                .windows
                .iter()
                .map(|window| window.active)
                .collect::<Vec<_>>(),
            paused_ids
        );
        assert!(session
            .windows
            .iter()
            .all(|w| w.active_tab().unwrap().url.is_empty()));
        assert_eq!(session.windows[0].tabs.len(), 3);
        assert_eq!(session.windows[1].tabs.len(), 2);
        assert_eq!(session.tab(other).unwrap().url, "https://three.invalid/");
    }
}
