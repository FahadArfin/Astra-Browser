//! Selection and safe combination of companion exports.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use migration::{ImportError, ImportPreview, SessionExport, MAX_EXPORT_BYTES};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, FNERR_BUFFERTOOSMALL, OFN_ALLOWMULTISELECT,
    OFN_DONTADDTORECENT, OFN_ENABLESIZING, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

pub const MAX_SOURCE_FILES: usize = 8;

pub struct SelectedExports {
    pub export: SessionExport,
    pub profile_labels: Vec<String>,
    /// Pairs of one-based file numbers: the skipped export and its first occurrence.
    pub duplicate_files: Vec<(usize, usize)>,
    pub window_origins: HashMap<i64, String>,
    pub conflicting_preferences: Vec<&'static str>,
}

impl SelectedExports {
    pub fn single(export: SessionExport, label: String) -> Self {
        Self {
            window_origins: export
                .windows
                .iter()
                .map(|window| (window.id, label.clone()))
                .collect(),
            export,
            profile_labels: vec![label],
            duplicate_files: Vec::new(),
            conflicting_preferences: Vec::new(),
        }
    }
}

pub struct SourceError {
    /// One-based index in the ordered selection. Aggregate failures have no index.
    pub file: Option<usize>,
    pub error: ImportError,
}

pub fn pick_files(owner: HWND) -> Result<Option<Vec<PathBuf>>, ImportError> {
    let title: Vec<_> = "Select the companion JSON export"
        .encode_utf16()
        .chain([0])
        .collect();
    let filter: Vec<_> = "Companion exports (*.json)\0*.json\0\0"
        .encode_utf16()
        .collect();
    let mut buffer = vec![0; (MAX_SOURCE_FILES + 1) * 32_768];
    let mut config = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrFile: buffer.as_mut_ptr(),
        nMaxFile: buffer.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_ALLOWMULTISELECT
            | OFN_DONTADDTORECENT
            | OFN_ENABLESIZING
            | OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut config) } == 0 {
        return match unsafe { CommDlgExtendedError() } {
            0 => Ok(None),
            FNERR_BUFFERTOOSMALL => Err(ImportError::LimitExceeded("selected files")),
            _ => Err(ImportError::Unreadable),
        };
    }

    let mut parts = buffer.split(|&code_unit| code_unit == 0);
    let first = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or(ImportError::Unreadable)?;
    let first = PathBuf::from(OsString::from_wide(first));
    let mut paths = Vec::new();
    for name in parts.take_while(|part| !part.is_empty()) {
        if paths.len() == MAX_SOURCE_FILES {
            return Err(ImportError::LimitExceeded("selected files"));
        }
        paths.push(first.join(OsString::from_wide(name)));
    }
    if paths.is_empty() {
        paths.push(first);
    }
    Ok(Some(paths))
}

pub fn read_files(paths: Vec<PathBuf>) -> Result<SelectedExports, SourceError> {
    let aggregate = |error| SourceError { file: None, error };
    if paths.len() > MAX_SOURCE_FILES {
        return Err(aggregate(ImportError::LimitExceeded("selected files")));
    }
    let mut remaining = MAX_EXPORT_BYTES;
    let mut exports = Vec::with_capacity(paths.len());
    for (index, path) in paths.into_iter().enumerate() {
        let file_error = |error| SourceError {
            file: Some(index + 1),
            error,
        };
        let file = File::open(path).map_err(|_| file_error(ImportError::Unreadable))?;
        let mut bytes = Vec::new();
        file.take(remaining as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| file_error(ImportError::Unreadable))?;
        remaining = remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| aggregate(ImportError::LimitExceeded("combined export size")))?;
        exports.push(migration::parse_export(&bytes).map_err(file_error)?);
    }
    combine(exports).map_err(aggregate)
}

fn combine(exports: Vec<SessionExport>) -> Result<SelectedExports, ImportError> {
    let mut unique_exports = Vec::with_capacity(exports.len());
    let mut duplicate_files = Vec::new();
    for (index, export) in exports.into_iter().enumerate() {
        let file_number = index + 1;
        // Compare complete exports before remapping IDs so copied files do not
        // repeat the layout. Preserve windows in exports with any distinct content.
        if let Some((first_file, _)) = unique_exports
            .iter()
            .find(|(_, previous)| previous == &export)
        {
            duplicate_files.push((file_number, *first_file));
        } else {
            unique_exports.push((file_number, export));
        }
    }

    let mut exports = unique_exports.into_iter().peekable();
    let (first_file, mut first) = exports.next().ok_or(ImportError::Unreadable)?;
    let preview = first.preview();
    let first_label = source_label(&preview);
    if exports.peek().is_none() {
        let mut selected = SelectedExports::single(first, first_label);
        selected.duplicate_files = duplicate_files;
        return Ok(selected);
    }

    // Compare canonical home pages, as used by the final plan. Equivalent
    // spellings of the same URL should still be available for explicit opt-in.
    first.home_page = preview.home_page;
    let mut next_id = 0;
    let mut window_origins = HashMap::new();
    let mut search_conflict = false;
    let mut home_conflict = false;
    let mut zoom_conflict = false;
    let mut labels = vec![format!("{first_file}. {first_label}")];
    reassign_ids(&mut first, &labels[0], &mut next_id, &mut window_origins);
    for (file_number, mut export) in exports {
        let preview = export.preview();
        let label = format!("{file_number}. {}", source_label(&preview));
        reassign_ids(&mut export, &label, &mut next_id, &mut window_origins);
        labels.push(label);
        first.windows.append(&mut export.windows);
        first.bookmarks.append(&mut export.bookmarks);
        first.history.append(&mut export.history);
        first.extensions.append(&mut export.extensions);
        merge_preference(
            &mut first.search_engine,
            export.search_engine,
            &mut search_conflict,
        );
        merge_preference(&mut first.home_page, preview.home_page, &mut home_conflict);
        merge_preference(
            &mut first.default_zoom_factor,
            export.default_zoom_factor,
            &mut zoom_conflict,
        );
    }
    first.profile_name = None;
    first.validate()?;
    Ok(SelectedExports {
        export: first,
        profile_labels: labels,
        duplicate_files,
        window_origins,
        conflicting_preferences: [
            (search_conflict, "default search engine"),
            (home_conflict, "home page"),
            (zoom_conflict, "default zoom"),
        ]
        .into_iter()
        .filter_map(|(conflict, label)| conflict.then_some(label))
        .collect(),
    })
}

fn reassign_ids(
    export: &mut SessionExport,
    label: &str,
    next_id: &mut i64,
    window_origins: &mut HashMap<i64, String>,
) {
    let mut allocate = || {
        *next_id += 1;
        *next_id
    };
    for window in &mut export.windows {
        window.id = allocate();
        window_origins.insert(window.id, label.to_owned());
        let mut groups = HashMap::with_capacity(window.groups.len());
        for group in &mut window.groups {
            let id = allocate();
            groups.insert(group.id, id);
            group.id = id;
        }
        for tab in &mut window.tabs {
            tab.id = allocate();
            if let Some(group_id) = tab.group_id {
                // Keep absence and the ungrouped sentinel distinct from a detached group.
                // An invalid group reference must never resolve to another export's group.
                let fallback = if group_id == -1 { -1 } else { -2 };
                tab.group_id = Some(groups.get(&group_id).copied().unwrap_or(fallback));
            }
        }
    }
}

fn merge_preference<T: PartialEq>(
    current: &mut Option<T>,
    offered: Option<T>,
    conflict: &mut bool,
) {
    let Some(offered) = offered.filter(|_| !*conflict) else {
        return;
    };
    match current {
        Some(value) if *value != offered => {
            *current = None;
            *conflict = true;
        }
        None => *current = Some(offered),
        Some(_) => {}
    }
}

pub fn source_label(preview: &ImportPreview) -> String {
    let browser = if preview.source == "edge" {
        "Microsoft Edge"
    } else {
        "Google Chrome"
    };
    let sanitized: String = preview
        .profile_name
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    *character,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .collect();
    let name = sanitized.trim();
    if name.is_empty() || name.contains(['@', '/', '\\']) {
        return format!("{browser} · Unlabeled profile");
    }
    let mut chars = name.chars();
    let mut label: String = chars.by_ref().take(42).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    format!("{browser} · {label}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use migration::{ExistingData, ImportSelection};

    #[test]
    fn a_filtered_profile_keeps_its_own_focus_order_and_group_after_id_remapping() {
        let edge = migration::parse_export(
            br#"{
            "version":1, "source":"edge", "homePage":"https://EXAMPLE.test:443",
            "windows":[{"id":0,"focused":true,"tabs":[
                {"id":0,"index":0,"url":"https://edge.test/"}
            ]}]
        }"#,
        )
        .unwrap();
        let chrome = migration::parse_export(
            br#"{
            "version":1, "source":"chrome", "homePage":"https://example.test/",
            "windows":[{"id":0,"focused":true,"tabs":[
                {"id":0,"index":2,"url":"https://third.test/","groupId":0,"active":true},
                {"id":1,"index":1,"url":"https://second.test/","groupId":0},
                {"id":2,"index":0,"url":"https://first.test/","groupId":-1,"pinned":true}
            ], "groups":[{"id":0,"color":"blue","title":"Reading"}]}]
        }"#,
        )
        .unwrap();
        let selected = combine(vec![edge, chrome]).unwrap();
        assert!(selected.conflicting_preferences.is_empty());
        let windows = [selected.export.windows[1].id].into();
        let plan = selected.export.plan_selected_windows(
            ImportSelection {
                home_page: true,
                ..ImportSelection::default()
            },
            &ExistingData::default(),
            Some(&windows),
        );
        assert_eq!(plan.home_page.as_deref(), Some("https://example.test/"));
        assert_eq!(plan.report.deselected.windows, 1);
        assert_eq!(plan.report.detached_tab_groups, 0);
        let [window] = plan.windows.as_slice() else {
            panic!("expected one window")
        };
        assert!(window.focused);
        let [first, second, third] = window.tabs.as_slice() else {
            panic!("expected three tabs")
        };
        assert_eq!(first.url, "https://first.test/");
        assert!(first.pinned && !first.active);
        assert_eq!(first.group_id, None);
        assert_eq!(second.url, "https://second.test/");
        assert_eq!(second.group_id, Some(window.groups[0].id));
        assert_eq!(third.url, "https://third.test/");
        assert!(third.active);
        assert_eq!(third.group_id, second.group_id);
    }

    #[test]
    fn merging_profiles_isolates_reused_ids_and_keeps_conflicting_preferences_unavailable() {
        let edge = migration::parse_export(
            br#"{
            "version": 1, "source": "edge", "profileName": "Work", "searchEngine": "Bing",
            "windows": [{ "id": 1, "focused": true,
                "groups": [{ "id": 10, "title": "Work", "color": "blue" }],
                "tabs": [{ "id": 1, "index": 0, "url": "https://work.test/", "groupId": 10 }]
            }]
        }"#,
        )
        .unwrap();
        let chrome = migration::parse_export(
            br#"{
            "version": 1, "source": "chrome", "profileName": "Personal", "searchEngine": "Google",
            "windows": [{ "id": 1, "focused": true,
                "groups": [{ "id": 10, "title": "Personal", "color": "red" }],
                "tabs": [
                    { "id": 1, "index": 0, "url": "https://personal.test/", "groupId": 10 },
                    { "id": 2, "index": 1, "url": "https://other.test/", "groupId": 1 }
                ]
            }]
        }"#,
        )
        .unwrap();
        let selected = combine(vec![edge, chrome]).unwrap();
        assert_eq!(selected.conflicting_preferences, ["default search engine"]);
        assert_eq!(selected.export.preview().search_engine, None);

        let plan = selected
            .export
            .plan(ImportSelection::default(), &ExistingData::default());
        let [work, personal] = plan.windows.as_slice() else {
            panic!("expected two windows")
        };
        assert!(work.focused);
        assert!(!personal.focused);
        assert_eq!(
            selected.window_origins[&work.id],
            "1. Microsoft Edge · Work"
        );
        assert_eq!(
            selected.window_origins[&personal.id],
            "2. Google Chrome · Personal"
        );
        assert_ne!(work.tabs[0].id, personal.tabs[0].id);
        assert_ne!(work.groups[0].id, personal.groups[0].id);
        assert_eq!(work.tabs[0].group_id, Some(work.groups[0].id));
        assert_eq!(personal.tabs[0].group_id, Some(personal.groups[0].id));
        assert_eq!(personal.tabs[1].group_id, None);
        assert_eq!(plan.report.detached_tab_groups, 1);
    }
}
