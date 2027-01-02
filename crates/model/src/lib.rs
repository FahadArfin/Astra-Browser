use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Tab {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub muted: bool,
    pub keep_awake: bool,
    pub group: Option<u64>,
    pub workspace: String,
    pub scroll: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_order: Option<u64>,
    /// Tab that was foregrounded on the last exit from its workspace.
    #[serde(skip)]
    pub workspace_selected: bool,
    #[serde(skip)]
    pub loading: bool,
    #[serde(skip)]
    pub audio: bool,
    #[serde(skip)]
    pub sleeping: bool,
    #[serde(skip)]
    pub discarded: bool,
    #[serde(skip)]
    pub failed: bool,
    /// The live surface belongs to WebRust2. The URL is its launch address.
    #[serde(skip)]
    pub servo: bool,
}

impl Tab {
    pub fn servo_launch_address(&self) -> Option<String> {
        if !self.servo {
            return None;
        }
        Some(
            navigation::web_url(&self.url)
                .filter(|url| url.host_str().is_some_and(|host| host.len() <= 254))
                .map_or_else(
                    || "WebRust2 · Launch address unavailable".into(),
                    |url| {
                        format!(
                            "WebRust2 · Launch address · {}",
                            url.origin().ascii_serialization()
                        )
                    },
                ),
        )
    }

    /// An explicit unload can stop playback. Automatic reclamation keeps
    /// its stricter activity, capture, chat and memory pressure checks.
    pub fn can_unload(&self) -> bool {
        !self.pinned
            && !self.keep_awake
            && !self.failed
            && !self.loading
            && !self.discarded
            && navigation::allowed(&self.url)
    }
}
pub const AUTO_GROUP_COLOR: &str = "#5998F6";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Group {
    /// None is a group from before automatic labels were tracked.
    pub auto_name: Option<bool>,
    pub id: u64,
    pub name: String,
    pub color: String,
    pub collapsed: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Window {
    pub id: u64,
    pub tabs: Vec<Tab>,
    pub active: u64,
    pub groups: Vec<Group>,
    pub workspace: String,
    pub split: Option<u64>,
    pub streaming_pair: Option<[u64; 2]>,
    pub bounds: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_panel: Option<SidePanelSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_order: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_group: Option<ClosedGroupLocation>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SidePanelSection {
    #[default]
    History,
    Bookmarks,
    Downloads,
    ReadingList,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct ClosedGroupLocation {
    pub window: u64,
    pub pinned_position: usize,
    pub unpinned_position: usize,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Session {
    pub windows: Vec<Window>,
    pub closed: Vec<Tab>,
    pub closed_windows: Vec<Window>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved_groups: Vec<SavedGroup>,
    pub next_id: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SavedGroup {
    pub source_group: u64,
    pub name: String,
    pub color: String,
    pub active: usize,
    pub tabs: Vec<Tab>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Link {
    pub url: String,
    pub title: String,
    pub folder: String,
    pub timestamp: i64,
}

/// Stable identity of a bookmark bar item across native layout updates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum BookmarkBarKey {
    Link { folder: String, url: String },
    Folder(String),
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PageTheme {
    #[default]
    MatchBrowser,
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolbarExtension {
    pub id: [u8; 32],
    pub name: String,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum BookmarkBarMode {
    Always,
    #[default]
    Hidden,
    NewTabOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub new_tab_background: String,
    pub page_theme: PageTheme,
    pub accent: u32,
    pub vertical: bool,
    pub collapsed: bool,
    pub compact: bool,
    pub bookmark_bar: BookmarkBarMode,
    pub mica: bool,
    pub gpu_strip: bool,
    pub search: String,
    pub live_predictions: bool,
    pub offer_page_translation: bool,
    pub https_only: bool,
    pub home: String,
    pub mode: String,
    pub sleep_minutes: u32,
    pub memory_mb: u32,
    pub exclusions: Vec<String>,
    pub shortcuts: BTreeMap<String, String>,
    pub default_zoom: f64,
    pub zoom: BTreeMap<String, f64>,
    pub muted_sites: BTreeSet<String>,
    pub tracking: String,
    pub block_ads: bool,
    pub block_known_trackers: bool,
    pub tracker_exceptions: Vec<String>,
    pub tracker_site_exceptions: BTreeMap<String, BTreeSet<String>>,
    /// Exact HTTP(S) origins with compatibility mode enabled.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub compatibility_sites: BTreeSet<String>,
    /// Engine overrides for exact HTTPS hosts.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub site_engines: BTreeMap<String, settings::SiteEngine>,
    /// Exact HTTP(S) origins whose HTML fullscreen keeps the browser controls visible.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub windowed_fullscreen_sites: BTreeSet<String>,
    pub lean_streaming: bool,
    pub lightweight_x: bool,
    pub slickdeals_lite: bool,
    pub x_click_to_play: bool,
    pub compact_javascript: bool,
    pub auto_float_video: bool,
    pub auto_native_player: bool,
    /// Exact origins that keep automatic playback in the browser.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub auto_native_player_exceptions: BTreeSet<String>,
    pub tab_previews: bool,
    pub gaming_mode: bool,
    pub release_sleepers: bool,
    pub blocked_screen_share: BTreeSet<String>,
    pub blocked_hosts: Arc<[String]>,
    pub block_popups: bool,
    pub popup_exceptions: BTreeSet<String>,
    pub extensions: bool,
    /// Regular-profile package paths from approved installs, keyed by the
    /// extension ID WebView2 returned. Never store local filesystem paths.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub extension_pages: BTreeMap<String, [Option<String>; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extension_pins: Vec<String>,
    /// Current WebView2 inventory filtered to available, reviewed pins.
    #[serde(skip)]
    pub toolbar_extensions: Arc<[ToolbarExtension]>,
    pub first_run: bool,
    pub profile_label: String,
    pub home_sites: u32,
    pub restore: bool,
}
impl Settings {
    pub fn compatibility_mode(&self, url: &str) -> bool {
        if self.compatibility_sites.is_empty() {
            return false;
        }
        let origin = navigation::origin(url);
        !origin.is_empty() && self.compatibility_sites.contains(&origin)
    }

    pub fn page_zoom(&self, origin: &str) -> f64 {
        self.zoom
            .get(origin)
            .copied()
            .unwrap_or(self.default_zoom)
            .clamp(0.25, 5.0)
    }

    pub fn auto_native_player_for(&self, url: &str) -> bool {
        self.auto_native_player
            && !self.compatibility_mode(url)
            && (self.auto_native_player_exceptions.is_empty()
                || !self
                    .auto_native_player_exceptions
                    .contains(&navigation::origin(url)))
    }

    pub fn adjust_zoom(&mut self, origin: String, action: Action) {
        if origin.is_empty() {
            return;
        }
        let current = self.page_zoom(&origin);
        match action {
            Action::ZoomReset => {
                self.zoom.remove(&origin);
            }
            Action::ZoomIn => {
                self.zoom.insert(origin, (current * 1.1).min(5.));
            }
            Action::ZoomOut => {
                self.zoom.insert(origin, (current / 1.1).max(0.25));
            }
            _ => {}
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            new_tab_background: "auto".into(),
            page_theme: PageTheme::MatchBrowser,
            accent: 0x395BD9,
            vertical: false,
            collapsed: false,
            compact: false,
            bookmark_bar: BookmarkBarMode::default(),
            mica: true,
            gpu_strip: true,
            search: "Google".into(),
            live_predictions: false,
            offer_page_translation: false,
            https_only: false,
            home: String::new(),
            mode: "Balanced".into(),
            sleep_minutes: 15,
            memory_mb: 2048,
            exclusions: vec![],
            shortcuts: BTreeMap::new(),
            default_zoom: 1.0,
            zoom: BTreeMap::new(),
            muted_sites: BTreeSet::new(),
            tracking: "Balanced".into(),
            block_ads: false,
            block_known_trackers: false,
            tracker_exceptions: Vec::new(),
            tracker_site_exceptions: BTreeMap::new(),
            compatibility_sites: BTreeSet::new(),
            site_engines: BTreeMap::new(),
            windowed_fullscreen_sites: BTreeSet::new(),
            lean_streaming: false,
            lightweight_x: false,
            slickdeals_lite: true,
            x_click_to_play: false,
            compact_javascript: false,
            auto_float_video: false,
            auto_native_player: false,
            auto_native_player_exceptions: BTreeSet::new(),
            tab_previews: true,
            gaming_mode: false,
            release_sleepers: false,
            blocked_screen_share: BTreeSet::new(),
            blocked_hosts: Arc::default(),
            block_popups: true,
            popup_exceptions: BTreeSet::new(),
            extensions: false,
            extension_pages: BTreeMap::new(),
            extension_pins: Vec::new(),
            toolbar_extensions: Arc::default(),
            first_run: true,
            profile_label: String::new(),
            home_sites: (1 << 11) - 1,
            restore: true,
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct State {
    pub session: Session,
    pub settings: Settings,
    pub bookmarks: Vec<Link>,
    pub history: Vec<Link>,
    pub inventory: Vec<String>,
    pub bookmark_folders: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bookmark_bar_order: Vec<BookmarkBarKey>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Action {
    NewTab,
    CloseTab,
    Reopen,
    NextTab,
    PrevTab,
    FocusAddress,
    FocusControls,
    FocusControlsBack,
    Translate,
    TranslatePage,
    TogglePageTranslationOffers,
    NewWindow,
    PrivateWindow,
    CloseWindow,
    Find,
    FindNext,
    FindPrevious,
    History,
    SidePanel,
    Downloads,
    Bookmark,
    Bookmarks,
    ToggleBookmarkBar,
    SetBookmarkBar(BookmarkBarMode),
    BookmarkBarItem(usize),
    BookmarkBarOverflow,
    BookmarkBarMenu,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ImageZoomIn,
    ImageZoomOut,
    ImageZoomReset,
    PageAppearance,
    PlaybackStats,
    PlayPause,
    Play,
    Pause,
    SeekForward,
    SeekBack,
    Reload,
    HardReload,
    Stop,
    Fullscreen,
    DevTools,
    TaskManager,
    GamingMode,
    LightweightPlayer,
    WebRust2,
    LeanStreaming,
    CompactJavascript,
    FreeMemory,
    GpuMemory,
    Back,
    Forward,
    Home,
    Print,
    PrintSystemDialog,
    PrintToPdf,
    Streaming,
    SignIn,
    Float,
    SavePage,
    InstallSiteApp,
    CopyClean,
    ShareQr,
    PasteGo,
    Reddit(RedditCommand),
    SiteInfo,
    Settings,
    Menu,
    SearchTabs,
    Vertical,
    CollapseSidebar,
    Compact,
    Import,
    EncryptedSync,
    Extensions,
    PinnedExtension([u8; 32]),
    OpenExtensionAction,
    OpenPasswordManagerExtension,
    PasswordManagers,
    AddressAutofill,
    ClearData,
    Split,
    Pin,
    Mute,
    MuteSite,
    Duplicate,
    CloseRight,
    CloseOthers,
    KeepAwake,
    Sleep,
    Wake,
    Detach,
    Group,
    Ungroup,
    BookmarkGroup,
    Workspace,
    ReopenWindow,
    Organize,
    Duplicates,
    Media,
    Pip,
    Reader,
    Screenshot,
    Exit,
    Escape,
    SelectIndex(usize),
    Select(u64),
    Close(u64),
    TabMenu(u64),
    PreviewTab,
    ToggleGroup(u64),
    Navigate,
    Profiles,
    External,
    Quick(usize),
    Topmost,
    ToggleTheme,
    MoveLeft,
    MoveRight,
    Help,
    About,
    WebRust2Mse,
    WebRust2Gecko,
    UnloadTab,
    WebRust2MseSandboxed,
    MoveVideoToServo,
    NewGroup,
    AddToGroup(u64),
    EditGroup(u64),
    NativePlayer,
    ToggleAutoNativeSite,
    RecentlyClosed,
    SavedGroups,
}

/// A local native tab. This must never be passed to a web controller or
/// accepted as a destination by the network navigation allowlist.
pub const SETTINGS_URL: &str = "astra://settings";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RedditCommand {
    Classic,
    Modern,
    Community,
    NewComments,
    TopComments,
    NewPosts,
    TopPosts,
    TopPostsThisWeek,
    BestComments,
    AllComments,
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn existing_profiles_keep_default_js_until_explicit_opt_in() {
        let mut settings: Settings = serde_json::from_str(r#"{"lean_streaming":true}"#).unwrap();
        assert!(settings.lean_streaming && !settings.compact_javascript);
        assert!(!settings.auto_native_player && !settings.lightweight_x);
        settings.lightweight_x = true;
        settings.auto_native_player = true;
        settings.compact_javascript = true;
        let saved = serde_json::to_vec(&settings).unwrap();
        let restored: Settings = serde_json::from_slice(&saved).unwrap();
        assert_eq!(settings, restored);
    }
}

mod chat;
pub mod lifecycle;
pub mod navigation;
pub mod player;
pub mod settings;
pub mod shortcuts;
pub mod tabs;
pub mod youtube;
