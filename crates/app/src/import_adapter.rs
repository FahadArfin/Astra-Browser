//! Transfer a validated companion import plan into the destination profile.

use crate::profiles::Profile;
use migration::{Bookmark, ExistingData, ExtensionEntry, ImportCounts, ImportPlan, ImportReport};
use model::{Group, Link, Session, State, Tab, Window};
use std::collections::{HashMap, HashSet};
use storage::Store;

pub struct ImportRequest {
    pub plan: ImportPlan,
    pub context: TransferContext,
}

pub struct TransferContext {
    pub source: String,
    pub destination: String,
    pub skipped_preferences: Vec<&'static str>,
    pub conflicting_preferences: Vec<&'static str>,
}

pub struct AppliedImport {
    pub context: TransferContext,
    pub details: AppliedDetails,
}

#[derive(Debug, PartialEq)]
pub struct AppliedDetails {
    pub counts: TransferCounts,
    pub windows: Vec<WindowTransfer>,
    pub search_engine: Option<AppliedPreference<String>>,
    pub home_page: Option<AppliedPreference<()>>,
    pub default_zoom_factor: Option<AppliedPreference<f64>>,
}

#[derive(Debug, PartialEq)]
pub enum AppliedPreference<T> {
    Applied(T),
    AlreadySet(T),
}

#[derive(Debug, PartialEq)]
pub struct WindowTransfer {
    pub tabs: usize,
    pub groups: usize,
    pub pinned_tabs: usize,
    pub muted_tabs: usize,
}

#[derive(Debug, PartialEq)]
pub struct TransferCounts {
    pub imported: ImportCounts,
    pub duplicates: ImportCounts,
    pub unsupported: ImportCounts,
    pub deselected: ImportCounts,
    pub detached_tab_groups: usize,
}

impl From<&ImportReport> for TransferCounts {
    fn from(report: &ImportReport) -> Self {
        Self {
            imported: report.imported,
            duplicates: report.duplicates,
            unsupported: report.unsupported,
            deselected: report.deselected,
            detached_tab_groups: report.detached_tab_groups,
        }
    }
}

#[cfg(test)]
pub fn existing_data(state: &State) -> ExistingData {
    existing_data_for(state, migration::ImportSelection::default())
}

/// A tabs-only preview never needs a copy of the destination history or library.
pub fn existing_data_for(state: &State, selection: migration::ImportSelection) -> ExistingData {
    let mut existing = ExistingData::default();
    if selection.bookmarks {
        existing.bookmark_urls = state
            .bookmarks
            .iter()
            .map(|link| link.url.clone())
            .collect();
        existing.bookmark_folders = existing_folders(state);
    }
    if selection.history {
        existing.history_urls = state.history.iter().map(|link| link.url.clone()).collect();
    }
    if selection.extensions {
        existing.extension_ids = state
            .inventory
            .iter()
            .filter_map(|record| extension_id(record).map(String::from))
            .collect();
    }
    existing
}

pub fn apply(state: &mut State, request: ImportRequest) -> AppliedImport {
    AppliedImport {
        context: request.context,
        details: apply_plan(state, request.plan),
    }
}

pub fn check_window_capacity(existing: usize, incoming: usize) -> Result<(), String> {
    const WINDOW_LIMIT: usize = 32;
    if incoming == 0 || existing.saturating_add(incoming) <= WINDOW_LIMIT {
        return Ok(());
    }
    let remaining = WINDOW_LIMIT.saturating_sub(existing);
    Err(format!(
        "The selection contains {incoming} windows. This destination has room for {remaining} more under the {WINDOW_LIMIT}-window import limit. Go back and select fewer windows or choose another destination."
    ))
}

pub fn apply_to_new_profile(
    profile: &Profile,
    name: &str,
    request: ImportRequest,
) -> Result<AppliedImport, String> {
    check_window_capacity(0, request.plan.windows.len())?;
    let mut next = State::default();
    next.settings.first_run = false;
    let mut before = next.clone();
    before.session.new_window(String::new());

    let report = apply(&mut next, request);
    if next.session.windows.is_empty() {
        next.session = before.session.clone();
    }
    profile.create_import(name, |path| {
        let (store, _, _) = Store::open(path)?;
        store.commit_import(&before, &next)?;
        store.close()
    })?;
    Ok(report)
}

fn apply_plan(state: &mut State, plan: ImportPlan) -> AppliedDetails {
    let ImportPlan {
        windows,
        bookmarks,
        history,
        extensions,
        search_engine,
        home_page,
        default_zoom_factor,
        report,
    } = plan;

    let before = ImportCounts {
        windows: state.session.windows.len(),
        bookmarks: state.bookmarks.len(),
        bookmark_folders: state.bookmark_folders.len(),
        history: state.history.len(),
        extensions: state.inventory.len(),
        ..ImportCounts::default()
    };
    import_windows(&mut state.session, windows);
    if !bookmarks.is_empty() {
        let mut folders = existing_folders(state);
        import_bookmarks(state, &mut folders, &mut Vec::new(), bookmarks);
    }
    state.history.extend(history.into_iter().map(|entry| Link {
        url: entry.url,
        title: entry.title,
        timestamp: entry.last_visit_time as i64,
        ..Link::default()
    }));
    state
        .inventory
        .extend(extensions.into_iter().map(extension_record));
    let windows: Vec<_> = state.session.windows[before.windows..]
        .iter()
        .map(|window| WindowTransfer {
            tabs: window.tabs.len(),
            groups: window.groups.len(),
            pinned_tabs: window.tabs.iter().filter(|tab| tab.pinned).count(),
            muted_tabs: window.tabs.iter().filter(|tab| tab.muted).count(),
        })
        .collect();
    let mut counts = TransferCounts::from(&report);
    counts.imported = ImportCounts {
        windows: windows.len(),
        tabs: windows.iter().map(|window| window.tabs).sum(),
        groups: windows.iter().map(|window| window.groups).sum(),
        bookmarks: state.bookmarks.len() - before.bookmarks,
        bookmark_folders: state.bookmark_folders.len() - before.bookmark_folders,
        history: state.history.len() - before.history,
        extensions: state.inventory.len() - before.extensions,
    };
    AppliedDetails {
        counts,
        windows,
        search_engine: apply_preference(&mut state.settings.search, search_engine, String::clone),
        home_page: apply_preference(&mut state.settings.home, home_page, |_| ()),
        default_zoom_factor: apply_preference(
            &mut state.settings.default_zoom,
            default_zoom_factor,
            |factor| *factor,
        ),
    }
}

fn apply_preference<T: PartialEq, U>(
    destination: &mut T,
    selected: Option<T>,
    describe: impl FnOnce(&T) -> U,
) -> Option<AppliedPreference<U>> {
    let value = selected?;
    let summary = describe(&value);
    if *destination == value {
        Some(AppliedPreference::AlreadySet(summary))
    } else {
        *destination = value;
        Some(AppliedPreference::Applied(summary))
    }
}

fn import_windows(session: &mut Session, mut windows: Vec<migration::Window>) {
    if windows.is_empty() {
        return;
    }
    // A fresh profile launches this window first. Merges keep the existing window order.
    if let Some(focused) = windows.iter().position(|window| window.focused) {
        windows[..=focused].rotate_right(1);
    }
    let count = windows
        .iter()
        .map(|window| 1 + window.tabs.len() + window.groups.len())
        .sum();
    let mut ids = session.alloc_many(count).into_iter();

    for source in windows {
        let id = ids.next().expect("reserved window ID");
        let mut group_ids = HashMap::with_capacity(source.groups.len());
        let groups = source
            .groups
            .into_iter()
            .map(|group| {
                let id = ids.next().expect("reserved group ID");
                group_ids.insert(group.id, id);
                Group {
                    id,
                    name: group.title,
                    auto_name: Some(false),
                    color: group.color,
                    collapsed: group.collapsed,
                }
            })
            .collect();

        let mut active = 0;
        let tabs = source
            .tabs
            .into_iter()
            .map(|tab| {
                let id = ids.next().expect("reserved tab ID");
                if tab.active {
                    active = id;
                }
                let native = tab.url == "about:blank";
                Tab {
                    id,
                    url: if native { String::new() } else { tab.url },
                    title: tab.title,
                    pinned: tab.pinned,
                    muted: tab.muted,
                    group: tab.group_id.and_then(|id| group_ids.get(&id).copied()),
                    sleeping: !native && !tab.active,
                    ..Tab::default()
                }
            })
            .collect();

        session.windows.push(Window {
            id,
            tabs,
            active,
            groups,
            bounds: source.bounds,
            ..Window::default()
        });
    }
}

fn existing_folders(state: &State) -> HashSet<Vec<String>> {
    let mut folders = HashSet::new();
    for path in state
        .bookmark_folders
        .iter()
        .chain(state.bookmarks.iter().map(|link| &link.folder))
    {
        let mut parts = bookmark_path(path);
        while !parts.is_empty() && folders.insert(parts.clone()) {
            parts.pop();
        }
    }
    folders
}

fn import_bookmarks(
    state: &mut State,
    existing_folders: &mut HashSet<Vec<String>>,
    path: &mut Vec<String>,
    nodes: Vec<Bookmark>,
) {
    for node in nodes {
        if let Some(url) = node.url {
            state.bookmarks.push(Link {
                url,
                title: node.title,
                folder: bookmark_folder_path(path),
                ..Link::default()
            });
        } else {
            path.push(node.title);
            if existing_folders.insert(path.clone()) {
                state.bookmark_folders.push(bookmark_folder_path(path));
            }
            import_bookmarks(state, existing_folders, path, node.children);
            path.pop();
        }
    }
}

/// Encode bookmark folder segments for the profile's flat bookmark store.
pub fn bookmark_folder_path(parts: &[String]) -> String {
    let mut path = String::new();
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            path.push('/');
        }
        if part.is_empty() {
            path.push_str(r"\0");
        }
        for character in part.chars() {
            if matches!(character, '/' | '\\') {
                path.push('\\');
            }
            path.push(character);
        }
    }
    path
}

/// Decode a profile bookmark path into individual folder names for display or matching.
pub fn bookmark_path(path: &str) -> Vec<String> {
    if path.is_empty() {
        return Vec::new();
    }
    let mut escaped = false;
    path.split(|character| {
        if escaped {
            escaped = false;
            return false;
        }
        escaped = character == '\\';
        character == '/'
    })
    .map(|part| {
        if part == r"\0" {
            return String::new();
        }
        let mut part = part.chars().peekable();
        let mut unescaped = String::new();
        while let Some(character) = part.next() {
            if character == '\\' && matches!(part.peek(), Some('/' | '\\')) {
                unescaped.push(part.next().expect("escaped character"));
            } else {
                unescaped.push(character);
            }
        }
        unescaped
    })
    .collect()
}

fn extension_record(extension: ExtensionEntry) -> String {
    let status = if extension.enabled {
        "enabled"
    } else {
        "disabled"
    };
    let single_line = |text: String| {
        text.replace(
            |character: char| {
                character.is_control()
                    || matches!(character, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            },
            " ",
        )
    };
    format!(
        "{} (v{}) · {status} in source [ID: {}]",
        single_line(extension.name),
        single_line(extension.version),
        extension.id
    )
}

fn extension_id(record: &str) -> Option<&str> {
    let (_, suffix) = record.rsplit_once(" [ID: ")?;
    suffix.strip_suffix(']')
}

#[cfg(test)]
mod tests {
    use super::*;
    use migration::{parse_export, ImportSelection};
    use serde_json::json;
    use std::path::PathBuf;
    use std::time::SystemTime;
    use storage::Store;

    const COMPANION_FIXTURE: &[u8] =
        include_bytes!("../../../extensions/companion/test/fixtures/chrome-session.json");

    #[test]
    fn companion_export_round_trips_through_profile_store_and_rollback() {
        let profile = TempProfile::new();
        let (store, mut state, _) = Store::open(&profile.0).unwrap();
        state.session.new_window("https://existing.test/".into());
        let before = state.clone();
        store.checkpoint(before.clone()).unwrap();

        let export = parse_export(COMPANION_FIXTURE).unwrap();
        let plan = export.plan(ImportSelection::default(), &existing_data(&state));
        let report = apply_plan(&mut state, plan);
        assert_eq!(report.counts.imported, export.preview().counts);
        assert_eq!(state.session.windows.len(), 3);
        assert_eq!(state.session.windows[0], before.session.windows[0]);

        let imported = &state.session.windows[1];
        assert_eq!(imported.bounds, Some([-20, 50, 1200, 800]));
        assert!(imported.tabs[0].pinned);
        assert_eq!(imported.active, imported.tabs[0].id);
        assert!(!imported.tabs[0].sleeping);
        assert!(imported.tabs[1].sleeping);
        assert!(imported.tabs[1].muted);
        assert_eq!(imported.tabs[1].group, Some(imported.groups[0].id));
        assert_eq!(imported.groups[0].name, "Work");
        assert_eq!(imported.groups[0].color, "#436BD7");
        assert!(imported.groups[0].collapsed);
        assert_eq!(state.bookmarks[0].folder, "Bookmarks bar/Projects");
        assert!(state
            .bookmark_folders
            .contains(&"Bookmarks bar/Empty folder".into()));
        assert_eq!(state.history[0].timestamp, 1_720_000_000_123);
        assert_eq!(state.inventory.len(), 1);
        assert!(state.inventory[0].starts_with("Example extension (v2.1.0) · disabled in source"));
        assert_eq!(
            extension_id(&state.inventory[0]),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );

        store.save(state.clone()).unwrap();
        store.close().unwrap();
        let (store, restored, unclean) = Store::open(&profile.0).unwrap();
        assert!(!unclean);
        assert_eq!(
            serde_json::to_value(&restored).unwrap(),
            serde_json::to_value(&state).unwrap()
        );
        assert_eq!(store.rollback().unwrap(), before);
        assert!(store.rollback().is_err());
        store.close().unwrap();
        let (store, restored, _) = Store::open(&profile.0).unwrap();
        assert_eq!(restored, before);
        store.close().unwrap();
    }

    #[test]
    fn hundred_tab_import_preserves_focus_order_duplicates_and_lazy_selection() {
        let windows = [(101, 0, 70, 10), (102, 70, 100, 28)].map(|(id, start, end, selected)| {
            let tabs: Vec<_> = (start..end)
                .rev()
                .map(|index| {
                    json!({
                        "id": 200 + index,
                        "url": if index == 0 { String::from("about:blank") } else {
                            format!("https://example.test/{}", if index == 17 { 16 } else { index })
                        },
                        "index": index - start,
                        "active": index - start == selected,
                        "pinned": index - start < 3,
                        "muted": index == 98,
                        "groupId": if index == 97 || index == 98 { 7 } else { -1 },
                    })
                })
                .collect();
            json!({
                "id": id,
                "focused": id == 102,
                "tabs": tabs,
                "groups": if id == 102 { json!([{ "id": 7, "title": "Social", "color": "cyan", "collapsed": true }]) } else { json!([]) },
            })
        });
        let fixture = json!({ "version": 1, "source": "edge", "windows": windows });
        let export = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap();
        let mut state = State::default();
        state.session.closed.push(Tab {
            id: 1,
            ..Tab::default()
        });
        state.session.next_id = 1;

        let report = apply_plan(
            &mut state,
            export.plan(ImportSelection::default(), &ExistingData::default()),
        );
        assert_eq!(report.counts.imported.tabs, 100);
        assert_eq!(report.counts.duplicates.tabs, 0);
        assert_eq!(state.session.windows[0].tabs.len(), 30);
        assert_eq!(state.session.windows[1].tabs.len(), 70);
        assert_eq!(
            state.session.windows[0].tabs[28].url,
            "https://example.test/98"
        );
        assert!(state.session.windows[0].tabs[28].muted);
        assert_eq!(
            state.session.windows[0].active_tab().unwrap().id,
            state.session.windows[0].tabs[28].id
        );
        assert_eq!(
            state.session.windows[1].active_tab().unwrap().id,
            state.session.windows[1].tabs[10].id
        );
        assert!(state.session.windows[1].tabs[0].url.is_empty());
        assert_eq!(
            state.session.windows[1].tabs[16].url,
            state.session.windows[1].tabs[17].url
        );

        let mut seen = HashSet::from([1]);
        for window in &state.session.windows {
            assert!(seen.insert(window.id));
            for group in &window.groups {
                assert!(seen.insert(group.id));
            }
            for (index, tab) in window.tabs.iter().enumerate() {
                assert!(seen.insert(tab.id));
                assert_eq!(tab.sleeping, !tab.url.is_empty() && tab.id != window.active);
                assert_eq!(tab.pinned, index < 3);
            }
        }
        assert_eq!(seen.len(), 104);
        assert!(!seen.contains(&state.session.next_id));
    }

    #[test]
    fn selective_merge_uses_persisted_folder_paths_and_inventory_ids() {
        let export = parse_export(COMPANION_FIXTURE).unwrap();
        let mut state = State::default();
        state.bookmarks.push(Link {
            url: "https://EXAMPLE.test:443/docs".into(),
            title: "Existing bookmark".into(),
            folder: "Bookmarks bar/Projects".into(),
            ..Link::default()
        });
        state.inventory.push(
            "The former name (v1) · enabled in source [ID: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa]"
                .into(),
        );
        let selection = ImportSelection {
            tabs: false,
            history: false,
            ..ImportSelection::default()
        };
        let plan = export.plan(selection, &existing_data(&state));
        let report = apply_plan(&mut state, plan);

        assert_eq!(report.counts.imported.bookmark_folders, 1);
        assert_eq!(report.counts.duplicates.bookmarks, 1);
        assert_eq!(report.counts.duplicates.bookmark_folders, 2);
        assert_eq!(report.counts.duplicates.extensions, 1);
        assert_eq!(report.counts.deselected.tabs, 3);
        assert_eq!(report.counts.deselected.history, 1);
        assert_eq!(state.bookmarks[0].title, "Existing bookmark");
        assert_eq!(state.bookmark_folders, ["Bookmarks bar/Empty folder"]);
        assert_eq!(state.inventory.len(), 1);
        assert!(state.session.windows.is_empty());
        assert!(state.history.is_empty());

        let plan = export.plan(selection, &existing_data(&state));
        let before = state.clone();
        let report = apply_plan(&mut state, plan);
        assert_eq!(report.counts.duplicates.bookmark_folders, 3);
        assert_eq!(state, before);
    }

    #[test]
    fn applied_counts_only_include_folders_created_by_the_transfer() {
        let export = parse_export(COMPANION_FIXTURE).unwrap();
        let mut state = State::default();
        let plan = export.plan(ImportSelection::default(), &existing_data(&state));
        assert_eq!(plan.report.imported.bookmark_folders, 3);
        // An existing folder can appear in the plan because it contains new items.
        state.bookmark_folders.push("Bookmarks bar".into());
        let report = apply_plan(&mut state, plan);
        assert_eq!(report.counts.imported.bookmark_folders, 2);
        assert_eq!(report.counts.imported.bookmarks, 1);
        assert_eq!(state.bookmark_folders.len(), 3);
    }

    #[test]
    fn selected_search_engine_applies_to_existing_and_new_profiles() {
        let export =
            parse_export(br#"{"version":1,"source":"edge","searchEngine":"DuckDuckGo"}"#).unwrap();
        let selection = ImportSelection {
            search_engine: true,
            ..ImportSelection::default()
        };
        let mut existing = State::default();
        existing.settings.search = "Bing".into();
        existing.settings.home = "https://existing.test/".into();
        let plan = export.plan(selection, &existing_data(&existing));
        let report = apply_plan(&mut existing, plan);
        assert_eq!(existing.settings.search, "DuckDuckGo");
        assert_eq!(existing.settings.home, "https://existing.test/");
        assert_eq!(
            report.search_engine,
            Some(AppliedPreference::Applied("DuckDuckGo".into()))
        );

        let profile = TempProfile::new();
        let (store, mut fresh, _) = Store::open(&profile.0).unwrap();
        let plan = export.plan(selection, &existing_data(&fresh));
        let report = apply_plan(&mut fresh, plan);
        assert_eq!(
            report.search_engine,
            Some(AppliedPreference::Applied("DuckDuckGo".into()))
        );
        store.save(fresh).unwrap();
        store.close().unwrap();
        let (store, fresh, _) = Store::open(&profile.0).unwrap();
        assert_eq!(fresh.settings.search, "DuckDuckGo");
        assert_eq!(
            model::navigation::resolve("test query", &fresh.settings.search).unwrap(),
            "https://duckduckgo.com/?q=test+query"
        );
        store.close().unwrap();
    }

    #[test]
    fn unselected_missing_and_unsupported_search_engines_preserve_the_destination() {
        let mut export = parse_export(br#"{"version":1,"source":"chrome"}"#).unwrap();
        for (offered, selected) in [
            (Some("Google"), false),
            (None, true),
            (Some("https://search.example.test/?q=%s"), true),
        ] {
            export.search_engine = offered.map(str::to_owned);
            let mut state = State::default();
            state.settings.search = "Brave".into();
            let selection = ImportSelection {
                search_engine: selected,
                ..ImportSelection::default()
            };
            let plan = export.plan(selection, &existing_data(&state));
            let report = apply_plan(&mut state, plan);
            assert!(report.search_engine.is_none());
            assert_eq!(state.settings.search, "Brave");
        }
    }

    #[test]
    fn selected_home_page_and_default_zoom_persist_and_roll_back() {
        let export = parse_export(
            br#"{"version":1,"source":"edge","homePage":"https://imported.test/","defaultZoomFactor":1.5}"#,
        )
        .unwrap();
        let profile = TempProfile::new();
        let (store, mut state, _) = Store::open(&profile.0).unwrap();
        state.settings.home = "https://existing.test/".into();
        state.settings.default_zoom = 0.75;
        state.settings.zoom.insert("https://site.test".into(), 2.0);
        let before = state.clone();
        store.checkpoint(before.clone()).unwrap();

        let selection = ImportSelection {
            home_page: true,
            default_zoom_factor: true,
            ..ImportSelection::default()
        };
        let plan = export.plan(selection, &existing_data(&state));
        let report = apply_plan(&mut state, plan);
        assert_eq!(report.home_page, Some(AppliedPreference::Applied(())));
        assert_eq!(
            report.default_zoom_factor,
            Some(AppliedPreference::Applied(1.5))
        );
        assert_eq!(state.settings.home, "https://imported.test/");
        assert_eq!(state.settings.default_zoom, 1.5);
        assert_eq!(state.settings.zoom, before.settings.zoom);

        store.save(state.clone()).unwrap();
        store.close().unwrap();
        let (store, restored, unclean) = Store::open(&profile.0).unwrap();
        assert!(!unclean);
        assert_eq!(restored, state);
        assert_eq!(store.rollback().unwrap(), before);
        store.close().unwrap();
        let (store, restored, _) = Store::open(&profile.0).unwrap();
        assert_eq!(restored, before);
        store.close().unwrap();
    }

    #[test]
    fn unchecked_or_absent_home_page_and_default_zoom_preserve_the_destination() {
        let offered = parse_export(
            br#"{"version":1,"source":"chrome","homePage":"https://imported.test/","defaultZoomFactor":1.5}"#,
        )
        .unwrap();
        let absent = parse_export(br#"{"version":1,"source":"chrome"}"#).unwrap();
        let mut state = State::default();
        state.settings.home = "https://existing.test/".into();
        state.settings.default_zoom = 1.25;
        state.settings.zoom.insert("https://site.test".into(), 2.0);
        let before = state.clone();

        for (export, selection) in [
            (&offered, ImportSelection::default()),
            (
                &absent,
                ImportSelection {
                    home_page: true,
                    default_zoom_factor: true,
                    ..ImportSelection::default()
                },
            ),
        ] {
            let plan = export.plan(selection, &existing_data(&state));
            let report = apply_plan(&mut state, plan);
            assert!(report.home_page.is_none());
            assert!(report.default_zoom_factor.is_none());
            assert_eq!(state, before);
        }
    }

    #[test]
    fn paths_preserve_slashes_backslashes_empty_names_and_unicode() {
        let parts = [r"Project/A", r"path\segment", "", r"\0", "日本語"].map(String::from);
        let path = bookmark_folder_path(&parts);
        assert_eq!(path, r"Project\/A/path\\segment/\0/\\0/日本語");
        assert_eq!(bookmark_path(&path), parts);
        assert!(bookmark_path("").is_empty());
    }

    #[test]
    fn import_keeps_credential_values_out_of_state_and_report() {
        let fixture = json!({
            "version": 1,
            "source": "edge",
            "cookies": [{ "value": "cookie-value-901" }],
            "windows": [{ "id": 41, "tabs": [
                { "id": 1, "url": "https://example.test/?access_token=query-value-902", "index": 0 },
                { "id": 2, "url": "https://example.test/", "index": 1, "active": true, "localStorage": { "token": "local-value-903" } }
            ]}],
            "bookmarks": [{ "url": "https://user:password-value-904@example.test/" }],
            "history": [{ "url": "https://example.test/#callback?code=fragment-value-905", "lastVisitTime": 1 }]
        });
        let export = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap();
        let mut state = State::default();
        let report = apply_plan(
            &mut state,
            export.plan(ImportSelection::default(), &ExistingData::default()),
        );
        assert_eq!(report.counts.unsupported.tabs, 1);
        assert_eq!(report.counts.unsupported.bookmarks, 1);
        assert_eq!(report.counts.unsupported.history, 1);
        assert_eq!(report.counts.imported.tabs, 1);
        let stored_metadata = serde_json::to_string(&state).unwrap();
        let report_metadata = format!("{report:?}");
        for secret in [
            "cookie-value-901",
            "query-value-902",
            "local-value-903",
            "password-value-904",
            "fragment-value-905",
        ] {
            assert!(!stored_metadata.contains(secret));
            assert!(!report_metadata.contains(secret));
        }
    }

    struct TempProfile(PathBuf);

    impl TempProfile {
        fn new() -> Self {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap();
            let path = std::env::temp_dir().join(format!(
                "astra-import-{}-{}",
                std::process::id(),
                now.as_nanos()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
