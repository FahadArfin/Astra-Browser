//! Choose which saved pages can start before creating any WebView.
use model::{navigation, Session, Tab, Window};
use std::ptr::null_mut;
use ui::dialog;

/// Returns the window to activate when the user chooses an individual page.
pub(super) fn restore(session: &mut Session, interactive: bool) -> Result<Option<u64>, String> {
    if !interactive {
        // With no startup prompt, keep saved pages paused until selected.
        // Eagerly restoring the last active pages can repeat the same crash.
        pause_except(session, None);
        return Ok(None);
    }

    let windows = session.windows.len();
    let tabs: usize = session.windows.iter().map(|w| w.tabs.len()).sum();
    let mut labels = vec![
        format!("Keep all {tabs} tabs paused until selected"),
        format!("Restore all {windows} windows and load the visible pages"),
        "Start fresh and move windows to Reopen closed window".to_owned(),
    ];
    let mut choices = Vec::new();
    for (index, window) in session.windows.iter().enumerate() {
        let Some(active) = window.active_tab().filter(|tab| !tab.url.is_empty()) else {
            continue;
        };
        // Never put restored titles, URL queries or fragments in a native prompt.
        let site = navigation::origin(&active.url);
        labels.push(format!(
            "Load only {site} in window {} and pause the rest",
            index + 1
        ));
        choices.push(window.id);
    }

    // Returning an error aborts startup before App::save, leaving the dirty
    // marker and the original session available for the next launch.
    const CANCEL: &str =
        "Recovery canceled. Open Astra again to choose how to restore the session.";
    let selected = dialog::pick(
        null_mut(),
        "Recover Astra after an unexpected exit",
        &labels,
    )
    .ok_or(CANCEL)?;
    match selected {
        0 => pause_except(session, None),
        1 => {}
        2 => {
            let before = session.closed.len() + session.closed_windows.len() + windows;
            session.closed_windows.append(&mut session.windows);
            session.trim_closed();
            let omitted = before - session.closed.len() - session.closed_windows.len();
            if omitted > 0 && !dialog::confirm(
                null_mut(),
                "Some windows or tabs would be lost",
                &format!(
                    "The recently closed list cannot hold everything. Starting fresh will discard {omitted} entries, which may include whole windows. Continue?\n\nChoose No to exit without saving. Reopen Astra and select paused tabs to keep everything."
                ),
            ) {
                return Err(CANCEL.into());
            }
        }
        index => {
            let window = *choices.get(index - 3).ok_or(CANCEL)?;
            pause_except(session, Some(window));
            return Ok(Some(window));
        }
    }
    Ok(None)
}

fn pause_except(session: &mut Session, keep: Option<u64>) {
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
        .filter(|window| keep != Some(window.id) && blank_id(window).is_none())
        .count();
    let mut ids = if needed == 0 {
        Vec::new()
    } else {
        session.alloc_many(needed)
    }
    .into_iter();
    for window in &mut session.windows {
        window.split = None;
        if keep == Some(window.id) {
            continue;
        }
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
    fn recovery_can_isolate_a_single_page_even_with_split_panes() {
        let mut session = Session::default();
        let first = session.new_window("https://one.invalid/".into());
        let second = session.new_window("https://two.invalid/".into());
        let other = session.new_tab(first, "https://three.invalid/".into(), false);
        session.toggle_split(first, other);
        pause_except(&mut session, Some(first));
        assert!(session.windows.iter().all(|w| w.split.is_none()));
        assert_eq!(
            session.windows[0].active_tab().unwrap().url,
            "https://one.invalid/"
        );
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
