//! Local planning for Chrome and Edge companion exports and Edge Favorites files.

mod edge_favorites;

use model::navigation::storable_url;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::io::Read;

pub const EXPORT_VERSION: u32 = 1;
pub const MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;
const MAX_WINDOWS: usize = 512;
const MAX_TABS: usize = 20_000;
const MAX_GROUPS: usize = 20_000;
const MAX_BOOKMARK_NODES: usize = 100_000;
const MAX_BOOKMARK_DEPTH: usize = 32;
const MAX_PROJECTED_BOOKMARK_PATH_BYTES: usize = MAX_EXPORT_BYTES;
const MAX_HISTORY: usize = 100_000;
const MAX_EXTENSIONS: usize = 4_096;
const MAX_TITLE_BYTES: usize = 16_384;
const MAX_URL_BYTES: usize = 32_768;
const MAX_EXPORT_OBJECTS: usize =
    1 + MAX_WINDOWS + MAX_TABS + MAX_GROUPS + MAX_BOOKMARK_NODES + MAX_HISTORY + MAX_EXTENSIONS;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExport {
    pub version: u32,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_zoom_factor: Option<f64>,
    #[serde(default)]
    pub windows: Vec<Window>,
    #[serde(default)]
    pub bookmarks: Vec<Bookmark>,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
    #[serde(default)]
    pub extensions: Vec<ExtensionEntry>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub id: i64,
    #[serde(default)]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[i32; 4]>,
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub groups: Vec<TabGroup>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tab {
    pub id: i64,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub group_id: Option<i64>,
    pub index: usize,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabGroup {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    pub color: String,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bookmark {
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Bookmark>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub url: String,
    #[serde(default)]
    pub title: String,
    pub last_visit_time: f64,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionEntry {
    pub name: String,
    pub id: String,
    pub version: String,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCounts {
    pub windows: usize,
    pub tabs: usize,
    pub groups: usize,
    pub bookmarks: usize,
    pub bookmark_folders: usize,
    pub history: usize,
    pub extensions: usize,
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub source: String,
    pub profile_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_page: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_zoom_factor: Option<f64>,
    pub counts: ImportCounts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImportSelection {
    pub tabs: bool,
    pub bookmarks: bool,
    pub history: bool,
    pub extensions: bool,
    pub search_engine: bool,
    pub home_page: bool,
    pub default_zoom_factor: bool,
}

impl Default for ImportSelection {
    fn default() -> Self {
        Self {
            tabs: true,
            bookmarks: true,
            history: true,
            extensions: true,
            search_engine: false,
            home_page: false,
            default_zoom_factor: false,
        }
    }
}

#[derive(Default)]
pub struct ExistingData {
    pub bookmark_urls: HashSet<String>,
    /// Folder title components in root-to-leaf order.
    pub bookmark_folders: HashSet<Vec<String>>,
    pub history_urls: HashSet<String>,
    pub extension_ids: HashSet<String>,
}

#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub imported: ImportCounts,
    pub duplicates: ImportCounts,
    pub unsupported: ImportCounts,
    pub deselected: ImportCounts,
    pub detached_tab_groups: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_page: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_zoom_factor: Option<f64>,
}

impl fmt::Debug for ImportReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ImportReport")
            .field("imported", &self.imported)
            .field("duplicates", &self.duplicates)
            .field("unsupported", &self.unsupported)
            .field("deselected", &self.deselected)
            .field("detached_tab_groups", &self.detached_tab_groups)
            .field("search_engine", &self.search_engine)
            .field("has_home_page", &self.home_page.is_some())
            .field("default_zoom_factor", &self.default_zoom_factor)
            .finish()
    }
}

/// Changes to apply in the destination profile's transaction.
pub struct ImportPlan {
    pub windows: Vec<Window>,
    /// Existing folders can appear as ancestors for newly imported bookmarks.
    pub bookmarks: Vec<Bookmark>,
    pub history: Vec<HistoryEntry>,
    pub extensions: Vec<ExtensionEntry>,
    pub search_engine: Option<String>,
    pub home_page: Option<String>,
    pub default_zoom_factor: Option<f64>,
    pub report: ImportReport,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImportError {
    Unreadable,
    MalformedJson { line: usize, column: usize },
    UnsupportedVersion(u32),
    UnsupportedSource,
    LimitExceeded(&'static str),
    InvalidStructure(&'static str),
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable => write!(formatter, "Could not read the session export"),
            Self::MalformedJson { line, column } => {
                write!(
                    formatter,
                    "Invalid export JSON at line {line}, column {column}"
                )
            }
            Self::UnsupportedVersion(version) => {
                write!(formatter, "Unsupported session export version {version}")
            }
            Self::UnsupportedSource => write!(formatter, "Select an Edge or Chrome export"),
            Self::LimitExceeded(field) => write!(formatter, "Export limit exceeded for {field}"),
            Self::InvalidStructure(field) => {
                write!(formatter, "Invalid export structure for {field}")
            }
        }
    }
}

impl Error for ImportError {}

impl fmt::Debug for SessionExport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionExport")
            .field("version", &self.version)
            .field("counts", &self.counts())
            .finish_non_exhaustive()
    }
}

/// Reads at most one byte beyond the export size limit.
pub fn read_export(reader: impl Read) -> Result<SessionExport, ImportError> {
    parse_export(&read_export_bytes(reader)?)
}

/// Reads the UTF-8 HTML file exported from Microsoft Edge Favorites.
pub fn read_edge_favorites(reader: impl Read) -> Result<SessionExport, ImportError> {
    let bytes = read_export_bytes(reader)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let html = std::str::from_utf8(bytes).map_err(|_| edge_favorites::INVALID_HTML)?;
    let export = SessionExport {
        version: EXPORT_VERSION,
        source: String::from("edge"),
        profile_name: None,
        search_engine: None,
        home_page: None,
        default_zoom_factor: None,
        windows: Vec::new(),
        bookmarks: edge_favorites::parse(html)?,
        history: Vec::new(),
        extensions: Vec::new(),
    };
    export.validate()?;
    Ok(export)
}

fn read_export_bytes(reader: impl Read) -> Result<Vec<u8>, ImportError> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_EXPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ImportError::Unreadable)?;
    check_limit(bytes.len(), MAX_EXPORT_BYTES, "file size")?;
    Ok(bytes)
}

pub fn parse_export(bytes: &[u8]) -> Result<SessionExport, ImportError> {
    check_limit(bytes.len(), MAX_EXPORT_BYTES, "file size")?;
    check_object_budget(bytes)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut export: SessionExport =
        serde_json::from_slice(bytes).map_err(|error| ImportError::MalformedJson {
            line: error.line(),
            column: error.column(),
        })?;
    export.validate()?;
    export.source.make_ascii_lowercase();
    Ok(export)
}

impl SessionExport {
    pub fn preview(&self) -> ImportPreview {
        ImportPreview {
            source: self.source.clone(),
            profile_name: self.profile_name.clone(),
            search_engine: self.supported_search_engine().map(str::to_owned),
            home_page: self.supported_home_page(),
            default_zoom_factor: self.supported_default_zoom_factor(),
            counts: self.counts(),
        }
    }

    pub fn plan(&self, selection: ImportSelection, existing: &ExistingData) -> ImportPlan {
        self.plan_selected_windows(selection, existing, None)
    }

    /// Plans the selected categories and optionally restricts the workspace to source window IDs.
    /// A missing filter includes every source window. An empty set excludes every source window.
    pub fn plan_selected_windows(
        &self,
        selection: ImportSelection,
        existing: &ExistingData,
        window_ids: Option<&HashSet<i64>>,
    ) -> ImportPlan {
        let mut plan = ImportPlan {
            windows: Vec::new(),
            bookmarks: Vec::new(),
            history: Vec::new(),
            extensions: Vec::new(),
            search_engine: None,
            home_page: None,
            default_zoom_factor: None,
            report: ImportReport::default(),
        };
        let offered = self.counts();
        if selection.tabs {
            plan.windows = plan_windows(&self.windows, window_ids, &mut plan.report);
        } else {
            plan.report.deselected.windows = offered.windows;
            plan.report.deselected.tabs = offered.tabs;
            plan.report.deselected.groups = offered.groups;
        }
        if selection.bookmarks {
            let mut seen = existing
                .bookmark_urls
                .iter()
                .filter_map(|url| import_url(url, false))
                .collect();
            let mut folders = existing.bookmark_folders.clone();
            plan.bookmarks = plan_bookmarks(
                &self.bookmarks,
                &mut Vec::new(),
                &mut seen,
                &mut folders,
                &mut plan.report,
            );
        } else {
            plan.report.deselected.bookmarks = offered.bookmarks;
            plan.report.deselected.bookmark_folders = offered.bookmark_folders;
        }
        if selection.history {
            plan.history = plan_history(&self.history, &existing.history_urls, &mut plan.report);
        } else {
            plan.report.deselected.history = offered.history;
        }
        if selection.extensions {
            let mut seen: HashSet<&str> =
                existing.extension_ids.iter().map(String::as_str).collect();
            for extension in &self.extensions {
                if seen.insert(&extension.id) {
                    plan.extensions.push(extension.clone());
                    plan.report.imported.extensions += 1;
                } else {
                    plan.report.duplicates.extensions += 1;
                }
            }
        } else {
            plan.report.deselected.extensions = offered.extensions;
        }
        if selection.search_engine {
            plan.search_engine = self.supported_search_engine().map(str::to_owned);
            plan.report.search_engine = plan.search_engine.clone();
        }
        if selection.home_page {
            plan.home_page = self.supported_home_page();
            plan.report.home_page = plan.home_page.clone();
        }
        if selection.default_zoom_factor {
            plan.default_zoom_factor = self.supported_default_zoom_factor();
            plan.report.default_zoom_factor = plan.default_zoom_factor;
        }
        plan
    }

    fn supported_search_engine(&self) -> Option<&str> {
        // Match the canonical provider names in model::navigation and the companion.
        self.search_engine
            .as_deref()
            .filter(|name| matches!(*name, "Google" | "Bing" | "DuckDuckGo" | "Brave" | "Ecosia"))
    }

    fn supported_home_page(&self) -> Option<String> {
        self.home_page
            .as_deref()
            .and_then(|url| import_url(url, false))
    }

    fn supported_default_zoom_factor(&self) -> Option<f64> {
        self.default_zoom_factor
            .filter(|factor| (0.25..=5.0).contains(factor))
    }

    fn counts(&self) -> ImportCounts {
        let mut counts = ImportCounts {
            windows: self.windows.len(),
            tabs: self.windows.iter().map(|window| window.tabs.len()).sum(),
            groups: self.windows.iter().map(|window| window.groups.len()).sum(),
            history: self.history.len(),
            extensions: self.extensions.len(),
            ..ImportCounts::default()
        };
        count_bookmarks(&self.bookmarks, &mut counts);
        counts
    }

    /// Checks the structural limits after combining already parsed exports.
    pub fn validate(&self) -> Result<(), ImportError> {
        if self.version != EXPORT_VERSION {
            return Err(ImportError::UnsupportedVersion(self.version));
        }
        if !self.source.eq_ignore_ascii_case("chrome") && !self.source.eq_ignore_ascii_case("edge")
        {
            return Err(ImportError::UnsupportedSource);
        }
        if let Some(name) = &self.profile_name {
            check_limit(name.len(), MAX_TITLE_BYTES, "profile name")?;
        }
        if self.search_engine.is_some() && self.supported_search_engine().is_none() {
            return Err(ImportError::InvalidStructure("search engine"));
        }
        if self.home_page.is_some() && self.supported_home_page().is_none() {
            return Err(ImportError::InvalidStructure("home page"));
        }
        if self.default_zoom_factor.is_some() && self.supported_default_zoom_factor().is_none() {
            return Err(ImportError::InvalidStructure("default zoom factor"));
        }
        check_limit(self.windows.len(), MAX_WINDOWS, "windows")?;
        check_limit(self.history.len(), MAX_HISTORY, "history")?;
        check_limit(self.extensions.len(), MAX_EXTENSIONS, "extensions")?;
        check_limit(
            self.windows.iter().map(|window| window.tabs.len()).sum(),
            MAX_TABS,
            "tabs",
        )?;
        check_limit(
            self.windows.iter().map(|window| window.groups.len()).sum(),
            MAX_GROUPS,
            "groups",
        )?;

        let mut window_ids = HashSet::new();
        let mut tab_ids = HashSet::new();
        for window in &self.windows {
            validate_id(window.id, &mut window_ids, "window IDs")?;
            if matches!(window.bounds, Some([_, _, width, height]) if width <= 0 || height <= 0) {
                return Err(ImportError::InvalidStructure("window bounds"));
            }
            let mut group_ids = HashSet::new();
            for group in &window.groups {
                validate_id(group.id, &mut group_ids, "tab group IDs")?;
                check_limit(group.title.len(), MAX_TITLE_BYTES, "tab group title")?;
                check_limit(group.color.len(), 32, "tab group color")?;
            }
            for tab in &window.tabs {
                validate_id(tab.id, &mut tab_ids, "tab IDs")?;
                check_limit(tab.title.len(), MAX_TITLE_BYTES, "tab title")?;
            }
        }

        let mut bookmark_count = 0;
        let mut projected_path_bytes = 0;
        validate_bookmarks(
            &self.bookmarks,
            1,
            0,
            &mut bookmark_count,
            &mut projected_path_bytes,
        )?;
        for entry in &self.history {
            check_limit(entry.title.len(), MAX_TITLE_BYTES, "history title")?;
        }
        for extension in &self.extensions {
            check_limit(extension.name.len(), MAX_TITLE_BYTES, "extension name")?;
            check_limit(extension.id.len(), 256, "extension ID")?;
            check_limit(extension.version.len(), 256, "extension version")?;
            if extension.id.is_empty()
                || !extension
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            {
                return Err(ImportError::InvalidStructure("extension ID"));
            }
        }
        Ok(())
    }
}

fn check_object_budget(bytes: &[u8]) -> Result<(), ImportError> {
    // Count records before deserializing so many small JSON objects cannot
    // amplify the byte-limited payload into a much larger heap allocation.
    let mut in_string = false;
    let mut escaped = false;
    let mut count = 0;
    for byte in bytes {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'{' if !in_string => count += 1,
            _ => {}
        }
    }
    check_limit(count, MAX_EXPORT_OBJECTS, "records")
}

fn check_limit(size: usize, limit: usize, name: &'static str) -> Result<(), ImportError> {
    if size > limit {
        Err(ImportError::LimitExceeded(name))
    } else {
        Ok(())
    }
}

fn validate_id(id: i64, seen: &mut HashSet<i64>, name: &'static str) -> Result<(), ImportError> {
    if id < 0 || !seen.insert(id) {
        Err(ImportError::InvalidStructure(name))
    } else {
        Ok(())
    }
}

fn validate_bookmarks(
    nodes: &[Bookmark],
    depth: usize,
    ancestor_path_bytes: usize,
    count: &mut usize,
    projected_path_bytes: &mut usize,
) -> Result<(), ImportError> {
    check_limit(depth, MAX_BOOKMARK_DEPTH, "bookmark depth")?;
    *count += nodes.len();
    check_limit(*count, MAX_BOOKMARK_NODES, "bookmarks")?;
    for node in nodes {
        check_limit(node.title.len(), MAX_TITLE_BYTES, "bookmark title")?;
        if node.url.is_some() && !node.children.is_empty() {
            return Err(ImportError::InvalidStructure(
                "bookmark with URL and children",
            ));
        }

        let path_bytes = if node.url.is_some() {
            ancestor_path_bytes
        } else {
            ancestor_path_bytes
                + usize::from(ancestor_path_bytes != 0)
                + encoded_bookmark_segment_bytes(&node.title)
        };
        // The flat profile store repeats the folder path on each bookmark and folder.
        *projected_path_bytes = projected_path_bytes
            .checked_add(path_bytes)
            .filter(|&total| total <= MAX_PROJECTED_BOOKMARK_PATH_BYTES)
            .ok_or(ImportError::LimitExceeded("expanded bookmark paths"))?;

        if !node.children.is_empty() {
            validate_bookmarks(
                &node.children,
                depth + 1,
                path_bytes,
                count,
                projected_path_bytes,
            )?;
        }
    }
    Ok(())
}

fn encoded_bookmark_segment_bytes(title: &str) -> usize {
    // Keep these byte counts aligned with the native profile bookmark path encoding.
    if title.is_empty() {
        return r"\0".len();
    }
    title.len()
        + title
            .bytes()
            .filter(|&byte| matches!(byte, b'/' | b'\\'))
            .count()
}

fn count_bookmarks(nodes: &[Bookmark], counts: &mut ImportCounts) {
    for node in nodes {
        if node.url.is_some() {
            counts.bookmarks += 1;
        } else {
            counts.bookmark_folders += 1;
            count_bookmarks(&node.children, counts);
        }
    }
}

fn import_url(value: &str, allow_blank: bool) -> Option<String> {
    if value.len() > MAX_URL_BYTES {
        return None;
    }
    if allow_blank && value.eq_ignore_ascii_case("about:blank") {
        return Some(String::from("about:blank"));
    }
    storable_url(value).map(String::from)
}

fn plan_windows(
    windows: &[Window],
    window_ids: Option<&HashSet<i64>>,
    report: &mut ImportReport,
) -> Vec<Window> {
    let mut planned = Vec::new();
    let mut has_focused_window = false;
    for window in windows {
        if window_ids.is_some_and(|ids| !ids.contains(&window.id)) {
            report.deselected.windows += 1;
            report.deselected.tabs += window.tabs.len();
            report.deselected.groups += window.groups.len();
            continue;
        }

        let mut tabs = Vec::new();
        let available_groups: HashSet<i64> = window.groups.iter().map(|group| group.id).collect();
        let mut used_groups = HashSet::new();
        for tab in &window.tabs {
            let Some(url) = import_url(&tab.url, true) else {
                report.unsupported.tabs += 1;
                continue;
            };
            let mut tab = Tab { url, ..tab.clone() };
            if let Some(group_id) = tab.group_id {
                if available_groups.contains(&group_id) {
                    used_groups.insert(group_id);
                } else {
                    tab.group_id = None;
                    report.detached_tab_groups += usize::from(group_id != -1);
                }
            }
            tabs.push(tab);
        }

        report.unsupported.groups += window.groups.len() - used_groups.len();
        if tabs.is_empty() {
            report.unsupported.windows += 1;
            continue;
        }
        // Match Session::normalize on first display and on every restart.
        // Chromium already puts pins first. Keep equal source indices stable.
        tabs.sort_by_key(|tab| (!tab.pinned, tab.index));
        let active = tabs.iter().position(|tab| tab.active).unwrap_or(0);
        for (index, tab) in tabs.iter_mut().enumerate() {
            tab.index = index;
            tab.active = index == active;
        }

        let focused = window.focused && !has_focused_window;
        has_focused_window |= focused;
        report.imported.windows += 1;
        report.imported.tabs += tabs.len();
        report.imported.groups += used_groups.len();
        planned.push(Window {
            id: window.id,
            focused,
            bounds: window.bounds,
            tabs,
            groups: window
                .groups
                .iter()
                .filter(|group| used_groups.contains(&group.id))
                .map(|group| TabGroup {
                    id: group.id,
                    title: group.title.clone(),
                    color: tab_group_color(&group.color).to_owned(),
                    collapsed: group.collapsed,
                })
                .collect(),
        });
    }
    if !has_focused_window {
        if let Some(window) = planned.first_mut() {
            window.focused = true;
        }
    }
    planned
}

fn tab_group_color(name: &str) -> &str {
    // Chromium's light tab-strip palette. Astra stores tab group colors as RGB.
    // Keep explicit hex values from earlier exports and leave unknown values to the theme.
    match name {
        "grey" | "gray" => "#5F6369",
        "blue" => "#436BD7",
        "red" => "#DB1B2B",
        "yellow" => "#FFD036",
        "green" => "#188129",
        "pink" => "#C809A8",
        "purple" => "#9D39F3",
        "cyan" => "#007B83",
        "orange" => "#FF9436",
        _ => name,
    }
}

fn plan_bookmarks(
    bookmarks: &[Bookmark],
    path: &mut Vec<String>,
    seen: &mut HashSet<String>,
    folders: &mut HashSet<Vec<String>>,
    report: &mut ImportReport,
) -> Vec<Bookmark> {
    let mut planned = Vec::new();
    for bookmark in bookmarks {
        if let Some(original_url) = &bookmark.url {
            let Some(url) = import_url(original_url, false) else {
                report.unsupported.bookmarks += 1;
                continue;
            };
            if seen.insert(url.clone()) {
                planned.push(Bookmark {
                    title: bookmark.title.clone(),
                    url: Some(url),
                    children: Vec::new(),
                });
                report.imported.bookmarks += 1;
            } else {
                report.duplicates.bookmarks += 1;
            }
        } else {
            let duplicates_before = report.duplicates.bookmarks;
            let unsupported_before = report.unsupported.bookmarks;
            path.push(bookmark.title.clone());
            let children = plan_bookmarks(&bookmark.children, path, seen, folders, report);
            let folder_exists = folders.contains(path);
            let has_content = !children.is_empty();
            let keep_folder = has_content || bookmark.children.is_empty();
            if has_content || (keep_folder && !folder_exists) {
                planned.push(Bookmark {
                    title: bookmark.title.clone(),
                    url: None,
                    children,
                });
            }
            if folder_exists {
                report.duplicates.bookmark_folders += 1;
            } else if keep_folder {
                folders.insert(path.clone());
                report.imported.bookmark_folders += 1;
            } else if report.duplicates.bookmarks > duplicates_before
                && report.unsupported.bookmarks == unsupported_before
            {
                report.duplicates.bookmark_folders += 1;
            } else {
                report.unsupported.bookmark_folders += 1;
            }
            path.pop();
        }
    }
    planned
}

fn plan_history(
    history: &[HistoryEntry],
    existing: &HashSet<String>,
    report: &mut ImportReport,
) -> Vec<HistoryEntry> {
    let existing: HashSet<_> = existing
        .iter()
        .filter_map(|url| import_url(url, false))
        .collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut planned: Vec<HistoryEntry> = Vec::new();
    for entry in history {
        if !entry.last_visit_time.is_finite()
            || entry.last_visit_time < 0.0
            || entry.last_visit_time > 8.64e15
        {
            report.unsupported.history += 1;
            continue;
        }
        let Some(url) = import_url(&entry.url, false) else {
            report.unsupported.history += 1;
            continue;
        };
        if existing.contains(&url) {
            report.duplicates.history += 1;
            continue;
        }
        if let Some(&index) = seen.get(&url) {
            report.duplicates.history += 1;
            if entry.last_visit_time > planned[index].last_visit_time {
                planned[index] = HistoryEntry {
                    url,
                    ..entry.clone()
                };
            }
        } else {
            seen.insert(url.clone(), planned.len());
            planned.push(HistoryEntry {
                url,
                ..entry.clone()
            });
            report.imported.history += 1;
        }
    }
    planned
}
