mod group_editor;
mod organization;

use model::{navigation, Action, Session, State, Window};
use ui::dialog::{self, ChoiceIcon};
use windows_sys::Win32::Foundation::HWND;

pub fn run(hwnd: HWND, state: &mut State, wid: u64, id: u64, action: Action) -> bool {
    let session = &mut state.session;
    match action {
        Action::NextTab | Action::PrevTab => {
            session.cycle(wid, action == Action::NextTab);
        }
        Action::SelectIndex(index) => {
            let tab = session.window(wid).and_then(|window| {
                let mut visible = window.visible_tabs();
                let tab = if index == 8 {
                    visible.last()
                } else {
                    visible.nth(index)
                };
                tab.map(|tab| tab.id)
            });
            if let Some(tab) = tab {
                session.select(tab);
            }
        }
        Action::Select(tab) => session.select(tab),
        Action::Pin => {
            session.toggle_pin(id);
        }
        Action::Duplicate => {
            session.duplicate(id);
        }
        Action::CloseRight => session.close_right(id),
        Action::CloseOthers => session.close_others(id),
        Action::KeepAwake => {
            if let Some(tab) = session.tab_mut(id) {
                tab.keep_awake = !tab.keep_awake;
            }
        }
        Action::Detach => {
            if session.detach(id).is_none() && session.tab(id).is_some() {
                dialog::info(
                    hwnd,
                    "Move tab",
                    "Open another tab before moving this tab to a new window.",
                );
            }
        }
        Action::Ungroup => session.set_group(id, None),
        Action::ToggleGroup(group) => session.toggle_group(wid, group),
        Action::Workspace => workspace(hwnd, session, wid, id),
        Action::Organize => organization::review(hwnd, session, wid),
        Action::MoveLeft | Action::MoveRight => {
            move_tab(session, wid, id, action == Action::MoveRight);
        }
        Action::Split => split(hwnd, session, wid, id),
        Action::Mute => {
            if let Some(tab) = session.tab_mut(id) {
                tab.muted = !tab.muted;
            }
        }
        Action::MuteSite => {
            if let Some(tab) = session.tab(id) {
                let origin = navigation::origin(&tab.url);
                let muted_sites = &mut state.settings.muted_sites;
                if !origin.is_empty() && !muted_sites.remove(&origin) {
                    muted_sites.insert(origin);
                }
            }
        }
        _ => return false,
    }
    true
}

pub(super) enum GroupOutcome {
    Nothing,
    Focus(u64),
    Close(u64),
    SaveAndClose(u64),
}

pub(super) fn group_action(
    hwnd: HWND,
    session: &mut Session,
    wid: u64,
    id: u64,
    action: Action,
    private: bool,
) -> GroupOutcome {
    use self::GroupOutcome::{Close, Focus, Nothing};

    let Some(window) = session.window(wid) else {
        return Nothing;
    };
    if matches!(
        action,
        Action::Group | Action::NewGroup | Action::AddToGroup(_)
    ) && !window.tabs.iter().any(|tab| tab.id == id)
    {
        return Nothing;
    }
    let action = if action == Action::Group {
        let Some(choice) = choose_group(hwnd, window, id) else {
            return Nothing;
        };
        choice
    } else {
        action
    };

    match action {
        Action::SavedGroups if !private => saved_groups(hwnd, session, wid).map_or(Nothing, Focus),
        Action::NewGroup => {
            if let Some((name, color)) = new_group_details(hwnd, window, id) {
                if let Some(group) = session.create_group(id, name, color) {
                    session.suggest_group_name(wid, group);
                }
            }
            Nothing
        }
        Action::AddToGroup(group) => {
            session.set_group(id, Some(group));
            session.suggest_group_name(wid, group);
            Nothing
        }
        Action::EditGroup(gid) => {
            let Some(group) = window.groups.iter().find(|group| group.id == gid) else {
                return Nothing;
            };
            if !window
                .group_tabs(gid)
                .any(|tab| tab.workspace == window.workspace)
            {
                return Nothing;
            }
            let saved = (!private).then(|| {
                session
                    .saved_groups
                    .iter()
                    .any(|group| group.source_group == gid)
            });
            let selection =
                crate::frame::with_action_flyout(hwnd, Action::ToggleGroup(gid), || {
                    group_editor::show(hwnd, &group.name, &group.color, false, saved)
                });
            let Some(selection) = selection else {
                return Nothing;
            };
            let recolor = selection.color != group.color;
            if selection.name != group.name {
                session.rename_group(wid, gid, selection.name);
                session.suggest_group_name(wid, gid);
            }
            if recolor {
                session.recolor_group(wid, gid, selection.color);
            }
            match selection.action {
                group_editor::Action::Save => Nothing,
                group_editor::Action::NewTab => session
                    .new_tab_in_group(wid, gid)
                    .map_or(Nothing, |_| Focus(wid)),
                group_editor::Action::MoveWindow => session
                    .move_group_to_new_window(wid, gid)
                    .map_or(Nothing, Focus),
                group_editor::Action::Ungroup => {
                    session.ungroup(wid, gid);
                    Nothing
                }
                group_editor::Action::CloseTabs => Close(gid),
                group_editor::Action::SaveGroup => {
                    if !session.save_group(wid, gid) {
                        saved_group_unavailable(hwnd);
                    }
                    Nothing
                }
                group_editor::Action::SaveAndClose => GroupOutcome::SaveAndClose(gid),
            }
        }
        _ => Nothing,
    }
}

pub(super) fn saved_group_unavailable(hwnd: HWND) {
    dialog::info(
        hwnd,
        "Save group",
        "This group has no tabs available to save.",
    );
}

fn saved_groups(hwnd: HWND, session: &mut Session, wid: u64) -> Option<u64> {
    if session.saved_groups.is_empty() {
        dialog::info(
            hwnd,
            "Saved tab groups",
            "Open a tab group's editor and choose Save group to add it here.",
        );
        return None;
    }
    while !session.saved_groups.is_empty() {
        let labels: Vec<_> = session
            .saved_groups
            .iter()
            .map(|group| {
                let name = if group.name.is_empty() {
                    "Group"
                } else {
                    &group.name
                };
                let count = group.tabs.len();
                let unit = if count == 1 { "tab" } else { "tabs" };
                format!("{name} · {count} {unit}")
            })
            .collect();
        let icons = vec![ChoiceIcon::Folder; labels.len()];
        let index = dialog::choose_with_icons(hwnd, "Saved tab groups", "", &labels, None, &icons)?;
        let commands = ["Open group".to_owned(), "Delete saved group…".to_owned()];
        match dialog::choose_with_icons(
            hwnd,
            &labels[index],
            "",
            &commands,
            None,
            &[ChoiceIcon::Folder, ChoiceIcon::Warning],
        ) {
            Some(0) => return session.reopen_saved_group(wid, index),
            Some(1) if dialog::confirm(hwnd, "Delete saved group?", &labels[index]) => {
                session.saved_groups.remove(index);
            }
            _ => {}
        }
    }
    None
}

fn new_group_details(hwnd: HWND, window: &Window, id: u64) -> Option<(String, String)> {
    const COLORS: [&str; 6] = [
        "#395BD9", "#168577", "#8B54C1", "#BC6A25", "#C04F76", "#477B35",
    ];
    let color = COLORS[window.groups.len() % COLORS.len()];
    let suggested = window
        .tabs
        .iter()
        .find(|tab| tab.id == id)
        .and_then(model::Tab::group_site_label)
        .unwrap_or_default();
    let selection = crate::frame::with_action_flyout(hwnd, Action::Select(id), || {
        group_editor::show(hwnd, &suggested, color, true, None)
    })?;
    let name = if selection.name == suggested {
        String::new()
    } else {
        selection.name
    };
    Some((name, selection.color))
}

pub(super) fn new_selection_group(
    hwnd: HWND,
    session: &mut Session,
    wid: u64,
    target: u64,
    selected: &[u64],
) {
    let Some((name, color)) = session
        .window(wid)
        .and_then(|window| new_group_details(hwnd, window, target))
    else {
        return;
    };
    if let Some(group) = session.create_group_for_tabs(wid, selected, name, color) {
        session.suggest_group_name(wid, group);
    }
}

pub(super) fn move_selection_to_workspace(
    hwnd: HWND,
    session: &mut Session,
    wid: u64,
    selected: &[u64],
) {
    let Some(window) = session.window(wid) else {
        return;
    };
    if let Some(name) = choose_workspace(
        hwnd,
        "Move selected tabs to workspace",
        session,
        wid,
        Some(&window.workspace),
    ) {
        session.move_tabs_to_workspace(wid, selected, name);
    }
}

fn choose_group(hwnd: HWND, window: &Window, tab: u64) -> Option<Action> {
    let mut choices = vec!["Create a group…".to_owned()];
    choices.extend(window.groups.iter().map(|group| {
        let name = group.name.trim();
        if name.is_empty() { "Group" } else { name }.to_owned()
    }));
    let mut icons = vec![ChoiceIcon::Folder; choices.len()];
    icons[0] = ChoiceIcon::Add;
    let index = crate::frame::with_action_flyout(hwnd, Action::Select(tab), || {
        dialog::choose_with_icons(hwnd, "Tab group", "", &choices, None, &icons)
    })?;
    match index {
        0 => Some(Action::NewGroup),
        index => window
            .groups
            .get(index - 1)
            .map(|group| Action::AddToGroup(group.id)),
    }
}

fn workspace(hwnd: HWND, session: &mut Session, wid: u64, id: u64) {
    let Some(window) = session.window(wid) else {
        return;
    };
    let Some(tab) = window.tabs.iter().find(|tab| tab.id == id) else {
        open_workspace(hwnd, session, wid);
        return;
    };
    let choices = [
        "Switch or create a workspace".to_owned(),
        "Move this tab to a workspace".to_owned(),
    ];
    match dialog::pick(hwnd, "Workspaces", &choices) {
        Some(0) => open_workspace(hwnd, session, wid),
        Some(1) => {
            if let Some(name) = choose_workspace(
                hwnd,
                "Move tab to workspace",
                session,
                wid,
                Some(&tab.workspace),
            ) {
                session.move_to_workspace(id, name);
            }
        }
        _ => {}
    }
}

fn open_workspace(hwnd: HWND, session: &mut Session, wid: u64) {
    let Some(name) = choose_workspace(hwnd, "Open workspace", session, wid, None) else {
        return;
    };
    session.set_workspace(wid, name);
    if session
        .window(wid)
        .is_some_and(|window| !window.workspace.is_empty() && window.active == 0)
    {
        // Workspace names live on their tabs, so seed a new workspace with the start page.
        session.new_tab(wid, String::new(), true);
    }
}

fn choose_workspace(
    hwnd: HWND,
    title: &str,
    session: &Session,
    wid: u64,
    excluded: Option<&str>,
) -> Option<String> {
    let window = session.window(wid)?;
    let workspaces: Vec<_> = window
        .workspaces()
        .into_iter()
        .filter(|name| Some(*name) != excluded)
        .collect();
    let mut choices = vec!["Create a workspace…".to_owned()];
    choices.extend(workspaces.iter().map(|name| {
        if name.is_empty() {
            "Default".to_owned()
        } else {
            (*name).to_owned()
        }
    }));
    match dialog::pick(hwnd, title, &choices)? {
        0 => ask_name(hwnd, "New workspace", "Workspace name").map(|name| {
            if name.eq_ignore_ascii_case("Default") {
                String::new()
            } else {
                name
            }
        }),
        index => workspaces.get(index - 1).map(|name| (*name).to_owned()),
    }
}

fn ask_name(hwnd: HWND, title: &str, prompt: &str) -> Option<String> {
    let input = dialog::ask(hwnd, title, prompt, "")?;
    let name: String = input
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(512)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        dialog::info(hwnd, title, "Enter a name to continue.");
        return None;
    }
    Some(name.to_owned())
}

fn move_tab(session: &mut Session, wid: u64, id: u64, right: bool) {
    let Some(window) = session.window(wid) else {
        return;
    };
    let Some(index) = window.tabs.iter().position(|tab| tab.id == id) else {
        return;
    };
    let tab = &window.tabs[index];
    let matches = |candidate: &model::Tab| {
        candidate.workspace == tab.workspace && candidate.pinned == tab.pinned
    };
    let destination = if right {
        window.tabs[index + 1..]
            .iter()
            .position(matches)
            .map(|offset| index + 1 + offset)
    } else {
        window.tabs[..index].iter().rposition(matches)
    };
    if let Some(destination) = destination {
        session.move_tab(id, wid, destination);
    }
}

fn split(hwnd: HWND, session: &mut Session, wid: u64, id: u64) {
    let Some(window) = session.window(wid) else {
        return;
    };
    if window.split.is_some() && (window.active == id || window.split == Some(id)) {
        session.toggle_split(wid, id);
        return;
    }

    let mut web_tabs = window
        .tabs
        .iter()
        .filter(|tab| tab.workspace == window.workspace && navigation::allowed(&tab.url));
    let active = web_tabs.clone().find(|tab| tab.id == window.active);
    let target = web_tabs.clone().find(|tab| tab.id == id);
    let pair = match (active, target) {
        (Some(active), Some(target)) if active.id != target.id => Some((active, target)),
        (_, Some(target)) => web_tabs
            .find(|tab| tab.id != target.id)
            .map(|tab| (target, tab)),
        (_, None) if window.active == id => web_tabs.next().zip(web_tabs.next()),
        _ => None,
    }
    .map(|(primary, secondary)| (primary.id, secondary.id));
    if let Some((primary, secondary)) = pair {
        if window.active != primary {
            session.select(primary);
        }
        if session
            .window(wid)
            .is_some_and(|window| window.split != Some(secondary))
        {
            session.toggle_split(wid, secondary);
        }
    } else {
        dialog::info(
            hwnd,
            "Split view",
            "Open two web tabs in this workspace, then drag one to the left or right edge of the page.",
        );
    }
}
