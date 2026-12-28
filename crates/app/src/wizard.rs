//! Native first-run and local migration dialogs.

mod window_selection;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crate::import_adapter::{
    AppliedImport, AppliedPreference, ImportRequest, TransferContext, TransferCounts,
};
#[cfg(test)]
use crate::multi_import::source_label;
use crate::multi_import::{self, SelectedExports, SourceError, MAX_SOURCE_FILES};
use migration::{ImportCounts, ImportError, ImportPreview, ImportReport, ImportSelection};
use model::{Settings, State};
use ui::dialog;
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CHOOSE_FILE: i32 = 100;
const START_FRESH: i32 = 101;
const ROLLBACK: i32 = 102;
const BACK: i32 = 103;
const COMMIT: i32 = 104;
const TRANSFER_DETAILS: i32 = 105;
const CHOOSE_FAVORITES_FILE: i32 = 106;
const COLLECT_EXPORTS: i32 = 107;
const ADD_EXPORTS: i32 = 108;
const REMOVE_EXPORT: i32 = 109;
const TABS: u16 = 110;
const BOOKMARKS: u16 = 111;
const HISTORY: u16 = 112;
const EXTENSIONS: u16 = 113;
const MERGE: u16 = 114;
const NEW: u16 = 115;
const PROFILE_NAME: u16 = 116;
const PROFILE_LABEL: u16 = 117;
const VALIDATION: u16 = 118;
const SEARCH_ENGINE: u16 = 119;
const HOME_PAGE: u16 = 120;
const DEFAULT_ZOOM: u16 = 121;
const CHOOSE_WINDOWS: u16 = 122;
const OPEN_SIGN_IN: i32 = 123;
const BUTTON: u16 = 0x0080;
const EDIT: u16 = 0x0081;
const STATIC: u16 = 0x0082;
const DWLP_USER: i32 = (2 * size_of::<isize>()) as i32;

const SIGN_IN: &str = "Imported tabs restore page addresses. Your Edge or Chrome sign-ins stay in their original profile. In Astra, use Sign in to open sites to start a new session.";
const PRIVACY: &str =
    "Astra reads the export on this PC. Keep the file private because it contains browsing data.";
const SMARTSCREEN: &str = "Astra uses Microsoft Defender SmartScreen. SmartScreen sends information to Microsoft to check the reputation of sites and downloads.";
const MICROSOFT_PRIVACY: &str = "https://www.microsoft.com/en-us/privacy/privacystatement";
const GUIDE: &str = "1. Switch to the profile you want to copy in Edge or Chrome.\n\
    2. Open edge://extensions or chrome://extensions, turn on Developer mode, then use Load unpacked to select the Astra extensions/companion folder.\n\
    3. Open Astra Migration Companion from the Extensions menu, choose what to include, then select Download export.\n\
    4. Repeat for each source profile. Select the downloaded JSON files together, or add them from different folders.\n\
    For an Edge Favorites HTML file, open Favorites in Edge, choose More options, and select Export favorites.";

pub enum Decision {
    Merge(ImportRequest),
    New(String, ImportRequest),
    Rollback,
}

fn welcome(hwnd: HWND) -> bool {
    let content = format!(
        "Bring over tabs, bookmarks and more from Edge or Chrome, or set up a fresh Astra profile.\n\n{SIGN_IN}"
    );
    let footer =
        format!("{SMARTSCREEN} <a href=\"{MICROSOFT_PRIVACY}\">Microsoft Privacy Statement</a>.");
    let buttons = [
        (
            CHOOSE_FILE,
            "Import from Edge or Chrome\nBring your workspace over from a local companion export.",
        ),
        (START_FRESH, "Start fresh\nOpen Astra with a new workspace."),
    ];
    let page = TaskPage {
        title: "Astra setup",
        instruction: "Welcome to Astra",
        content: &content,
        buttons: &buttons,
        command_links: true,
        hide_cancel: true,
        footer: &footer,
        details: "If Microsoft Defender SmartScreen showed a warning before Astra opened, check the download source and publisher. When reporting a launch problem, include the warning text, the Astra version and where you downloaded it.",
        details_label: "About Windows launch warnings",
        privacy_link: true,
        ..TaskPage::default()
    };
    match page.show(hwnd) {
        Some(button) => button == CHOOSE_FILE,
        None => dialog::confirm(
            hwnd,
            "Welcome to Astra",
            &format!("{content}\n\n{SMARTSCREEN}\n{MICROSOFT_PRIVACY}\n\nImport from Edge or Chrome now?"),
        ),
    }
}

pub fn run(
    hwnd: HWND,
    state: &State,
    profile: &crate::profiles::Profile,
    from_setup: bool,
    can_rollback: bool,
) -> Option<Decision> {
    if !from_setup {
        return run_sources(hwnd, state, profile, false, can_rollback);
    }
    while welcome(hwnd) {
        if let Some(decision) = run_sources(hwnd, state, profile, true, false) {
            return Some(decision);
        }
    }
    None
}

fn run_sources(
    hwnd: HWND,
    state: &State,
    profile: &crate::profiles::Profile,
    from_setup: bool,
    can_rollback: bool,
) -> Option<Decision> {
    let mut source_buttons = vec![
        (
            CHOOSE_FILE,
            "Choose companion exports\nSelect one JSON file or hold Ctrl to select several.",
        ),
        (
            COLLECT_EXPORTS,
            "Add or edit companion exports\nManage selected JSON files from one or more folders.",
        ),
        (
            CHOOSE_FAVORITES_FILE,
            "Choose an Edge Favorites file\nSelect the HTML file exported from Edge Favorites.",
        ),
    ];
    if from_setup {
        source_buttons.push((BACK, "Back to setup"));
    } else if can_rollback {
        source_buttons.push((
            ROLLBACK,
            "Undo the last import\nRestore the last import checkpoint in this Astra profile.",
        ));
    }
    let source_page = TaskPage {
        title: "Import from Edge or Chrome · 1 of 3",
        instruction: "Choose your sources",
        content: "You can keep Edge or Chrome open during the import.",
        buttons: &source_buttons,
        command_links: true,
        hide_cancel: from_setup,
        footer: PRIVACY,
        details: GUIDE,
        details_label: "How to export from Edge or Chrome",
        ..TaskPage::default()
    };
    let mut companion_paths = Vec::new();
    'source: loop {
        let choice = match source_page.show(hwnd) {
            Some(ROLLBACK) => {
                if dialog::confirm(
                    hwnd,
                    "Undo the last import",
                    "Restore the profile to its state before the last import? Changes made since that import may be lost.",
                ) {
                    return Some(Decision::Rollback);
                }
                continue;
            }
            Some(choice @ (CHOOSE_FILE | COLLECT_EXPORTS | CHOOSE_FAVORITES_FILE)) => choice,
            Some(_) => return None,
            None => {
                dialog::info(
                    hwnd,
                    "Could not open the import wizard",
                    "Try reopening the wizard.",
                );
                return None;
            }
        };

        let favorites = choice == CHOOSE_FAVORITES_FILE;
        let read = if favorites {
            let Some(path) = dialog::open(hwnd, "Select the Edge Favorites HTML file") else {
                continue;
            };
            with_progress(
                hwnd,
                "Reading your Favorites file",
                "Counting bookmarks and folders.",
                move || {
                    File::open(path)
                        .map_err(|_| ImportError::Unreadable)
                        .and_then(migration::read_edge_favorites)
                        .map(|export| {
                            SelectedExports::single(
                                export,
                                "Microsoft Edge · Favorites file".into(),
                            )
                        })
                        .map_err(|error| SourceError { file: None, error })
                },
            )
        } else {
            let Some(paths) =
                choose_companion_sources(hwnd, choice == COLLECT_EXPORTS, &mut companion_paths)
            else {
                continue;
            };
            with_progress(
                hwnd,
                "Reading your exports",
                "Checking the format and counting items for the preview.",
                move || multi_import::read_files(paths),
            )
        };
        let selected = match read {
            Some(Ok(selected)) => Arc::new(selected),
            Some(Err(SourceError { file, error })) => {
                let description = export_error(&error, favorites);
                let description = if let Some(index) = file {
                    format!("Selected file {index}\n\n{description}")
                } else {
                    description
                };
                dialog::info(hwnd, "Could not open the export", &description);
                continue;
            }
            None => continue,
        };

        if (selected.profile_labels.len() > 1 || !selected.duplicate_files.is_empty())
            && !review_sources(hwnd, &selected)
        {
            continue;
        }
        let source_summary = selected.profile_labels.join(", ");
        let selection_source = if selected.profile_labels.len() == 1 {
            source_summary.clone()
        } else {
            format!("{} source exports", selected.profile_labels.len())
        };
        let export = &selected.export;
        let preview = export.preview();
        let mut draft = Draft::new(&preview.counts);
        let mut window_ids = export.windows.iter().map(|window| window.id).collect();
        loop {
            match choose_items(
                hwnd,
                &preview,
                &mut draft,
                &export.windows,
                Some(&selected.window_origins),
                &selection_source,
                &mut window_ids,
            ) {
                Some(BACK) => continue 'source,
                Some(IDOK) => {}
                _ => return None,
            }
            if draft.new_profile {
                if let Err(error) = profile.check_import_name(&draft.name) {
                    dialog::info(hwnd, "Choose a name for the new profile", &error);
                    continue;
                }
            }
            let existing_windows = if draft.new_profile {
                0
            } else {
                state.session.windows.len()
            };
            let existing = if draft.new_profile {
                migration::ExistingData::default()
            } else {
                crate::import_adapter::existing_data_for(state, draft.selection)
            };
            let sources = Arc::clone(&selected);
            let chosen_windows = window_ids.clone();
            let selection = draft.selection;
            let Some(plan) = with_progress(
                hwnd,
                "Preparing the import preview",
                "Checking selected items for compatibility and duplicates.",
                move || {
                    sources.export.plan_selected_windows(
                        selection,
                        &existing,
                        Some(&chosen_windows),
                    )
                },
            ) else {
                continue;
            };
            if let Err(error) =
                crate::import_adapter::check_window_capacity(existing_windows, plan.windows.len())
            {
                dialog::info(hwnd, "Too many windows for this destination", &error);
                continue;
            }
            let mut context = draft.transfer_context(&preview, &profile.name, &source_summary);
            context
                .conflicting_preferences
                .clone_from(&selected.conflicting_preferences);
            let destination = (!draft.new_profile).then_some(&state.settings);
            let (has_changes, summary) = import_review(&plan.report, destination);
            let mut content = report_content(&context, &summary);
            if plan.report.imported.tabs != 0 {
                content.push_str("\n\n");
                content.push_str(SIGN_IN);
                content
                    .push_str("\nOpening imported pages sends the usual requests to those sites.");
            }
            let details = skipped_details(&TransferCounts::from(&plan.report), &context);
            let buttons = [(COMMIT, "Import"), (BACK, "Back")];
            let empty_buttons = [(BACK, "Back")];
            let review = TaskPage {
                title: "Import from Edge or Chrome · 3 of 3",
                instruction: if has_changes {
                    "Review what will transfer"
                } else {
                    "No items are ready to import"
                },
                content: &content,
                buttons: if has_changes {
                    &buttons
                } else {
                    &empty_buttons
                },
                details: &details,
                details_label: "Skipped items",
                ..TaskPage::default()
            };
            let result = review.show(hwnd).or_else(|| {
                if has_changes {
                    let confirm = format!("{content}\n\n{details}\n\nImport these items?");
                    Some(if dialog::confirm(hwnd, review.instruction, &confirm) {
                        COMMIT
                    } else {
                        BACK
                    })
                } else {
                    dialog::info(hwnd, review.instruction, &format!("{content}\n\n{details}"));
                    Some(BACK)
                }
            });
            match result {
                Some(COMMIT) if draft.new_profile => {
                    return Some(Decision::New(draft.name, ImportRequest { plan, context }));
                }
                Some(COMMIT) => return Some(Decision::Merge(ImportRequest { plan, context })),
                Some(BACK) => {}
                _ => return None,
            }
        }
    }
}

pub fn report(hwnd: HWND, report: &AppliedImport, offer_sign_in: bool) -> bool {
    let (content, details) = applied_report_text(report);
    let has_tabs = report.details.counts.imported.tabs != 0;
    let mut buttons = vec![(IDOK, "Done"), (TRANSFER_DETAILS, "Transfer details…")];
    if has_tabs && offer_sign_in {
        buttons.push((OPEN_SIGN_IN, "Sign in to open sites…"));
    }
    let page = TaskPage {
        title: "Import report",
        instruction: "Import complete",
        content: &content,
        buttons: &buttons,
        hide_cancel: true,
        footer: if has_tabs { SIGN_IN } else { "" },
        ..TaskPage::default()
    };
    loop {
        match page.show(hwnd) {
            Some(TRANSFER_DETAILS) => dialog::report(hwnd, "Astra transfer report", &details),
            Some(OPEN_SIGN_IN) => return true,
            Some(_) => return false,
            None => {
                dialog::report(hwnd, "Astra transfer report", &details);
                return false;
            }
        }
    }
}

fn choose_companion_sources(
    owner: HWND,
    collect: bool,
    paths: &mut Vec<PathBuf>,
) -> Option<Vec<PathBuf>> {
    let pick = || match multi_import::pick_files(owner) {
        Ok(paths) => paths,
        Err(error) => {
            dialog::info(
                owner,
                "Could not select exports",
                &export_error(&error, false),
            );
            None
        }
    };
    if !collect {
        let chosen = pick()?;
        paths.clone_from(&chosen);
        return Some(chosen);
    }
    if paths.is_empty() {
        *paths = pick()?;
    }
    loop {
        let labels = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                format!("{}. {}", index + 1, name)
            })
            .collect::<Vec<_>>();
        let content = labels.join("\n");
        let buttons = [
            (IDOK, "Continue"),
            (ADD_EXPORTS, "Add exports…"),
            (REMOVE_EXPORT, "Remove…"),
        ];
        let page = TaskPage {
            title: "Import from Edge or Chrome · 1 of 3",
            instruction: "Select exports for one import",
            content: &content,
            buttons: &buttons,
            ..TaskPage::default()
        };
        match page.show(owner) {
            Some(IDOK) => return Some(paths.clone()),
            Some(ADD_EXPORTS) => {
                let Some(added) = pick() else {
                    continue;
                };
                let added: Vec<_> = added
                    .into_iter()
                    .filter(|path| !paths.contains(path))
                    .collect();
                if paths.len() + added.len() <= MAX_SOURCE_FILES {
                    paths.extend(added);
                } else {
                    dialog::info(
                        owner,
                        "Too many export files",
                        &format!("Choose up to {MAX_SOURCE_FILES} exports for one import."),
                    );
                }
            }
            Some(REMOVE_EXPORT) => {
                if let Some(index) =
                    dialog::pick(owner, "Remove an export from the selection", &labels)
                {
                    paths.remove(index);
                    if paths.is_empty() {
                        *paths = pick()?;
                    }
                }
            }
            _ => return None,
        }
    }
}

fn review_sources(owner: HWND, selected: &SelectedExports) -> bool {
    let mut content = selected.profile_labels.join("\n");
    for &(duplicate, original) in &selected.duplicate_files {
        content.push_str(&format!(
            "\nFile {duplicate} matches file {original} and will be skipped."
        ));
    }
    let footer = if selected.conflicting_preferences.is_empty() {
        String::new()
    } else {
        format!(
            "These preferences differ across profiles and will be skipped: {}.",
            selected.conflicting_preferences.join(", ")
        )
    };
    let buttons = [(IDOK, "Continue"), (BACK, "Back")];
    let page = TaskPage {
        title: "Import from Edge or Chrome · 1 of 3",
        instruction: "Review the source profiles",
        content: &content,
        footer: &footer,
        buttons: &buttons,
        ..TaskPage::default()
    };
    page.show(owner) == Some(IDOK)
}

fn export_error(error: &ImportError, favorites: bool) -> String {
    let description = match error {
        ImportError::InvalidStructure("home page") => {
            "The home page must be a valid HTTP or HTTPS address without credentials or sign-in parameters.".into()
        }
        ImportError::InvalidStructure("default zoom factor") => {
            "The default zoom must be between 25% and 500%.".into()
        }
        ImportError::LimitExceeded("selected files") => {
            format!("Choose up to {MAX_SOURCE_FILES} exports for one import.")
        }
        ImportError::LimitExceeded("combined export size") => {
            "The selected exports can contain up to 16 MiB in total. Choose smaller exports or import fewer profiles at once.".into()
        }
        _ => format!("{error}."),
    };
    let recovery = if favorites {
        "Try exporting the HTML file again from Edge Favorites."
    } else {
        "Try a new JSON export from the Astra Migration Companion in Edge or Chrome."
    };
    format!("{description}\n\n{recovery}")
}

fn report_content(context: &TransferContext, summary: &str) -> String {
    format!(
        "Source: {}\nDestination: {}\n\n{summary}",
        context.source, context.destination
    )
}

fn report_summary(counts: ImportCounts, preferences: Vec<String>) -> String {
    let mut lines = Vec::new();
    if counts != ImportCounts::default() || preferences.is_empty() {
        lines.push(format!(
            "Windows: {}\nTabs: {}\nTab groups: {}\nBookmarks: {}\nBookmark folders: {}\nHistory entries: {}\nExtension inventory entries: {}",
            counts.windows, counts.tabs, counts.groups, counts.bookmarks,
            counts.bookmark_folders, counts.history, counts.extensions
        ));
    }
    lines.extend(preferences);
    lines.join("\n")
}

fn import_review(report: &ImportReport, destination: Option<&Settings>) -> (bool, String) {
    let defaults;
    let settings = match destination {
        Some(settings) => settings,
        None => {
            defaults = Settings::default();
            &defaults
        }
    };
    let mut preferences = Vec::new();
    let mut has_changes = report.imported != ImportCounts::default();
    let mut add_preference = |label, value: Option<String>, already_set| {
        let outcome = match (value, already_set) {
            (Some(value), true) => format!("{value} · Already set"),
            (Some(value), false) => value,
            (None, true) => "Already set".into(),
            (None, false) => "Will update".into(),
        };
        // Creating a profile is still a change when the selected value is a default.
        has_changes |= !already_set || destination.is_none();
        preferences.push(format!("{label}: {outcome}"));
    };
    if let Some(provider) = &report.search_engine {
        add_preference(
            "Default search engine",
            Some(provider.clone()),
            provider == &settings.search,
        );
    }
    if let Some(home_page) = &report.home_page {
        add_preference("Home page", None, home_page == &settings.home);
    }
    if let Some(factor) = report.default_zoom_factor {
        add_preference(
            "Default zoom",
            Some(format!("{}%", crate::settings::zoom_percent(factor))),
            factor == settings.default_zoom,
        );
    }
    (has_changes, report_summary(report.imported, preferences))
}

fn applied_report_text(report: &AppliedImport) -> (String, String) {
    let applied = &report.details;
    let preferences = [
        (
            "Default search engine",
            applied_preference_outcome(&applied.search_engine, |provider| Some(provider.clone())),
        ),
        (
            "Home page",
            applied_preference_outcome(&applied.home_page, |_| None),
        ),
        (
            "Default zoom",
            applied_preference_outcome(&applied.default_zoom_factor, |factor| {
                Some(format!("{}%", crate::settings::zoom_percent(*factor)))
            }),
        ),
    ];
    let summary = report_summary(
        applied.counts.imported,
        preferences
            .iter()
            .filter_map(|(label, outcome)| {
                outcome
                    .as_ref()
                    .map(|outcome| format!("{label}: {outcome}"))
            })
            .collect(),
    );
    // Keep the selectable report independent of the profile labels in the overview.
    let mut details = vec![
        String::from("Astra transfer report"),
        transfer_count_details(&applied.counts),
    ];
    let mut preference_details = vec![String::from("Preference outcomes")];
    preference_details.extend(preferences.into_iter().map(|(label, outcome)| {
        let outcome = outcome.as_deref().unwrap_or_else(|| {
            if report
                .context
                .conflicting_preferences
                .iter()
                .any(|name| label.eq_ignore_ascii_case(name))
            {
                "Skipped because source profiles disagree"
            } else if report
                .context
                .skipped_preferences
                .iter()
                .any(|name| label.eq_ignore_ascii_case(name))
            {
                "Not selected"
            } else {
                "Unavailable in this transfer"
            }
        });
        format!("{label} · {outcome}")
    }));
    details.push(preference_details.join("\n"));

    if !applied.windows.is_empty() {
        let mut windows = vec![String::from("Imported windows in transfer order")];
        windows.extend(applied.windows.iter().enumerate().map(|(index, window)| {
            format!(
                "Window {} · {}, {}, {} pinned, {} muted",
                index + 1,
                quantity(window.tabs, "tab", "tabs"),
                quantity(window.groups, "group", "groups"),
                window.pinned_tabs,
                window.muted_tabs
            )
        }));
        details.push(windows.join("\n"));
    }
    if applied.counts.detached_tab_groups != 0 {
        details.push(format!(
            "Tabs transferred without a matching source group · {}",
            applied.counts.detached_tab_groups
        ));
    }
    if applied.counts.imported.extensions != 0 {
        details.push("Extension entries record the source inventory.".into());
    }
    if applied.counts.imported.tabs != 0 {
        details.push(SIGN_IN.into());
    }

    (
        report_content(&report.context, &summary),
        details.join("\n\n"),
    )
}

fn transfer_count_details(counts: &TransferCounts) -> String {
    type CountField = fn(&ImportCounts) -> usize;
    let categories: [(&str, CountField); 7] = [
        ("Windows", |counts| counts.windows),
        ("Tabs", |counts| counts.tabs),
        ("Tab groups", |counts| counts.groups),
        ("Bookmarks", |counts| counts.bookmarks),
        ("Bookmark folders", |counts| counts.bookmark_folders),
        ("History entries", |counts| counts.history),
        ("Extension inventory entries", |counts| counts.extensions),
    ];
    let mut lines = vec![String::from("Transfer outcomes by category")];
    lines.extend(categories.into_iter().map(|(label, count)| {
        format!(
            "{label} · {} transferred · {} duplicates · {} unsupported · {} not selected",
            count(&counts.imported),
            count(&counts.duplicates),
            count(&counts.unsupported),
            count(&counts.deselected)
        )
    }));
    lines.join("\n")
}

fn applied_preference_outcome<T>(
    preference: &Option<AppliedPreference<T>>,
    describe: impl FnOnce(&T) -> Option<String>,
) -> Option<String> {
    let (value, status) = match preference.as_ref()? {
        AppliedPreference::Applied(value) => (value, "Applied"),
        AppliedPreference::AlreadySet(value) => (value, "Already set"),
    };
    Some(match describe(value) {
        Some(display) => format!("{display} · {status}"),
        None => status.into(),
    })
}

fn skipped_preferences(preview: &ImportPreview, selection: ImportSelection) -> Vec<&'static str> {
    [
        (
            preview.search_engine.is_some() && !selection.search_engine,
            "default search engine",
        ),
        (
            preview.home_page.is_some() && !selection.home_page,
            "home page",
        ),
        (
            preview.default_zoom_factor.is_some() && !selection.default_zoom_factor,
            "default zoom",
        ),
    ]
    .into_iter()
    .filter_map(|(skipped, label)| skipped.then_some(label))
    .collect()
}

fn skipped_details(report: &TransferCounts, context: &TransferContext) -> String {
    let mut sections = Vec::new();
    for (label, counts) in [
        ("Duplicates", &report.duplicates),
        ("Unsupported items", &report.unsupported),
        ("Categories you skipped", &report.deselected),
    ] {
        if *counts != ImportCounts::default() {
            let entries = [
                (counts.windows, "window", "windows"),
                (counts.tabs, "tab", "tabs"),
                (counts.groups, "tab group", "tab groups"),
                (counts.bookmarks, "bookmark", "bookmarks"),
                (
                    counts.bookmark_folders,
                    "bookmark folder",
                    "bookmark folders",
                ),
                (counts.history, "history entry", "history entries"),
                (
                    counts.extensions,
                    "extension inventory entry",
                    "extension inventory entries",
                ),
            ]
            .into_iter()
            .filter(|(count, _, _)| *count != 0)
            .map(|(count, singular, plural)| quantity(count, singular, plural))
            .collect::<Vec<_>>()
            .join(", ");
            sections.push(format!("{label}: {entries}"));
        }
    }
    if !context.skipped_preferences.is_empty() {
        sections.push(format!(
            "Preferences you skipped: {}",
            context.skipped_preferences.join(", ")
        ));
    }
    if !context.conflicting_preferences.is_empty() {
        sections.push(format!(
            "Source profiles disagree on {}.",
            context.conflicting_preferences.join(", ")
        ));
    }
    if report.detached_tab_groups != 0 {
        sections.push(format!(
            "Tabs without a matching source group: {}",
            report.detached_tab_groups
        ));
    }
    sections.join("\n\n")
}

fn quantity(count: usize, singular: &str, plural: &str) -> String {
    let label = if count == 1 { singular } else { plural };
    format!("{count} {label}")
}

#[derive(Default)]
struct TaskPage<'a> {
    title: &'a str,
    instruction: &'a str,
    content: &'a str,
    details: &'a str,
    details_label: &'a str,
    footer: &'a str,
    buttons: &'a [(i32, &'a str)],
    command_links: bool,
    hide_cancel: bool,
    privacy_link: bool,
    callback: PFTASKDIALOGCALLBACK,
    callback_data: isize,
}

impl TaskPage<'_> {
    fn show(&self, owner: HWND) -> Option<i32> {
        let title = wide(self.title);
        let instruction = wide(self.instruction);
        let content = wide(self.content);
        let details = wide(self.details);
        let details_label = wide(self.details_label);
        let footer = wide(self.footer);
        let button_text: Vec<_> = self.buttons.iter().map(|(_, text)| wide(text)).collect();
        let buttons: Vec<_> = self
            .buttons
            .iter()
            .zip(&button_text)
            .map(|(&(id, _), text)| TASKDIALOG_BUTTON {
                nButtonID: id,
                pszButtonText: text.as_ptr(),
            })
            .collect();
        let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW;
        if self.command_links {
            flags |= TDF_USE_COMMAND_LINKS;
        }
        if self.privacy_link {
            flags |= TDF_ENABLE_HYPERLINKS;
        }
        if self.callback.is_some() {
            flags |= TDF_CALLBACK_TIMER | TDF_SHOW_MARQUEE_PROGRESS_BAR;
        }
        let mut selected = IDCANCEL;
        let result = unsafe {
            TaskDialogIndirect(
                &TASKDIALOGCONFIG {
                    cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
                    hwndParent: owner,
                    hInstance: GetModuleHandleW(null()),
                    dwFlags: flags,
                    dwCommonButtons: if self.hide_cancel {
                        0
                    } else {
                        TDCBF_CANCEL_BUTTON
                    },
                    pszWindowTitle: title.as_ptr(),
                    Anonymous1: TASKDIALOGCONFIG_0 {
                        pszMainIcon: std::ptr::without_provenance::<u16>(1),
                    },
                    pszMainInstruction: instruction.as_ptr(),
                    pszContent: content.as_ptr(),
                    cButtons: buttons.len() as u32,
                    pButtons: if buttons.is_empty() {
                        null()
                    } else {
                        buttons.as_ptr()
                    },
                    nDefaultButton: self.buttons.first().map_or(IDCANCEL, |&(id, _)| id),
                    pszExpandedInformation: optional_text(&details),
                    pszExpandedControlText: optional_text(&details_label),
                    pszCollapsedControlText: optional_text(&details_label),
                    pszFooter: optional_text(&footer),
                    pfCallback: if self.privacy_link {
                        Some(privacy_link_proc)
                    } else {
                        self.callback
                    },
                    lpCallbackData: self.callback_data,
                    cxWidth: 310,
                    ..TASKDIALOGCONFIG::default()
                },
                &mut selected,
                null_mut(),
                null_mut(),
            )
        };
        (result >= 0).then_some(selected)
    }
}

unsafe extern "system" fn privacy_link_proc(
    hwnd: HWND,
    message: u32,
    _: WPARAM,
    _: LPARAM,
    _: isize,
) -> i32 {
    if message == TDN_HYPERLINK_CLICKED as u32 {
        crate::platform::open_external(hwnd, MICROSOFT_PRIVACY);
    }
    0
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn optional_text(text: &[u16]) -> *const u16 {
    if text.len() == 1 {
        null()
    } else {
        text.as_ptr()
    }
}

struct Progress<T> {
    worker: JoinHandle<T>,
    completed: bool,
}

fn with_progress<T: Send + 'static>(
    owner: HWND,
    instruction: &str,
    content: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let worker = match thread::Builder::new()
        .name("astra-import".into())
        .spawn(work)
    {
        Ok(worker) => worker,
        Err(_) => {
            dialog::info(
                owner,
                "Could not start the import",
                "Try the operation again.",
            );
            return None;
        }
    };
    if worker.is_finished() {
        return worker.join().ok();
    }
    let mut progress = Progress {
        worker,
        completed: false,
    };
    let page = TaskPage {
        title: "Import from Edge or Chrome",
        instruction,
        content,
        callback: Some(progress_proc::<T>),
        callback_data: &mut progress as *mut Progress<T> as isize,
        ..TaskPage::default()
    };
    let status = page.show(owner);
    if progress.completed || status.is_none() {
        return progress.worker.join().ok();
    }
    None
}

unsafe extern "system" fn progress_proc<T>(
    hwnd: HWND,
    message: u32,
    _: WPARAM,
    _: LPARAM,
    data: isize,
) -> i32 {
    if message == TDN_CREATED as u32 {
        SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_MARQUEE as u32, 1, 0);
    }
    if message == TDN_TIMER as u32 {
        let progress = data as *mut Progress<T>;
        if (*progress).worker.is_finished() {
            (*progress).completed = true;
            SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as usize, 0);
        }
    }
    0
}

#[derive(Clone)]
struct Draft {
    selection: ImportSelection,
    new_profile: bool,
    name: String,
}

impl Draft {
    fn new(counts: &ImportCounts) -> Self {
        Self {
            selection: ImportSelection {
                tabs: counts.tabs != 0,
                bookmarks: counts.bookmarks != 0 || counts.bookmark_folders != 0,
                history: counts.history != 0,
                extensions: counts.extensions != 0,
                ..ImportSelection::default()
            },
            new_profile: false,
            name: "Imported workspace".into(),
        }
    }

    fn transfer_context(
        &self,
        preview: &ImportPreview,
        profile_name: &str,
        source_summary: &str,
    ) -> TransferContext {
        TransferContext {
            source: source_summary.to_owned(),
            destination: if self.new_profile {
                format!("New Astra profile · {}", self.name)
            } else {
                format!("Current Astra profile · {profile_name}")
            },
            skipped_preferences: skipped_preferences(preview, self.selection),
            conflicting_preferences: Vec::new(),
        }
    }
}

fn choose_items(
    owner: HWND,
    preview: &ImportPreview,
    draft: &mut Draft,
    windows: &[migration::Window],
    origins: Option<&HashMap<i64, String>>,
    source_summary: &str,
    window_ids: &mut HashSet<i64>,
) -> Option<i32> {
    let summary = format!(
        "Source: {source_summary}\r\nSelect the information to transfer and where it goes."
    );
    let counts = preview.counts;
    let home_page = preview.home_page.as_deref().map(|address| {
        let origin = model::navigation::origin(address);
        // Leave room for the checkbox label while keeping the scheme and port visible.
        let origin = if origin.len() > 45 {
            format!("{}…{}", &origin[..24], &origin[origin.len() - 20..])
        } else {
            origin
        };
        (
            HOME_PAGE,
            format!("H&ome page · {}", origin.replace('&', "&&")),
        )
    });
    let default_zoom = preview.default_zoom_factor.map(|factor| {
        (
            DEFAULT_ZOOM,
            format!("Default &zoom · {}%", crate::settings::zoom_percent(factor)),
        )
    });
    let row_height = 14;
    let extra_height =
        row_height * (u16::from(home_page.is_some()) + u16::from(default_zoom.is_some()));
    let mut template = dialog::Template::new(
        "Import from Edge or Chrome · 2 of 3",
        298,
        232 + extra_height,
    );
    template.add(
        STATIC,
        u16::MAX,
        SS_NOPREFIX,
        0,
        [10, 10, 278, 25],
        &summary,
    );
    for (title, bounds) in [
        ("Information to import", [8, 39, 282, 91 + extra_height]),
        ("Destination", [8, 135 + extra_height, 282, 53]),
    ] {
        template.add(BUTTON, u16::MAX, BS_GROUPBOX as u32, 0, bounds, title);
    }
    let choose_windows = windows.len() > 1 && counts.tabs != 0;
    template.add(
        BUTTON,
        TABS,
        WS_TABSTOP | BS_AUTOCHECKBOX as u32,
        0,
        [16, 53, if choose_windows { 175 } else { 264 }, 12],
        &format!(
            "&Workspace · {} tabs, {} windows, {} groups",
            counts.tabs, counts.windows, counts.groups
        ),
    );
    if choose_windows {
        template.add(
            BUTTON,
            CHOOSE_WINDOWS,
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            0,
            [192, 51, 88, 14],
            "Choose &windows…",
        );
    }
    let categories = [
        (
            BOOKMARKS,
            format!(
                "&Bookmarks · {} links, {} folders",
                counts.bookmarks, counts.bookmark_folders
            ),
        ),
        (HISTORY, format!("&History · {} entries", counts.history)),
        (
            EXTENSIONS,
            format!("&Extension inventory · {} entries", counts.extensions),
        ),
        (
            SEARCH_ENGINE,
            match &preview.search_engine {
                Some(provider) => format!("Default &search engine · {provider}"),
                None => "Default &search engine · Unavailable in this export".into(),
            },
        ),
    ];
    for (row, (id, label)) in categories
        .into_iter()
        .chain(home_page)
        .chain(default_zoom)
        .enumerate()
    {
        template.add(
            BUTTON,
            id,
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            0,
            [16, 53 + (row as u16 + 1) * row_height, 264, 12],
            &label,
        );
    }
    template.add(
        BUTTON,
        MERGE,
        WS_TABSTOP | WS_GROUP | BS_AUTORADIOBUTTON as u32,
        0,
        [16, 145 + extra_height, 260, 12],
        "Merge into the &current profile",
    );
    template.add(
        BUTTON,
        NEW,
        WS_TABSTOP | BS_AUTORADIOBUTTON as u32,
        0,
        [16, 159 + extra_height, 124, 12],
        "Create a &new Astra profile",
    );
    template.add(
        STATIC,
        PROFILE_LABEL,
        0,
        0,
        [28, 173 + extra_height, 50, 11],
        "&Profile name",
    );
    template.add(
        EDIT,
        PROFILE_NAME,
        WS_TABSTOP | WS_GROUP | ES_AUTOHSCROLL as u32,
        WS_EX_CLIENTEDGE,
        [80, 171 + extra_height, 200, 13],
        "",
    );
    template.add(
        STATIC,
        VALIDATION,
        SS_NOPREFIX,
        0,
        [11, 191 + extra_height, 277, 22],
        "",
    );
    for (id, label, bounds, style) in [
        (
            BACK,
            "Choose another &file",
            [8, 214 + extra_height, 84, 14],
            WS_GROUP,
        ),
        (
            IDOK,
            "&Review",
            [182, 214 + extra_height, 52, 14],
            BS_DEFPUSHBUTTON as u32,
        ),
        (
            IDCANCEL,
            "Cancel",
            [238, 214 + extra_height, 52, 14],
            BS_PUSHBUTTON as u32,
        ),
    ] {
        template.add(BUTTON, id as u16, WS_TABSTOP | style, 0, bounds, label);
    }
    let mut context = SelectionContext {
        draft,
        preview,
        windows,
        origins,
        window_ids,
    };
    let result = unsafe {
        template.show_custom(
            owner,
            Some(selection_proc),
            &mut context as *mut SelectionContext<'_> as isize,
        )
    };
    if result == -1 {
        dialog::info(
            owner,
            "Could not open the import preview",
            "Try reopening the import wizard.",
        );
        return None;
    }
    Some(result as i32)
}

struct SelectionContext<'a> {
    draft: &'a mut Draft,
    preview: &'a ImportPreview,
    windows: &'a [migration::Window],
    origins: Option<&'a HashMap<i64, String>>,
    window_ids: &'a mut HashSet<i64>,
}

unsafe extern "system" fn selection_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, DWLP_USER, lparam);
        let context = &*(lparam as *const SelectionContext<'_>);
        let draft = &context.draft;
        let preview = context.preview;
        let counts = preview.counts;
        for (id, selected, present) in [
            (TABS, draft.selection.tabs, counts.tabs != 0),
            (
                BOOKMARKS,
                draft.selection.bookmarks,
                counts.bookmarks != 0 || counts.bookmark_folders != 0,
            ),
            (HISTORY, draft.selection.history, counts.history != 0),
            (
                EXTENSIONS,
                draft.selection.extensions,
                counts.extensions != 0,
            ),
            (
                SEARCH_ENGINE,
                draft.selection.search_engine,
                preview.search_engine.is_some(),
            ),
            (
                HOME_PAGE,
                draft.selection.home_page,
                preview.home_page.is_some(),
            ),
            (
                DEFAULT_ZOOM,
                draft.selection.default_zoom_factor,
                preview.default_zoom_factor.is_some(),
            ),
        ] {
            let control = GetDlgItem(hwnd, id.into());
            if !control.is_null() {
                CheckDlgButton(hwnd, id.into(), u32::from(selected && present));
                EnableWindow(control, i32::from(present));
            }
        }
        CheckRadioButton(
            hwnd,
            MERGE.into(),
            NEW.into(),
            if draft.new_profile { NEW } else { MERGE }.into(),
        );
        let edit = GetDlgItem(hwnd, PROFILE_NAME.into());
        SendMessageW(edit, EM_SETLIMITTEXT, 64, 0);
        SetDlgItemTextW(hwnd, PROFILE_NAME.into(), wide(&draft.name).as_ptr());
        update_selection_ui(hwnd, context);
        return 1;
    }
    if message == WM_CLOSE {
        EndDialog(hwnd, IDCANCEL as isize);
        return 1;
    }
    if message != WM_COMMAND {
        return 0;
    }
    let data = GetWindowLongPtrW(hwnd, DWLP_USER) as *mut SelectionContext<'_>;
    if data.is_null() {
        return 0;
    }
    match (wparam & 0xffff) as i32 {
        IDCANCEL | BACK => {
            EndDialog(hwnd, (wparam & 0xffff) as isize);
            1
        }
        IDOK => {
            let new_profile = checked(hwnd, NEW);
            let selection = checked_selection(hwnd);
            if !has_selection(selection, !(*data).window_ids.is_empty()) {
                return 1;
            }
            let mut name = [0; 65];
            let len = GetDlgItemTextW(
                hwnd,
                PROFILE_NAME.into(),
                name.as_mut_ptr(),
                name.len() as i32,
            );
            let name = String::from_utf16_lossy(&name[..len as usize]);
            if new_profile {
                if let Err(error) = crate::profiles::validate_name(&name) {
                    SetDlgItemTextW(hwnd, VALIDATION.into(), wide(&error).as_ptr());
                    return 1;
                }
            }
            *(*data).draft = Draft {
                selection,
                new_profile,
                name,
            };
            EndDialog(hwnd, IDOK as isize);
            1
        }
        id if id == i32::from(CHOOSE_WINDOWS) => {
            window_selection::choose(hwnd, (*data).windows, (*data).origins, (*data).window_ids);
            update_selection_ui(hwnd, &*data);
            1
        }
        id if [
            TABS,
            BOOKMARKS,
            HISTORY,
            EXTENSIONS,
            SEARCH_ENGINE,
            HOME_PAGE,
            DEFAULT_ZOOM,
            MERGE,
            NEW,
            PROFILE_NAME,
        ]
        .contains(&(id as u16)) =>
        {
            update_selection_ui(hwnd, &*data);
            1
        }
        _ => 0,
    }
}

unsafe fn checked(hwnd: HWND, id: u16) -> bool {
    IsDlgButtonChecked(hwnd, id.into()) == BST_CHECKED
}

unsafe fn checked_selection(hwnd: HWND) -> ImportSelection {
    ImportSelection {
        tabs: checked(hwnd, TABS),
        bookmarks: checked(hwnd, BOOKMARKS),
        history: checked(hwnd, HISTORY),
        extensions: checked(hwnd, EXTENSIONS),
        search_engine: checked(hwnd, SEARCH_ENGINE),
        home_page: checked(hwnd, HOME_PAGE),
        default_zoom_factor: checked(hwnd, DEFAULT_ZOOM),
    }
}

fn has_selection(selection: ImportSelection, has_windows: bool) -> bool {
    (selection.tabs && has_windows)
        || selection.bookmarks
        || selection.history
        || selection.extensions
        || selection.search_engine
        || selection.home_page
        || selection.default_zoom_factor
}

unsafe fn update_selection_ui(hwnd: HWND, context: &SelectionContext<'_>) {
    let new_profile = i32::from(checked(hwnd, NEW));
    let selection = checked_selection(hwnd);
    let has_data = has_selection(selection, !context.window_ids.is_empty());
    let choose_windows = GetDlgItem(hwnd, CHOOSE_WINDOWS.into());
    if !choose_windows.is_null() {
        let caption = format!(
            "&Workspace · {} of {} windows selected",
            context.window_ids.len(),
            context.windows.len(),
        );
        SetDlgItemTextW(hwnd, TABS.into(), wide(&caption).as_ptr());
        EnableWindow(choose_windows, i32::from(checked(hwnd, TABS)));
    }
    EnableWindow(GetDlgItem(hwnd, PROFILE_NAME.into()), new_profile);
    EnableWindow(GetDlgItem(hwnd, PROFILE_LABEL.into()), new_profile);
    EnableWindow(GetDlgItem(hwnd, IDOK), i32::from(has_data));
    let status = if selection.home_page || selection.default_zoom_factor {
        "Astra will apply the selected preferences to the destination profile."
    } else if selection.search_engine {
        "Astra will use this provider for searches from the address bar."
    } else if has_data && new_profile != 0 {
        "Astra will open the imported workspace in a separate profile."
    } else if has_data {
        "Extensions are imported as an inventory. Sign in to sites in Astra as needed."
    } else if selection.tabs {
        "Choose at least one source window or select another category."
    } else {
        "Select at least one available category to continue."
    };
    SetDlgItemTextW(hwnd, VALIDATION.into(), wide(status).as_ptr());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_adapter::{apply, existing_data};
    use migration::parse_export;

    #[test]
    fn merge_review_requires_a_transfer_and_identifies_matching_preferences() {
        let export = parse_export(
            br#"{
                "version": 1,
                "source": "chrome",
                "searchEngine": "Google",
                "homePage": "https://home.example.test/private",
                "defaultZoomFactor": 1.25,
                "bookmarks": [{"title": "Bookmark", "url": "https://example.test/"}]
            }"#,
        )
        .unwrap();
        let preferences_only = ImportSelection {
            bookmarks: false,
            search_engine: true,
            home_page: true,
            default_zoom_factor: true,
            ..ImportSelection::default()
        };
        let existing = migration::ExistingData::default();
        let plan = export.plan(preferences_only, &existing);
        let mut destination = Settings {
            home: "https://home.example.test/private".into(),
            default_zoom: 1.25,
            ..Settings::default()
        };

        let (has_changes, summary) = import_review(&plan.report, Some(&destination));
        assert!(!has_changes);
        assert_eq!(
            summary,
            "Default search engine: Google · Already set\nHome page: Already set\nDefault zoom: 125% · Already set"
        );

        let with_bookmarks = export.plan(
            ImportSelection {
                bookmarks: true,
                ..preferences_only
            },
            &existing,
        );
        assert!(import_review(&with_bookmarks.report, Some(&destination)).0);

        destination.default_zoom = 1.0;
        let (has_changes, summary) = import_review(&plan.report, Some(&destination));
        assert!(has_changes);
        assert!(summary.ends_with("Default zoom: 125%"));

        let (has_changes, summary) = import_review(&plan.report, None);
        assert!(has_changes);
        assert!(summary.contains("Home page: Will update"));
        assert!(!summary.contains("home.example.test"));
    }

    #[test]
    fn create_profile_review_allows_a_selected_default_preference() {
        let settings = Settings::default();
        let report = ImportReport {
            search_engine: Some(settings.search.clone()),
            ..ImportReport::default()
        };
        assert!(import_review(&report, None).0);
        assert!(!import_review(&report, Some(&settings)).0);
        assert!(!import_review(&ImportReport::default(), None).0);
    }

    #[test]
    fn transfer_report_identifies_profiles_and_reports_only_imported_windows() {
        let mut export = parse_export(include_bytes!(
            "../../../extensions/companion/test/fixtures/chrome-session.json"
        ))
        .unwrap();
        export.profile_name = Some(" Source profile\u{202e} ".into());
        export.search_engine = Some("Ecosia".into());
        let home = "https://private-home.test/private-section";
        export.home_page = Some(home.into());
        export.default_zoom_factor = Some(1.25);
        let mut unsupported = export.windows[0].tabs[0].clone();
        unsupported.id = 99;
        unsupported.url = "chrome://settings/".into();
        export.windows[0].tabs.push(unsupported);
        let preview = export.preview();
        let mut draft = Draft::new(&preview.counts);
        draft.selection.search_engine = true;
        draft.selection.home_page = true;
        draft.selection.history = false;

        for new_profile in [false, true] {
            let mut state = State::default();
            let (destination, status) = if new_profile {
                ("New Astra profile · Imported workspace", "Applied")
            } else {
                state.session.new_window("https://existing.test/".into());
                state.settings.search = "Ecosia".into();
                state.settings.home = home.into();
                state.bookmarks.push(model::Link {
                    url: "https://example.test/docs".into(),
                    ..model::Link::default()
                });
                ("Current Astra profile · Personal", "Already set")
            };
            draft.new_profile = new_profile;
            let plan = export.plan(draft.selection, &existing_data(&state));
            let report = apply(
                &mut state,
                ImportRequest {
                    plan,
                    context: draft.transfer_context(&preview, "Personal", &source_label(&preview)),
                },
            );
            let (summary, details) = applied_report_text(&report);
            assert!(summary.contains("Source: Google Chrome · Source profile"));
            assert!(summary.contains(&format!("Destination: {destination}")));
            assert!(summary.contains("Windows: 2\nTabs: 3\nTab groups: 1"));
            assert!(summary.contains(&format!("Default search engine: Ecosia · {status}")));
            assert!(summary.contains(&format!("Home page: {status}")));
            assert_eq!(state.session.windows.len(), if new_profile { 2 } else { 3 });
            assert!(details.contains("Window 1 · 2 tabs, 1 group, 1 pinned, 1 muted"));
            assert!(details.contains("Window 2 · 1 tab, 0 groups, 0 pinned, 0 muted"));
            assert!(details
                .contains("Tabs · 3 transferred · 0 duplicates · 1 unsupported · 0 not selected"));
            assert!(details.contains(
                "History entries · 0 transferred · 0 duplicates · 0 unsupported · 1 not selected"
            ));
            assert!(details.contains("Default zoom · Not selected"));
            assert!(details.contains(&format!("Default search engine · Ecosia · {status}")));
            assert!(details.contains(&format!("Home page · {status}")));
            let bookmark_duplicates = usize::from(!new_profile);
            let bookmark_transfers = 1 - bookmark_duplicates;
            assert!(details.contains(&format!(
                "Bookmarks · {bookmark_transfers} transferred · {bookmark_duplicates} duplicates · 0 unsupported · 0 not selected"
            )));
            assert!(!details.contains("Source profile"));
            assert!(!details.contains(destination));
            for private in [
                "private-home.test",
                "private-section",
                "chrome://",
                "example.test",
                "existing.test",
                "Documentation",
                "Example extension",
                "Bookmarks bar",
            ] {
                assert!(!summary.contains(private));
                assert!(!details.contains(private));
            }
        }
    }

    #[test]
    fn profile_labels_fall_back_to_the_validated_browser_name() {
        let export = parse_export(br#"{"version":1,"source":"edge"}"#).unwrap();
        let mut preview = export.preview();
        for name in [
            None,
            Some(""),
            Some("https://private.test"),
            Some("me@private.test"),
        ] {
            preview.profile_name = name.map(str::to_owned);
            assert_eq!(source_label(&preview), "Microsoft Edge · Unlabeled profile");
        }
    }
}
