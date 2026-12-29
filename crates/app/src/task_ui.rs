use crate::extension_ui::{self, ExtensionFrameRole, TaskInventoryAction, TaskLookup};
use crate::metrics::{
    self,
    attribution::{frame_id, Sampler, Usage},
    interface_traffic::{Reading as LinkReading, Sampler as LinkSampler},
    GpuMemory, Row,
};
use engine::video_info::PlaybackWatch;
use model::{Action, State};
use std::{
    cell::{Cell, RefCell},
    cmp::{Ordering, Reverse},
    collections::HashMap,
    fmt::Write as _,
    mem::size_of,
    ptr::null_mut,
    time::Instant,
};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Environment, ICoreWebView2_8,
};
use windows::core::{Interface, BOOL};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{
            CreateFontIndirectW, DeleteObject, DrawTextW, GetDC, GetMonitorInfoW, GetStockObject,
            InvalidateRect, MonitorFromWindow, ReleaseDC, SelectObject, DEFAULT_GUI_FONT,
            DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HFONT, LOGFONTW,
            MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            SystemServices::SS_NOPREFIX,
            Threading::{GetCurrentProcess, GetProcessMitigationPolicy, ProcessChildProcessPolicy},
        },
        UI::{
            Controls::*,
            HiDpi::{
                GetDpiForWindow, SetDialogDpiChangeBehavior, SystemParametersInfoForDpi,
                DDC_DISABLE_ALL,
            },
            Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus},
            WindowsAndMessaging::*,
        },
    },
};

mod overview;
mod resource_investigation;
mod tab_network;
mod table;

const REFRESH_TIMER: usize = 1;
const REFRESH_MS: u32 = 2_000;
const INSPECT: u16 = 101;
const FIND_RENDERER: u16 = 111;
const INVESTIGATE_RESOURCES: u16 = 114;
const EXTENSIONS: u16 = 115;
const TAB_NETWORK: u16 = 116;
const METRICS_NOTE: &str = "Process samples refresh every 2 seconds. Memory is in MiB. A dash means unavailable.\nRenderer RAM is the mapped processes' working set. Shared renderers have no per-tab total.\nGPU counters cover whole processes. GPU memory marked ≥ is a lower bound.\nExtension frame labels describe the last Extensions snapshot.";
const TAB_NOTE: &str = "State at opening · Last activity from shown views, navigation and playback";

const TAB_ACTIONS: [(u16, &str, i32, Action); 8] = [
    (102, "&Suspend", 88, Action::Sleep),
    (103, "&Wake", 72, Action::Wake),
    (104, "&Reload", 80, Action::Reload),
    (105, "&Keep awake", 120, Action::KeepAwake),
    (106, "Close &tab", 92, Action::CloseTab),
    (109, "Play&back details", 128, Action::PlaybackStats),
    (110, "De&vTools", 88, Action::DevTools),
    (117, "&Unload", 78, Action::UnloadTab),
];

const PROCESS_COLUMNS: [(&str, i32); 11] = [
    ("Process", 183),
    ("PID", 62),
    ("CPU %", 76),
    ("Working set", 108),
    ("Private WS", 109),
    ("Private commit", 120),
    ("Dedicated GPU", 126),
    ("Shared GPU", 111),
    ("TCP", 64),
    ("Video decode %", 125),
    ("Combined codec %", 136),
];
const PROCESS_WORKING_SET_COLUMN: usize = 3;
const PROCESS_VIDEO_DECODE_COLUMN: usize = 9;
const PROCESS_VIDEO_CODEC_COLUMN: usize = 10;
const TAB_COLUMNS: [(&str, i32); 9] = [
    ("Tab", 192),
    ("Activity", 215),
    ("Playback", 159),
    ("Last activity", 100),
    ("Sleeping", 100),
    ("Window", 66),
    ("Renderer PID(s)", 115),
    ("Renderer RAM", 117),
    ("Address", 235),
];
const TAB_PLAYBACK_COLUMN: usize = 2;
const TAB_LAST_ACTIVITY_COLUMN: usize = 3;
const TAB_RENDERER_PID_COLUMN: usize = 6;
const TAB_RENDERER_RAM_COLUMN: usize = 7;
type ProcessCells = [String; PROCESS_COLUMNS.len()];

#[derive(Clone, Copy)]
pub enum TabActivity {
    Foreground,
    Background,
    ActiveBackground,
    Idle,
    LowMemory,
    Suspended,
    Restoring,
    StartPage,
    Unloaded,
}

impl TabActivity {
    fn label(self, loading: bool) -> &'static str {
        let (label, loading_label) = match self {
            Self::Foreground => ("Foreground", "Foreground · Loading"),
            Self::Background => ("Background", "Background · Loading"),
            Self::ActiveBackground => ("Active background", "Active background · Loading"),
            Self::Idle => ("Idle", "Idle · Loading"),
            Self::LowMemory => ("Low memory", "Low memory · Loading"),
            Self::Suspended => ("Suspended", "Suspended · Loading"),
            Self::Restoring => ("Restoring", "Restoring · Loading"),
            Self::StartPage => ("Native start page", "Native start page · Loading"),
            Self::Unloaded => ("Unloaded", "Unloaded · Loading"),
        };
        if loading {
            loading_label
        } else {
            label
        }
    }
}

pub struct TabStatus<'a> {
    pub activity: TabActivity,
    pub hidden: bool,
    pub view: Option<&'a engine::View>,
}

struct TabRow<'a> {
    id: u64,
    title: &'a str,
    state: &'static str,
    hidden: bool,
    activity_clock: Option<engine::ActivityClock>,
    last_activity_at: Option<Instant>,
    displayed_activity_seconds: Option<u64>,
    audio_source: Option<ICoreWebView2_8>,
    playback: Option<Playback>,
    window: u64,
    url: &'a str,
    frame: Option<u32>,
    usage: Usage,
    can_suspend: bool,
    can_wake: bool,
    can_inspect: bool,
    keep_awake: bool,
}

impl TabRow<'_> {
    fn inspectable_view(&self) -> Option<ICoreWebView2> {
        if !self.can_inspect {
            return None;
        }
        self.audio_source.as_ref()?.cast().ok()
    }

    fn last_activity(&self) -> Option<LastActivity> {
        if self.playback.is_some_and(Playback::active) {
            Some(LastActivity::Playing)
        } else {
            self.last_activity_at
                .map(|at| LastActivity::Observed(Reverse(at)))
        }
    }

    fn watch_playback(&self) -> Option<PlaybackWatch> {
        PlaybackWatch::start(&self.inspectable_view()?)
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum LastActivity {
    Playing,
    Observed(Reverse<Instant>),
}

impl LastActivity {
    fn display_seconds(self, now: Instant) -> u64 {
        let Self::Observed(Reverse(at)) = self else {
            return 0;
        };
        let seconds = now.saturating_duration_since(at).as_secs();
        let unit = match seconds {
            0..=59 => 1,
            60..=3_599 => 60,
            3_600..=86_399 => 3_600,
            _ => 86_400,
        };
        seconds / unit * unit
    }
}

fn activity_age_label(seconds: Option<u64>) -> String {
    match seconds {
        None => "—".into(),
        Some(0) => "Now".into(),
        Some(seconds @ 1..=59) => format!("{seconds} s"),
        Some(seconds @ 60..=3_599) => format!("{} min", seconds / 60),
        Some(seconds @ 3_600..=86_399) => format!("{} h", seconds / 3_600),
        Some(seconds) => format!("{} d", seconds / 86_400),
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Playback {
    Checking,
    Unknown,
    NoAudio,
    Inactive,
    TabMuted,
    Playing,
    PlayingQuietly,
    PlayingMuted,
    AudioPlaying,
}

impl Playback {
    fn sample(audio: Option<bool>, muted: Option<bool>, player: bool) -> Option<Self> {
        match (audio, muted, player) {
            (Some(true), Some(true), _) | (_, Some(true), true) => Some(Self::PlayingMuted),
            (Some(true), _, _) => Some(Self::AudioPlaying),
            (Some(false), _, true) => Some(Self::PlayingQuietly),
            (_, _, true) => Some(Self::Playing),
            (_, Some(true), _) => Some(Self::TabMuted),
            (Some(false), _, _) => Some(Self::NoAudio),
            _ => None,
        }
    }

    fn active(self) -> bool {
        matches!(
            self,
            Self::Playing | Self::PlayingQuietly | Self::PlayingMuted | Self::AudioPlaying
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking playback…",
            Self::Unknown => "Playback unknown",
            Self::NoAudio => "No audio detected",
            Self::Inactive => "No active playback",
            Self::TabMuted => "Tab muted",
            Self::Playing => "Playing",
            Self::PlayingQuietly => "Playing · quiet",
            Self::PlayingMuted => "Playing · tab muted",
            Self::AudioPlaying => "Audio playing",
        }
    }
}

#[derive(Default)]
struct PlaybackObservation {
    watch: Option<PlaybackWatch>,
    attempts: u8,
    had_native_audio: bool,
}

impl PlaybackObservation {
    fn refresh(&mut self, tab: &TabRow<'_>, native_audio: bool) -> Option<Playback> {
        if !tab.can_inspect {
            return None;
        }
        // Native audio already determines the row's label. Keep an existing
        // watcher across a single audible sample to avoid replaying it on blips.
        let had_native_audio = std::mem::replace(&mut self.had_native_audio, native_audio);
        if native_audio {
            if had_native_audio {
                self.watch = None;
            }
            self.attempts = 0;
            return None;
        }
        if self.watch.as_ref().is_some_and(PlaybackWatch::failed) {
            self.watch = None;
        }
        // Reuse an existing watcher after an audio gap. Require a second
        // reading without native audio before starting a new one.
        if had_native_audio && self.watch.is_none() {
            return Some(Playback::Checking);
        }
        if self.watch.is_none() && self.attempts < 3 {
            self.attempts += 1;
            self.watch = tab.watch_playback();
        }
        let Some(watch) = self.watch.as_ref() else {
            return Some(if self.attempts < 3 {
                Playback::Checking
            } else {
                Playback::Unknown
            });
        };
        Some(match watch.playing() {
            Some(true) => Playback::Playing,
            Some(false) => Playback::Inactive,
            None if watch.loading() => Playback::Checking,
            None => Playback::Unknown,
        })
    }
}

#[derive(Clone, Copy)]
struct ColumnSort {
    index: usize,
    descending: bool,
}

impl ColumnSort {
    fn clicked(previous: Option<Self>, index: usize, descending: bool) -> Self {
        Self {
            index,
            descending: previous
                .filter(|sort| sort.index == index)
                .map_or(descending, |sort| !sort.descending),
        }
    }
}

#[derive(Default)]
struct Controls {
    process_label: HWND,
    processes: HWND,
    inspect: HWND,
    investigate: HWND,
    extensions: HWND,
    metrics_note: HWND,
    network_note: HWND,
    trend_note: HWND,
    tab_label: HWND,
    tab_note: HWND,
    find_renderer: HWND,
    tab_network: HWND,
    tabs: HWND,
    actions: [HWND; TAB_ACTIONS.len()],
    close: HWND,
}

struct Manager<'a> {
    owner: HWND,
    active_tab: u64,
    trend: Option<String>,
    env: Option<ICoreWebView2Environment>,
    extension_core: Option<ICoreWebView2>,
    extension_lookup: Option<ExtensionLookup>,
    extension_inventory_open: bool,
    extension_roles: ExtensionRoles,
    extension_names: HashMap<u32, String>,
    passive_inventory: bool,
    tabs: Vec<TabRow<'a>>,
    playback_watches: [Option<(u64, PlaybackObservation)>; 3],
    extra_playback_tab: Option<u64>,
    processes: Vec<Row>,
    displayed_processes: Option<Vec<ProcessCells>>,
    displayed_network_note: String,
    allow_sleep_label: Cell<bool>,
    process_sampler: metrics::ProcessSampler,
    link_sampler: LinkSampler,
    process_sample: u64,
    renderer_sampler: Sampler,
    controls: Controls,
    panel: overview::Panel,
    player_tabs: HashMap<usize, u64>,
    process_sort: ColumnSort,
    tab_sort: Option<ColumnSort>,
    fonts: [HFONT; 3],
    dpi: u32,
    outcome: Option<(u64, Action)>,
}

struct ExtensionLookup {
    inventory: TaskLookup,
    process_births: HashMap<u32, u64>,
}

type ExtensionRoles = HashMap<u32, (u64, ExtensionFrameRole)>;

struct ExtensionSnapshot {
    inventory: Result<extension_ui::TaskInventory, String>,
    samples: HashMap<u32, ExtensionProcessSample>,
    unmatched: Vec<u32>,
}

pub(crate) struct ExtensionProcessSample {
    started_at: u64,
    cpu: Option<f64>,
    working: Option<u64>,
    pub(crate) private: Option<u64>,
    pub(crate) commit: Option<u64>,
    dedicated: Option<GpuMemory>,
    shared: Option<GpuMemory>,
}

impl ExtensionProcessSample {
    pub(crate) fn detail(&self, pid: u32) -> String {
        let cpu = self
            .cpu
            .map_or_else(|| "—".into(), |value| format!("{value:.1}"));
        let [working, private, commit] =
            [self.working, self.private, self.commit].map(memory_label);
        let dedicated = gpu_memory_label(self.dedicated);
        let shared = gpu_memory_label(self.shared);
        format!(
            "PID {pid} · CPU {cpu} (% of system)\n\
             Working set {working} MiB · Private working set {private} MiB · Private commit {commit} MiB\n\
             Dedicated GPU {dedicated} MiB · Shared GPU {shared} MiB"
        )
    }
}

impl Drop for Manager<'_> {
    fn drop(&mut self) {
        unsafe { delete_fonts(self.fonts) };
    }
}

#[repr(C, align(4))]
struct EmptyDialog {
    template: DLGTEMPLATE,
    menu: u16,
    class: u16,
    title: u16,
}

pub fn show(
    hwnd: HWND,
    active_tab: u64,
    env: Option<&ICoreWebView2Environment>,
    state: &State,
    details: &HashMap<u64, TabStatus<'_>>,
    trend: Option<String>,
    player_tabs: HashMap<usize, u64>,
) -> Option<(u64, Action)> {
    let tab_count = state
        .session
        .windows
        .iter()
        .map(|window| window.tabs.len())
        .sum();
    let mut tabs = Vec::with_capacity(tab_count);
    let now = Instant::now();
    for window in &state.session.windows {
        for tab in &window.tabs {
            let visible = window.active == tab.id || window.split == Some(tab.id);
            let fallback = if visible {
                TabActivity::Foreground
            } else if tab.sleeping {
                TabActivity::Suspended
            } else {
                TabActivity::Background
            };
            let detail = details.get(&tab.id);
            let activity = detail.map_or(fallback, |status| status.activity);
            let unloaded = matches!(activity, TabActivity::Unloaded);
            let hidden = detail.is_some_and(|status| status.hidden);
            let view = detail.and_then(|status| status.view);
            let activity_clock = view.map(engine::View::activity_clock);
            let last_activity_at = activity_clock
                .as_ref()
                .and_then(engine::ActivityClock::last_observed);
            tabs.push(TabRow {
                id: tab.id,
                title: if tab.url.is_empty() {
                    "New tab"
                } else if tab.title.is_empty() {
                    "Untitled tab"
                } else {
                    &tab.title
                },
                state: activity.label(tab.loading),
                hidden,
                activity_clock,
                last_activity_at,
                displayed_activity_seconds: last_activity_at
                    .map(|at| LastActivity::Observed(Reverse(at)).display_seconds(now)),
                audio_source: view.and_then(|view| view.core.cast().ok()),
                playback: None,
                window: window.id,
                url: &tab.url,
                frame: view.and_then(|view| frame_id(&view.core)),
                usage: Usage::default(),
                can_suspend: !visible
                    && view.is_some()
                    && !tab.sleeping
                    && !tab.loading
                    && !tab.audio
                    && !tab.pinned
                    && !tab.keep_awake
                    && !tab.failed
                    && !model::lifecycle::excluded(&tab.url, &state.settings.exclusions),
                can_wake: tab.sleeping || unloaded,
                can_inspect: view.is_some()
                    && !tab.sleeping
                    && model::navigation::allowed(&tab.url),
                keep_awake: tab.keep_awake,
            });
        }
    }

    let manager = RefCell::new(Manager {
        owner: hwnd,
        active_tab,
        trend,
        env: env.cloned(),
        extension_core: details
            .get(&active_tab)
            .and_then(|tab| tab.view)
            .or_else(|| details.values().find_map(|tab| tab.view))
            .map(|view| view.core.clone()),
        extension_lookup: None,
        extension_inventory_open: false,
        extension_roles: ExtensionRoles::new(),
        extension_names: HashMap::new(),
        passive_inventory: false,
        tabs,
        playback_watches: Default::default(),
        extra_playback_tab: None,
        processes: Vec::new(),
        displayed_processes: None,
        displayed_network_note: String::new(),
        allow_sleep_label: Cell::new(false),
        process_sampler: metrics::ProcessSampler::new(),
        link_sampler: LinkSampler::default(),
        process_sample: 0,
        renderer_sampler: Sampler::default(),
        controls: Controls::default(),
        panel: Default::default(),
        player_tabs,
        process_sort: ColumnSort {
            index: 4,
            descending: true,
        },
        tab_sort: None,
        fonts: [null_mut(); 3],
        dpi: 96,
        outcome: None,
    });
    let template = EmptyDialog {
        template: DLGTEMPLATE {
            style: WS_POPUP
                | WS_CAPTION
                | WS_SYSMENU
                | WS_THICKFRAME
                | WS_CLIPCHILDREN
                | DS_MODALFRAME as u32,
            dwExtendedStyle: 0,
            cdit: 0,
            x: 0,
            y: 0,
            cx: 300,
            cy: 200,
        },
        menu: 0,
        class: 0,
        title: 0,
    };
    unsafe {
        if InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        }) == 0
            || DialogBoxIndirectParamW(
                GetModuleHandleW(std::ptr::null()),
                &template.template,
                hwnd,
                Some(dialog_proc),
                &manager as *const RefCell<Manager<'_>> as LPARAM,
            ) == -1
        {
            ui::dialog::info(
                hwnd,
                "Browser Task Manager",
                "The Task Manager window could not be opened.",
            );
        }
    }
    manager.into_inner().outcome
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam);
    }
    if message == WM_NOTIFY && lparam != 0 {
        if let Some(result) = table::draw_list(lparam) {
            SetWindowLongPtrW(dialog, DWLP_MSGRESULT as i32, result);
            return 1;
        }
    }
    // The synchronous modal call keeps the RefCell and its borrowed tab text
    // alive. Control messages and COM can reenter during a mutable refresh.
    let state = GetWindowLongPtrW(dialog, GWLP_USERDATA) as *const RefCell<Manager<'_>>;
    let Some(state) = state.as_ref() else {
        return 0;
    };
    let Ok(mut manager) = state.try_borrow_mut() else {
        return 0;
    };

    match message {
        WM_INITDIALOG => {
            if manager.initialize(dialog) {
                SetFocus(manager.panel.list);
            } else {
                EndDialog(dialog, -1);
            }
            return 0;
        }
        WM_SIZE => manager.layout(dialog),
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam as *mut MINMAXINFO);
            let work = work_area(dialog);
            info.ptMinTrackSize.x = scale(640, manager.dpi).min(work.right - work.left);
            info.ptMinTrackSize.y = scale(480, manager.dpi).min(work.bottom - work.top);
            return 1;
        }
        WM_DPICHANGED => {
            manager.change_dpi(dialog, (wparam & 0xffff) as u32, &*(lparam as *const RECT));
            return 1;
        }
        WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
            table::refresh(manager.controls.processes);
            table::refresh(manager.controls.tabs);
            table::refresh(manager.panel.list);
            return 0;
        }
        WM_TIMER if wparam == REFRESH_TIMER => {
            if manager.extension_inventory_open {
                return 1;
            }
            manager.refresh_processes(true);
            if IsWindowEnabled(dialog) != 0 {
                manager.refresh_playback();
                if let Some(ExtensionSnapshot {
                    inventory,
                    samples,
                    unmatched,
                }) = manager.take_extension_lookup()
                {
                    manager.refresh_panel();
                    if std::mem::take(&mut manager.passive_inventory) {
                        return 1;
                    }
                    manager.extension_inventory_open = true;
                    // The inventory owns its snapshot. Release live observation work
                    // while the Task Manager lists are behind the modal dialog.
                    manager.renderer_sampler = Sampler::default();
                    manager.playback_watches = Default::default();
                    drop(manager);
                    let action =
                        extension_ui::show_task_inventory(dialog, inventory, &unmatched, |pid| {
                            samples.get(&pid)
                        });
                    if IsWindow(dialog) == 0 {
                        return 0;
                    }
                    let Ok(mut manager) = state.try_borrow_mut() else {
                        return 0;
                    };
                    manager.extension_inventory_open = false;
                    manager.refresh_processes(true);
                    if let Some(action) = action {
                        match action {
                            TaskInventoryAction::Refresh => {
                                manager.start_extension_lookup();
                            }
                            TaskInventoryAction::FindProcess(pid) => {
                                let index = samples.get(&pid).and_then(|sample| {
                                    manager.processes.iter().position(|row| {
                                        row.pid == pid && row.started_at == Some(sample.started_at)
                                    })
                                });
                                if let Some(index) = index {
                                    manager.focus_process(index);
                                } else {
                                    drop(manager);
                                    ui::dialog::info(
                                        dialog,
                                        "Extension renderer",
                                        "The renderer is no longer in the current process sample. Open Extensions to capture an updated snapshot.",
                                    );
                                }
                            }
                        }
                    }
                }
            } else {
                // No playback rows can be used while a modal child owns input.
                // Drop the Media subscriptions and restart on the next live refresh.
                manager.playback_watches = Default::default();
            }
        }
        WM_NOTIFY => {
            let notification = &*(lparam as *const NMHDR);
            if notification.code == LVN_COLUMNCLICK {
                let column = (*(lparam as *const NMLISTVIEW)).iSubItem as usize;
                if notification.hwndFrom == manager.panel.list {
                    manager.sort_panel(column);
                } else if notification.hwndFrom == manager.controls.processes
                    && column < PROCESS_COLUMNS.len()
                {
                    manager.process_sort =
                        ColumnSort::clicked(Some(manager.process_sort), column, column >= 2);
                    manager.refresh_processes(false);
                } else if notification.hwndFrom == manager.controls.tabs
                    && column < TAB_COLUMNS.len()
                {
                    manager.tab_sort = Some(ColumnSort::clicked(
                        manager.tab_sort,
                        column,
                        matches!(
                            column,
                            TAB_PLAYBACK_COLUMN
                                | TAB_LAST_ACTIVITY_COLUMN
                                | TAB_RENDERER_RAM_COLUMN
                        ),
                    ));
                    manager.sort_tabs(true);
                }
            } else if notification.code == LVN_ITEMCHANGED {
                manager.panel.enable_close();
                manager.update_buttons();
            } else if notification.hwndFrom == manager.controls.processes
                && notification.code == NM_DBLCLK
            {
                let summary = manager.process_summary();
                drop(manager);
                inspect_process(dialog, summary);
            }
        }
        WM_COMMAND if wparam as u16 == overview::SEARCH && (wparam >> 16) as u32 == EN_CHANGE => {
            manager.refresh_panel()
        }
        WM_COMMAND if (wparam >> 16) as u16 == BN_CLICKED as u16 => {
            let command = wparam as u16;
            if (overview::FIRST..=overview::DETAILS).contains(&command) {
                manager.switch_panel(dialog, (command - overview::FIRST) as usize);
            } else if command == overview::END_TAB {
                if let Some(id) = manager.panel.selected_tab() {
                    manager.outcome = Some((id, Action::CloseTab));
                    EndDialog(dialog, 1);
                }
            } else if command == IDCANCEL as u16 {
                EndDialog(dialog, 0);
            } else if command == INSPECT {
                let summary = manager.process_summary();
                drop(manager);
                inspect_process(dialog, summary);
            } else if command == FIND_RENDERER {
                manager.find_renderer();
            } else if command == TAB_NETWORK {
                let view = manager.selected_tab().and_then(TabRow::inspectable_view);
                if let Some(view) = view {
                    manager.playback_watches = Default::default();
                    drop(manager);
                    tab_network::show(dialog, &view);
                }
            } else if command == EXTENSIONS {
                manager.passive_inventory = false;
                if !manager.start_extension_lookup() {
                    drop(manager);
                    ui::dialog::info(
                        dialog,
                        "Task Manager · Profile extensions",
                        "Open a webpage in this Astra profile to load WebView2 before requesting extension details.",
                    );
                }
            } else if command == INVESTIGATE_RESOURCES {
                let investigation = manager.resource_investigation();
                drop(manager);
                resource_investigation::show(dialog, state, investigation);
            } else if let Some((tab, action)) = manager.action(command) {
                let id = tab.id;
                if action == Action::CloseTab {
                    let prompt = format!("Close “{}”?", tab.title);
                    drop(manager);
                    if ui::dialog::confirm(dialog, "Close tab", &prompt) {
                        state.borrow_mut().outcome = Some((id, action));
                        EndDialog(dialog, 1);
                    }
                } else {
                    manager.outcome = Some((id, action));
                    EndDialog(dialog, 1);
                }
            }
        }
        WM_CLOSE => {
            EndDialog(dialog, 0);
        }
        _ => return 0,
    }
    1
}

impl Manager<'_> {
    unsafe fn initialize(&mut self, dialog: HWND) -> bool {
        SetWindowTextW(dialog, w!("Browser Task Manager"));
        SetDialogDpiChangeBehavior(dialog, DDC_DISABLE_ALL, DDC_DISABLE_ALL);
        self.dpi = GetDpiForWindow(self.owner);
        if self.dpi == 0 {
            self.dpi = 96;
        }
        let work = work_area(self.owner);
        let width = scale(1224, self.dpi).min(work.right - work.left);
        let height = scale(736, self.dpi).min(work.bottom - work.top);
        SetWindowPos(
            dialog,
            null_mut(),
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );

        self.controls.process_label = label(dialog, "Processes");
        self.controls.processes = list(dialog, 107);
        self.controls.inspect = button(dialog, INSPECT, "&Inspect process");
        self.controls.investigate = button(dialog, INVESTIGATE_RESOURCES, "Investi&gate resources");
        self.controls.extensions = button(dialog, EXTENSIONS, "E&xtensions");
        self.controls.metrics_note = label(dialog, METRICS_NOTE);
        self.controls.network_note = label(dialog, "");
        self.controls.trend_note = label(dialog, self.trend.as_deref().unwrap_or(""));
        self.controls.tab_label = label(dialog, "Tabs");
        self.controls.tab_note = label(dialog, TAB_NOTE);
        self.controls.find_renderer = button(dialog, FIND_RENDERER, "Find re&nderer");
        self.controls.tab_network = button(dialog, TAB_NETWORK, "Tab n&etwork");
        self.controls.tabs = list(dialog, 108);
        for (control, &(id, title, _, _)) in self.controls.actions.iter_mut().zip(&TAB_ACTIONS) {
            *control = button(dialog, id, title);
        }
        self.controls.close = button(dialog, IDCANCEL as u16, "Close");
        self.panel.create(dialog);
        if self
            .controls
            .all()
            .chain(self.panel.handles())
            .any(|control| control.is_null())
        {
            return false;
        }

        self.set_fonts();
        ui::controls::install(dialog);
        for list in [self.controls.processes, self.controls.tabs, self.panel.list] {
            table::install(list, self.dpi);
        }
        add_columns(
            self.controls.processes,
            &PROCESS_COLUMNS,
            self.dpi,
            |index| index > 0,
        );
        update_sort_arrow(
            self.controls.processes,
            PROCESS_COLUMNS.len(),
            self.process_sort,
        );
        add_columns(self.controls.tabs, &TAB_COLUMNS, self.dpi, |index| {
            matches!(index, TAB_LAST_ACTIVITY_COLUMN | TAB_RENDERER_RAM_COLUMN)
        });
        self.panel.setup(self.dpi);
        self.render_tabs(true);
        self.switch_panel(dialog, 2);
        if let Some(index) = self.tabs.iter().position(|t| t.id == self.active_tab) {
            select_row(self.controls.tabs, Some(index));
            SendMessageW(self.controls.tabs, LVM_ENSUREVISIBLE, index, 0);
        }
        self.refresh_processes(true);
        self.refresh_playback();
        self.passive_inventory = self.start_extension_lookup();
        SetTimer(dialog, REFRESH_TIMER, REFRESH_MS, None);
        true
    }

    unsafe fn change_dpi(&mut self, dialog: HWND, dpi: u32, bounds: &RECT) {
        for list in [self.controls.processes, self.controls.tabs, self.panel.list] {
            let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
            let count = SendMessageW(header, HDM_GETITEMCOUNT, 0, 0);
            for index in 0..count as usize {
                let width = SendMessageW(list, LVM_GETCOLUMNWIDTH, index, 0);
                SendMessageW(
                    list,
                    LVM_SETCOLUMNWIDTH,
                    index,
                    (width * dpi as isize + self.dpi as isize / 2) / self.dpi as isize,
                );
            }
        }
        self.dpi = dpi;
        self.set_fonts();
        for list in [self.controls.processes, self.controls.tabs, self.panel.list] {
            table::set_row_height(list, dpi);
        }
        SetWindowPos(
            dialog,
            null_mut(),
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        self.layout(dialog);
    }

    unsafe fn set_fonts(&mut self) {
        let metrics_size = size_of::<NONCLIENTMETRICSW>() as u32;
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: metrics_size,
            ..Default::default()
        };
        let mut base = LOGFONTW::default();
        if SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            metrics_size,
            (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
            0,
            self.dpi,
        ) != 0
        {
            base = metrics.lfMessageFont;
        }
        let fonts =
            [(14, FW_NORMAL), (18, FW_SEMIBOLD), (13, FW_NORMAL)].map(|(height, weight)| {
                let mut font = base;
                font.lfHeight = -scale(height, self.dpi);
                font.lfWidth = 0;
                font.lfWeight = weight as i32;
                CreateFontIndirectW(&font)
            });
        let [body, heading, hint] = fonts.map(|font| {
            if font.is_null() {
                GetStockObject(DEFAULT_GUI_FONT)
            } else {
                font
            }
        });
        for handle in self.controls.all().chain(self.panel.handles()) {
            let font = if [self.controls.process_label, self.controls.tab_label].contains(&handle) {
                heading
            } else if [
                self.controls.trend_note,
                self.controls.metrics_note,
                self.controls.network_note,
                self.controls.tab_note,
            ]
            .contains(&handle)
            {
                hint
            } else {
                body
            };
            SendMessageW(handle, WM_SETFONT, font as WPARAM, 0);
        }
        delete_fonts(std::mem::replace(&mut self.fonts, fonts));
    }

    unsafe fn layout(&self, dialog: HWND) {
        if self.panel.list.is_null() || self.layout_panel(dialog) {
            return;
        }
        let mut rect = RECT::default();
        GetClientRect(dialog, &mut rect);
        let px = |value| scale(value, self.dpi);
        let margin = px(16);
        let width = (rect.right - 2 * margin).max(0);
        let right = margin + width;
        let gap = px(8);
        let button_height = px(32);
        let button_step = button_height + gap;
        let place = |control, x, y, w: i32, h: i32| {
            MoveWindow(control, x, y, w.max(0), h.max(0), 1);
        };
        let process_commands = [
            (self.controls.investigate, 160),
            (self.controls.inspect, 136),
            (self.controls.extensions, 108),
        ];
        let tab_commands = [
            (self.controls.tab_network, 120),
            (self.controls.find_renderer, 136),
        ];
        let measure_commands =
            |buttons: &[(HWND, i32)]| buttons.iter().map(|&(_, w)| px(w) + gap).sum::<i32>();
        let section = |label, y, buttons: &[(HWND, i32)]| {
            let button_width = measure_commands(buttons);
            let inline = width >= button_width + px(100);
            let title_width = if inline { width - button_width } else { width };
            place(label, margin, y + px(5), title_width, px(24));
            let mut command_x = if inline {
                right - button_width + gap
            } else {
                margin
            };
            let mut command_y = if inline { y } else { y + button_step };
            for &(button, dip_width) in buttons {
                let button_width = px(dip_width).min(width);
                if command_x > margin && command_x + button_width > right {
                    command_x = margin;
                    command_y += button_step;
                }
                place(button, command_x, command_y, button_width, button_height);
                command_x += button_width + gap;
            }
            command_y + button_height
        };

        let mut action_positions = [(0, 0); TAB_ACTIONS.len()];
        let mut x = margin;
        let mut row = 0;
        for (position, &(_, _, action_width, _)) in action_positions.iter_mut().zip(&TAB_ACTIONS) {
            if x > margin && x + px(action_width) > right {
                x = margin;
                row += 1;
            }
            *position = (x, row);
            x += px(action_width) + gap;
        }
        let close_x = (right - px(80)).max(margin);
        let close_row = row + i32::from(x > close_x);
        let footer_top = rect.bottom - margin - button_height - close_row * button_step;
        let process_header_end = section(self.controls.process_label, px(56), &process_commands);

        let dc = GetDC(dialog);
        let old_font = if dc.is_null() || self.fonts[2].is_null() {
            null_mut()
        } else {
            SelectObject(dc, self.fonts[2])
        };
        let measure = |text: &str, fallback: i32| {
            if dc.is_null() {
                return px(fallback);
            }
            let mut bounds = RECT {
                right: width,
                ..Default::default()
            };
            DrawTextW(
                dc,
                wide(text).as_ptr(),
                -1,
                &mut bounds,
                DT_CALCRECT | DT_NOPREFIX | DT_WORDBREAK,
            )
        };
        let trend_height = self
            .trend
            .as_deref()
            .map_or(0, |trend| measure(trend, 32) + gap);
        let metrics_height = measure(METRICS_NOTE, 64);
        let network_height = measure(
            "System network · Physical adapters · Waiting for comparable samples",
            16,
        );
        let tab_note_height = measure(TAB_NOTE, 16);
        if !dc.is_null() {
            if !old_font.is_null() {
                SelectObject(dc, old_font);
            }
            ReleaseDC(dialog, dc);
        }
        let tab_header_height = if width >= measure_commands(&tab_commands) + px(100) {
            button_height
        } else if measure_commands(&tab_commands) - gap <= width {
            button_step + button_height
        } else {
            2 * button_step + button_height
        };
        let process_top = process_header_end + gap + trend_height;
        let notes_height = metrics_height + network_height + 2 * gap;
        let between_tables = notes_height + px(16) + tab_header_height + tab_note_height + 2 * gap;
        let list_height = (footer_top - gap - process_top - between_tables).max(0);
        let process_height = list_height * 11 / 20;
        let process_bottom = process_top + process_height;

        place(
            self.controls.trend_note,
            margin,
            process_header_end,
            width,
            trend_height,
        );
        place(
            self.controls.processes,
            margin,
            process_top,
            width,
            process_height,
        );
        place(
            self.controls.metrics_note,
            margin,
            process_bottom + gap,
            width,
            metrics_height,
        );
        place(
            self.controls.network_note,
            margin,
            process_bottom + metrics_height + 2 * gap,
            width,
            network_height,
        );
        let tab_header_end = section(
            self.controls.tab_label,
            process_bottom + notes_height + px(16),
            &tab_commands,
        );
        place(
            self.controls.tab_note,
            margin,
            tab_header_end + gap,
            width,
            tab_note_height,
        );
        let tab_top = tab_header_end + 2 * gap + tab_note_height;
        place(
            self.controls.tabs,
            margin,
            tab_top,
            width,
            footer_top - gap - tab_top,
        );
        for ((&control, &(_, _, width, _)), (x, row)) in self
            .controls
            .actions
            .iter()
            .zip(&TAB_ACTIONS)
            .zip(action_positions)
        {
            place(
                control,
                x,
                footer_top + row * button_step,
                px(width),
                button_height,
            );
        }
        place(
            self.controls.close,
            close_x,
            footer_top + close_row * button_step,
            px(80).min(width),
            button_height,
        );
    }

    unsafe fn refresh_processes(&mut self, resample: bool) {
        let list = self.controls.processes;
        let selected_index_before = selected_index(list);
        let selected = selected_index_before
            .and_then(|index| self.processes.get(index))
            .map(|row| (row.pid, row.started_at));
        if resample {
            self.processes = self.process_sampler.rows(self.env.as_ref());
            let network_note = network_note(self.link_sampler.sample());
            if self.displayed_network_note != network_note
                && SetWindowTextW(self.controls.network_note, wide(&network_note).as_ptr()) != 0
            {
                self.displayed_network_note = network_note;
            }
            self.process_sample = self.process_sample.wrapping_add(1);
        }
        let extension_roles = &self.extension_roles;
        let sort = self.process_sort;
        self.processes.sort_by(|left, right| {
            compare_process(left, right, sort, |row| process_role(extension_roles, row))
        });
        let cells: Vec<_> = self
            .processes
            .iter()
            .map(|row| process_cells(row, process_role(extension_roles, row)))
            .collect();
        // Raw samples can change below display precision. Keep a stationary list
        // out of the paint queue while still publishing the new sample to callers.
        let rows_changed = self.displayed_processes.as_ref() != Some(&cells);
        if rows_changed {
            SendMessageW(list, WM_SETREDRAW, 0, 0);
            let old_count = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0).max(0) as usize;
            let mut updated = true;
            let mut writer = ListWriter::new(list);
            for (index, row) in cells.iter().enumerate() {
                let previous = self
                    .displayed_processes
                    .as_ref()
                    .and_then(|rows| rows.get(index));
                for (column, text) in process_cell_updates(previous, row) {
                    updated &=
                        writer.set_cell(index, column, index >= old_count && column == 0, text);
                }
            }
            for index in (cells.len()..old_count).rev() {
                updated &= SendMessageW(list, LVM_DELETEITEM, index, 0) != 0;
            }
            // Retry every cell if a native mutation failed.
            self.displayed_processes = updated.then_some(cells);
        }
        if let Some((pid, started_at)) = selected {
            let selected = self.processes.iter().position(|row| {
                row.pid == pid
                    && row.started_at == started_at
                    && (!resample || started_at.is_some())
            });
            let current = if rows_changed {
                selected_index(list)
            } else {
                selected_index_before
            };
            if selected != current {
                select_row(list, None);
                if let Some(index) = selected {
                    select_row(list, Some(index));
                    if !resample {
                        SendMessageW(list, LVM_ENSUREVISIBLE, index, 0);
                    }
                }
            }
        }
        if !resample {
            update_sort_arrow(list, PROCESS_COLUMNS.len(), self.process_sort);
        }
        if rows_changed {
            SendMessageW(list, WM_SETREDRAW, 1, 0);
            InvalidateRect(list, std::ptr::null(), 0);
        }
        if resample {
            self.refresh_tab_renderers();
            self.refresh_panel();
        }
        self.update_buttons();
    }

    unsafe fn refresh_tab_renderers(&mut self) {
        let usage_by_frame = self
            .renderer_sampler
            .refresh(self.env.as_ref(), &self.processes);
        let sorted_by_renderer = self.tab_sort.is_some_and(|sort| {
            matches!(
                sort.index,
                TAB_RENDERER_PID_COLUMN | TAB_RENDERER_RAM_COLUMN
            )
        });
        let mut writer = ListWriter::new(self.controls.tabs);
        let mut changed = false;
        let empty_usage = Usage::default();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let usage = tab
                .frame
                .and_then(|id| usage_by_frame.get(&id))
                .unwrap_or(&empty_usage);
            if &tab.usage != usage {
                tab.usage = usage.clone();
                changed = true;
                if !sorted_by_renderer {
                    let [pids, ram] = renderer_cells(&tab.usage);
                    writer.set_cell(index, TAB_RENDERER_PID_COLUMN, false, &pids);
                    writer.set_cell(index, TAB_RENDERER_RAM_COLUMN, false, &ram);
                }
            }
        }
        if sorted_by_renderer && changed {
            self.sort_tabs(false);
        }
    }

    unsafe fn render_tabs(&self, insert: bool) {
        let mut writer = ListWriter::new(self.controls.tabs);
        for (index, tab) in self.tabs.iter().enumerate() {
            let activity_age = activity_age_label(tab.displayed_activity_seconds);
            let sleeping = if tab.keep_awake {
                "Keep awake"
            } else {
                "Automatic"
            };
            let window = tab.window.to_string();
            let [pids, ram] = renderer_cells(&tab.usage);
            writer.set_row(
                index,
                insert,
                [
                    tab.title,
                    tab.state,
                    tab.playback.map_or("—", Playback::label),
                    &activity_age,
                    sleeping,
                    &window,
                    &pids,
                    &ram,
                    tab.url,
                ],
            );
        }
    }

    unsafe fn sort_tabs(&mut self, user_sorted: bool) {
        let Some(sort) = self.tab_sort else {
            return;
        };
        let list = self.controls.tabs;
        let selected = self.selected_tab().map(|tab| tab.id);
        self.tabs
            .sort_by(|left, right| compare_tab(left, right, sort));
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        self.render_tabs(false);
        if let Some(index) = selected.and_then(|id| self.tabs.iter().position(|tab| tab.id == id)) {
            if selected_index(list) != Some(index) {
                select_row(list, None);
                select_row(list, Some(index));
            }
            if user_sorted {
                SendMessageW(list, LVM_ENSUREVISIBLE, index, 0);
            }
        }
        if user_sorted {
            update_sort_arrow(list, TAB_COLUMNS.len(), sort);
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        InvalidateRect(list, std::ptr::null(), 0);
        self.update_buttons();
    }

    unsafe fn refresh_playback(&mut self) {
        let list = self.controls.tabs;
        let selected_id = selected_index(list)
            .and_then(|index| self.tabs.get(index))
            .map(|tab| tab.id)
            .filter(|&id| id != self.active_tab);
        let first_visible = SendMessageW(list, LVM_GETTOPINDEX, 0, 0).max(0) as usize;
        let visible_count = SendMessageW(list, LVM_GETCOUNTPERPAGE, 0, 0).max(0) as usize;
        // Leave a Media-domain slot available for other inspection requests.
        // Keep the extra watch when it stays in view, favoring foreground views.
        let extra_id = self
            .tabs
            .iter()
            .skip(first_visible)
            .take(visible_count.saturating_add(1))
            .filter(|tab| {
                tab.can_inspect
                    && tab.audio_source.is_some()
                    && tab.id != self.active_tab
                    && Some(tab.id) != selected_id
            })
            .min_by_key(|tab| (tab.hidden, self.extra_playback_tab != Some(tab.id)))
            .map(|tab| tab.id);
        self.extra_playback_tab = extra_id;
        let mut previous = std::mem::take(&mut self.playback_watches);
        self.playback_watches = [Some(self.active_tab), selected_id, extra_id].map(|id| {
            let id = id?;
            let observation = previous
                .iter_mut()
                .find(|entry| entry.as_ref().is_some_and(|(tab_id, _)| *tab_id == id))
                .and_then(Option::take)
                .unwrap_or_else(|| (id, PlaybackObservation::default()));
            Some(observation)
        });
        drop(previous);

        let sort_column = self.tab_sort.map(|sort| sort.index);
        let now = Instant::now();
        let mut playback_changed = false;
        let mut activity_order_changed = false;
        let mut writer = ListWriter::new(list);
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let mut playing = BOOL::default();
            let mut muted = BOOL::default();
            let (audio, muted) = tab.audio_source.as_ref().map_or((None, None), |source| {
                (
                    source
                        .IsDocumentPlayingAudio(&mut playing)
                        .ok()
                        .map(|()| playing.as_bool()),
                    source.IsMuted(&mut muted).ok().map(|()| muted.as_bool()),
                )
            });
            let observed = self
                .playback_watches
                .iter_mut()
                .flatten()
                .find(|(id, _)| *id == tab.id)
                .and_then(|(_, observation)| observation.refresh(tab, audio == Some(true)));
            let playback = match observed {
                Some(Playback::Checking | Playback::Unknown) => observed,
                Some(Playback::Inactive) if muted != Some(true) => observed,
                _ => {
                    Playback::sample(audio, muted, observed == Some(Playback::Playing)).or(observed)
                }
            };
            let previous_activity = tab.last_activity();
            let observed_activity = tab.activity_clock.as_ref().and_then(|clock| {
                if playback.is_some_and(Playback::active) {
                    clock.observe_playback()
                } else {
                    clock.last_observed()
                }
            });
            tab.last_activity_at = tab.last_activity_at.max(observed_activity);
            if tab.playback != playback {
                tab.playback = playback;
                playback_changed = true;
                if sort_column != Some(TAB_PLAYBACK_COLUMN) {
                    writer.set_cell(
                        index,
                        TAB_PLAYBACK_COLUMN,
                        false,
                        playback.map_or("—", Playback::label),
                    );
                }
            }
            let activity = tab.last_activity();
            activity_order_changed |= previous_activity != activity;
            let seconds = activity.map(|activity| activity.display_seconds(now));
            if seconds != tab.displayed_activity_seconds
                && writer.set_cell(
                    index,
                    TAB_LAST_ACTIVITY_COLUMN,
                    false,
                    &activity_age_label(seconds),
                )
            {
                tab.displayed_activity_seconds = seconds;
            }
        }
        let activity_resort = activity_order_changed
            && self.tab_sort.is_some_and(|sort| {
                sort.index == TAB_LAST_ACTIVITY_COLUMN
                    && !self
                        .tabs
                        .is_sorted_by(|left, right| compare_tab(left, right, sort).is_le())
            });
        if (playback_changed && sort_column == Some(TAB_PLAYBACK_COLUMN)) || activity_resort {
            self.sort_tabs(false);
        } else if playback_changed {
            self.update_buttons();
        }
    }

    unsafe fn selected_tab(&self) -> Option<&TabRow<'_>> {
        self.tabs.get(selected_index(self.controls.tabs)?)
    }

    unsafe fn selected_tab_renderer(&self) -> Option<usize> {
        heaviest_renderer(&self.processes, &self.selected_tab()?.usage)
    }

    unsafe fn find_renderer(&self) {
        if let Some(index) = self.selected_tab_renderer() {
            self.focus_process(index);
        }
    }

    unsafe fn focus_process(&self, index: usize) {
        let list = self.controls.processes;
        select_row(list, None);
        select_row(list, Some(index));
        SendMessageW(list, LVM_ENSUREVISIBLE, index, 0);
        SetFocus(list);
        self.update_buttons();
    }

    unsafe fn update_buttons(&self) {
        set_enabled(
            self.controls.inspect,
            selected_index(self.controls.processes).is_some(),
        );
        set_enabled(
            self.controls.find_renderer,
            self.selected_tab_renderer().is_some(),
        );
        let tab = self.selected_tab();
        set_enabled(
            self.controls.tab_network,
            tab.is_some_and(|tab| tab.can_inspect && tab.audio_source.is_some()),
        );
        for (&control, &(_, _, _, action)) in self.controls.actions.iter().zip(&TAB_ACTIONS) {
            set_enabled(control, tab.is_some_and(|tab| action_allowed(tab, action)));
        }
        let allow_sleep = tab.is_some_and(|tab| tab.keep_awake);
        if self.allow_sleep_label.get() != allow_sleep
            && SetWindowTextW(
                self.controls.actions[3],
                if allow_sleep {
                    w!("Allow slee&ping")
                } else {
                    w!("&Keep awake")
                },
            ) != 0
        {
            self.allow_sleep_label.set(allow_sleep);
        }
    }

    unsafe fn action(&self, command: u16) -> Option<(&TabRow<'_>, Action)> {
        let tab = self.selected_tab()?;
        let &(_, _, _, action) = TAB_ACTIONS.iter().find(|&&(id, _, _, _)| id == command)?;
        action_allowed(tab, action).then_some((tab, action))
    }

    unsafe fn start_extension_lookup(&mut self) -> bool {
        if self.extension_lookup.is_some() {
            return true;
        }
        let Some(core) = self.extension_core.as_ref() else {
            return false;
        };
        let process_births = self
            .processes
            .iter()
            .filter(|row| matches!(row.role.as_str(), "Renderer" | "Extension renderer"))
            .filter_map(|row| Some((row.pid, row.started_at?)))
            .collect();
        let inventory = TaskLookup::start(core, self.env.as_ref());
        self.extension_lookup = Some(ExtensionLookup {
            inventory,
            process_births,
        });
        SetWindowTextW(self.controls.extensions, w!("Reading…"));
        true
    }

    unsafe fn take_extension_lookup(&mut self) -> Option<ExtensionSnapshot> {
        let inventory = self.extension_lookup.as_ref()?.inventory.take_ready()?;
        let lookup = self.extension_lookup.take()?;
        SetWindowTextW(self.controls.extensions, w!("E&xtensions"));
        let frame_roles = inventory
            .as_ref()
            .map_or_else(|_| HashMap::new(), extension_ui::TaskInventory::frame_roles);
        let mut extension_roles = ExtensionRoles::new();
        let mut unmatched = Vec::new();
        // Match PID and creation time on both sides of the frame query.
        let samples = self
            .processes
            .iter()
            .filter_map(|row| {
                let started_at = row.started_at?;
                let frame_role = frame_roles.get(&row.pid);
                let classified = row.role == "Extension renderer";
                if !matches!(row.role.as_str(), "Renderer" | "Extension renderer")
                    || lookup.process_births.get(&row.pid).copied()? != started_at
                {
                    return None;
                }
                if let Some(&role) = frame_role {
                    extension_roles.insert(row.pid, (started_at, role));
                } else if classified {
                    unmatched.push(row.pid);
                } else {
                    return None;
                }
                Some((
                    row.pid,
                    ExtensionProcessSample {
                        started_at,
                        cpu: row.cpu,
                        working: row.memory_available.then_some(row.working_set_bytes),
                        private: row.private_available.then_some(row.private_bytes),
                        commit: row.memory_available.then_some(row.committed_bytes),
                        dedicated: row.dedicated_gpu,
                        shared: row.shared_gpu,
                    },
                ))
            })
            .collect();
        self.extension_names = inventory
            .as_ref()
            .map(|inventory| inventory.frame_names())
            .unwrap_or_default();
        self.extension_roles = extension_roles;
        Some(ExtensionSnapshot {
            inventory,
            samples,
            unmatched,
        })
    }

    fn extension_renderer_scope(&self) -> String {
        let mut count = 0;
        let mut private = 0u64;
        let mut private_readable = 0;
        let mut commit = 0u64;
        let mut commit_readable = 0;
        for row in self
            .processes
            .iter()
            .filter(|row| row.role == "Extension renderer")
        {
            count += 1;
            if row.private_available {
                private = private.saturating_add(row.private_bytes);
                private_readable += 1;
            }
            if row.memory_available {
                commit = commit.saturating_add(row.committed_bytes);
                commit_readable += 1;
            }
        }
        let private = memory_label((private_readable != 0).then_some(private));
        let commit = memory_label((commit_readable != 0).then_some(commit));
        format!(
            "\r\n\r\nClassified extension renderers in this sample ({count})\r\n\
             Private working set {private} MiB ({private_readable}/{count} readable)\r\n\
             Private commit {commit} MiB ({commit_readable}/{count} readable)\r\n\
             Counters cover whole processes. Open Extensions for profile inventory and associated frames."
        )
    }

    unsafe fn process_summary(&self) -> Option<String> {
        let row = self
            .processes
            .get(selected_index(self.controls.processes)?)?;
        let role = process_role(&self.extension_roles, row);
        let [role, pid, cpu, working, private, commit, dedicated, shared, tcp, decode, codec] =
            process_cells(row, role);
        let extension_scope =
            extension_frame_role(&self.extension_roles, row).map_or_else(String::new, |role| {
                format!(
                    "\r\n\r\nExtensions snapshot · {}\r\nProcess counters cover the whole renderer.",
                    role.detail()
                )
            });
        let gpu_age = row.gpu_sampled_at.map_or_else(String::new, |at| {
            format!("\r\nGPU sample age: {:.1} s", at.elapsed().as_secs_f64())
        });
        let scope = match row.role.as_str() {
            "Browser UI" if row.pid == std::process::id() => native_host_scope(),
            "Renderer" => renderer_scope(row.pid, &self.tabs),
            "Extension renderer" => self.extension_renderer_scope(),
            "GPU" => String::from(
                "\r\n\r\nScope: WebView2 shares graphics and media services across tabs. GPU memory and engine activity here describe this process.",
            ),
            _ => String::new(),
        };
        Some(format!(
            "{role} · PID {pid}\r\n{}{extension_scope}{scope}\r\n\r\nCPU (% of system): {cpu}\r\nWorking set (MiB): {working} · private and shared pages in RAM\r\nPrivate working set (MiB): {private} · private pages in RAM\r\nPrivate commit (MiB): {commit} · private committed virtual memory\r\nDedicated GPU memory (MiB): {dedicated} · dedicated graphics memory\r\nShared GPU memory (MiB): {shared} · system RAM used for graphics\r\nBusiest video decode engine (%): {decode}\r\nBusiest combined video codec engine (%): {codec} · may include encoding and decoding{gpu_age}\r\nEstablished TCP connections: {tcp}\r\n\r\nGPU memory marked ≥ is a lower bound. Memory counters can overlap. A dash means the sample is unavailable.\r\nUDP counts bound endpoints. TCP rates require continuing connections.",
            row.inspection_detail(self.env.as_ref())
        ))
    }
}

impl Controls {
    fn all(&self) -> impl Iterator<Item = HWND> + '_ {
        [
            self.process_label,
            self.processes,
            self.inspect,
            self.investigate,
            self.extensions,
            self.metrics_note,
            self.network_note,
            self.trend_note,
            self.tab_label,
            self.tab_note,
            self.find_renderer,
            self.tab_network,
            self.tabs,
        ]
        .into_iter()
        .chain(self.actions)
        .chain([self.close])
    }
}

fn native_host_scope() -> String {
    const BLOCK_CREATION: u32 = 1;
    const AUDIT_CREATION: u32 = 1 << 1;
    const BLOCK_WITH_SECURE_EXCEPTION: u32 = BLOCK_CREATION | (1 << 2);
    let mut flags = 0u32;
    // SAFETY: The current process handle is borrowed. The Windows policy
    // structure has a single DWORD flag field.
    let readable = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessChildProcessPolicy,
            (&raw mut flags).cast(),
            size_of::<u32>(),
        )
    } != 0;
    let children = match (readable, flags) {
        (false, _) => "unavailable",
        (true, bits) if bits & BLOCK_WITH_SECURE_EXCEPTION == BLOCK_WITH_SECURE_EXCEPTION => {
            "on (secure processes exempt)"
        }
        (true, bits) if bits & BLOCK_CREATION != 0 => "on",
        (true, bits) if bits & AUDIT_CREATION != 0 => "audit only",
        (true, _) => "off",
    };
    format!(
        "\r\n\r\nNative host\r\nChild process restriction {children}\r\n\
         The host runs with its Windows account permissions. Astra hardens its process, token \
         and native module loading at startup. WebView2 manages the renderer sandbox."
    )
}

fn network_note(reading: LinkReading) -> String {
    let detail = match reading {
        LinkReading::Unavailable => "Counters unavailable".into(),
        LinkReading::NoActiveAdapters => "None active".into(),
        LinkReading::Waiting => "Waiting for comparable samples".into(),
        LinkReading::Rate { received, sent } => format!(
            "{} received · {} sent",
            format_byte_rate(received),
            format_byte_rate(sent)
        ),
    };
    format!("System network · Physical adapters · {detail}")
}

fn format_byte_rate(rate: f64) -> String {
    if rate >= 1_048_576.0 {
        format!("{:.1} MiB/s", rate / 1_048_576.0)
    } else if rate >= 1024.0 {
        format!("{:.1} KiB/s", rate / 1024.0)
    } else {
        format!("{rate:.0} B/s")
    }
}

fn action_allowed(tab: &TabRow<'_>, action: Action) -> bool {
    match action {
        Action::Sleep => tab.can_suspend && !tab.playback.is_some_and(Playback::active),
        Action::Wake => tab.can_wake,
        Action::UnloadTab => tab.can_inspect || tab.can_wake,
        Action::PlaybackStats | Action::DevTools => tab.can_inspect,
        _ => true,
    }
}

fn compare_available<T>(
    left: Option<T>,
    right: Option<T>,
    descending: bool,
    compare: impl Fn(T, T) -> Ordering,
) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) if descending => compare(right, left),
        (Some(left), Some(right)) => compare(left, right),
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

fn compare_tab(left: &TabRow<'_>, right: &TabRow<'_>, sort: ColumnSort) -> Ordering {
    let text = |left: &str, right: &str| {
        left.chars()
            .flat_map(char::to_lowercase)
            .cmp(right.chars().flat_map(char::to_lowercase))
    };
    let comparison = match sort.index {
        TAB_PLAYBACK_COLUMN => {
            compare_available(left.playback, right.playback, sort.descending, |a, b| {
                a.cmp(&b)
            })
        }
        TAB_LAST_ACTIVITY_COLUMN => compare_available(
            left.last_activity(),
            right.last_activity(),
            sort.descending,
            |a, b| a.cmp(&b),
        ),
        TAB_RENDERER_PID_COLUMN => compare_available(
            (!left.usage.pids.is_empty()).then_some(left.usage.pids.as_slice()),
            (!right.usage.pids.is_empty()).then_some(right.usage.pids.as_slice()),
            sort.descending,
            |a, b| a.cmp(b),
        ),
        TAB_RENDERER_RAM_COLUMN => compare_available(
            left.usage.working_set_bytes,
            right.usage.working_set_bytes,
            sort.descending,
            |a, b| a.cmp(&b),
        ),
        column => {
            let (left, right) = if sort.descending {
                (right, left)
            } else {
                (left, right)
            };
            match column {
                0 => text(left.title, right.title),
                1 => text(left.state, right.state),
                4 => left.keep_awake.cmp(&right.keep_awake),
                5 => left.window.cmp(&right.window),
                8 => left.url.cmp(right.url),
                _ => Ordering::Equal,
            }
        }
    };
    comparison.then(left.id.cmp(&right.id))
}

fn extension_frame_role(roles: &ExtensionRoles, row: &Row) -> Option<ExtensionFrameRole> {
    let &(started_at, role) = roles.get(&row.pid)?;
    (row.started_at == Some(started_at)
        && matches!(row.role.as_str(), "Renderer" | "Extension renderer"))
    .then_some(role)
}

fn process_role<'a>(roles: &ExtensionRoles, row: &'a Row) -> &'a str {
    extension_frame_role(roles, row).map_or(row.role.as_str(), |role| role.label())
}

fn compare_process(
    left: &Row,
    right: &Row,
    sort: ColumnSort,
    role: impl Fn(&Row) -> &str,
) -> Ordering {
    let number = |left, right| {
        compare_available(left, right, sort.descending, |left: u64, right| {
            left.cmp(&right)
        })
    };
    let comparison = match sort.index {
        0 => compare_available(
            Some(role(left)),
            Some(role(right)),
            sort.descending,
            |left, right| left.cmp(right),
        ),
        1 => number(Some(left.pid.into()), Some(right.pid.into())),
        2 => compare_available(left.cpu, right.cpu, sort.descending, |left, right| {
            left.total_cmp(&right)
        }),
        PROCESS_WORKING_SET_COLUMN => number(
            left.memory_available.then_some(left.working_set_bytes),
            right.memory_available.then_some(right.working_set_bytes),
        ),
        4 => number(
            left.private_available.then_some(left.private_bytes),
            right.private_available.then_some(right.private_bytes),
        ),
        5 => number(
            left.memory_available.then_some(left.committed_bytes),
            right.memory_available.then_some(right.committed_bytes),
        ),
        6 => number(
            left.dedicated_gpu.map(GpuMemory::bytes),
            right.dedicated_gpu.map(GpuMemory::bytes),
        ),
        7 => number(
            left.shared_gpu.map(GpuMemory::bytes),
            right.shared_gpu.map(GpuMemory::bytes),
        ),
        8 => number(
            left.tcp_connections.map(u64::from),
            right.tcp_connections.map(u64::from),
        ),
        PROCESS_VIDEO_DECODE_COLUMN => compare_available(
            left.video_decode,
            right.video_decode,
            sort.descending,
            |left, right| left.total_cmp(&right),
        ),
        PROCESS_VIDEO_CODEC_COLUMN => compare_available(
            left.video_codec,
            right.video_codec,
            sort.descending,
            |left, right| left.total_cmp(&right),
        ),
        _ => Ordering::Equal,
    };
    comparison.then(left.pid.cmp(&right.pid))
}

fn heaviest_renderer(processes: &[Row], usage: &Usage) -> Option<usize> {
    let sort = ColumnSort {
        index: PROCESS_WORKING_SET_COLUMN,
        descending: true,
    };
    processes
        .iter()
        .enumerate()
        .filter(|(_, row)| row.role == "Renderer" && usage.pids.contains(&row.pid))
        .min_by(|(_, left), (_, right)| compare_process(left, right, sort, |row| row.role.as_str()))
        .map(|(index, _)| index)
}

fn renderer_scope(pid: u32, tabs: &[TabRow<'_>]) -> String {
    let mut separate = 0;
    let mut together = 0;
    let mut other_separate = 0;
    let mut other_together = 0;
    let mut unknown = 0;
    let mut matching = tabs
        .iter()
        .filter(|tab| tab.usage.pids.contains(&pid))
        .inspect(|tab| {
            let sample = tab.usage.placement_for(pid);
            separate += usize::from(sample.separate);
            together += usize::from(sample.together);
            other_separate += usize::from(sample.other_origin_separate);
            other_together += usize::from(sample.other_origin_together);
            unknown += usize::from(sample.unknown);
        });
    let Some(first) = matching.next() else {
        return "\r\n\r\nThe latest renderer sample could not associate this process with a listed tab.".into();
    };
    let mut scope =
        String::from("\r\n\r\nTabs mapped to this renderer and their latest playback readings");
    for tab in std::iter::once(first).chain(matching.by_ref()).take(5) {
        let mut chars = tab
            .title
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch });
        let title: String = chars.by_ref().take(64).collect();
        let suffix = if chars.next().is_some() { "…" } else { "" };
        let playback = tab.playback.map_or("Playback unavailable", Playback::label);
        scope.push_str(&format!(
            "\r\n  {title}{suffix} (window {}) · {playback}",
            tab.window
        ));
    }
    let remaining = matching.count();
    if remaining > 0 {
        scope.push_str(&format!("\r\n  +{remaining} more"));
    }
    scope.push_str(
        "\r\nPlayback readings cover the whole tab and may include media in other processes. RAM measurements cover the whole renderer. WebView2 does not expose playback-only RAM.",
    );
    scope.push_str(&format!(
        "\r\n\r\nEmbedded frames hosted here compared with their parents by HTTP(S) address\r\nCross-site pairs on different renderers {separate} · Same renderer {together}\r\nOther differing origins on different renderers {other_separate} · Same renderer {other_together}\r\nUnclassified frame pairs {unknown} · WebView2 manages site isolation.\r\nThis sample cannot verify enforcement."
    ));
    scope
}

fn memory_label(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "—".into(),
        |value| format!("{:.1}", value as f64 / 1_048_576.0),
    )
}

fn gpu_memory_label(reading: Option<GpuMemory>) -> String {
    reading.map_or_else(|| "—".into(), GpuMemory::mib_label)
}

fn utilization_label(reading: Option<f64>) -> String {
    reading.map_or_else(|| "—".into(), |value| format!("{value:.1}"))
}

fn renderer_cells(usage: &Usage) -> [String; 2] {
    let mut pids = String::new();
    if let Some((first, rest)) = usage.pids.split_first() {
        let _ = write!(pids, "{first}");
        for pid in rest {
            let _ = write!(pids, " + {pid}");
        }
    } else {
        pids.push('—');
    }
    let ram = if usage.shared {
        "Shared".into()
    } else {
        memory_label(usage.working_set_bytes)
    };
    [pids, ram]
}

fn process_cells(row: &Row, role: &str) -> ProcessCells {
    [
        role.into(),
        row.pid.to_string(),
        utilization_label(row.cpu),
        memory_label(row.memory_available.then_some(row.working_set_bytes)),
        memory_label(row.private_available.then_some(row.private_bytes)),
        memory_label(row.memory_available.then_some(row.committed_bytes)),
        gpu_memory_label(row.dedicated_gpu),
        gpu_memory_label(row.shared_gpu),
        row.tcp_connections
            .map_or_else(|| "—".into(), |count| count.to_string()),
        utilization_label(row.video_decode),
        utilization_label(row.video_codec),
    ]
}

fn process_cell_updates<'a>(
    previous: Option<&'a ProcessCells>,
    current: &'a ProcessCells,
) -> impl Iterator<Item = (usize, &'a str)> {
    current
        .iter()
        .enumerate()
        .filter_map(move |(column, text)| {
            previous
                .is_none_or(|row| &row[column] != text)
                .then_some((column, text.as_str()))
        })
}

unsafe fn inspect_process(dialog: HWND, summary: Option<String>) {
    if let Some(summary) = summary {
        ui::dialog::report(dialog, "Process details", &summary);
    }
}

unsafe fn label(dialog: HWND, title: &str) -> HWND {
    control(dialog, WC_STATICW, title, 0, SS_NOPREFIX, 0)
}

unsafe fn button(dialog: HWND, id: u16, title: &str) -> HWND {
    control(
        dialog,
        WC_BUTTONW,
        title,
        id,
        WS_TABSTOP | BS_PUSHBUTTON as u32,
        0,
    )
}

unsafe fn list(dialog: HWND, id: u16) -> HWND {
    let style = WS_TABSTOP | WS_BORDER | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS;
    let list = control(dialog, WC_LISTVIEWW, "", id, style, 0);
    SendMessageW(
        list,
        LVM_SETEXTENDEDLISTVIEWSTYLE,
        0,
        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as LPARAM,
    );
    list
}

unsafe fn delete_fonts(fonts: [HFONT; 3]) {
    for font in fonts.into_iter().filter(|font| !font.is_null()) {
        DeleteObject(font);
    }
}

unsafe fn control(
    dialog: HWND,
    class: PCWSTR,
    title: &str,
    id: u16,
    style: u32,
    extended: u32,
) -> HWND {
    let title = wide(title);
    CreateWindowExW(
        extended,
        class,
        title.as_ptr(),
        WS_CHILD | WS_VISIBLE | style,
        0,
        0,
        1,
        1,
        dialog,
        id as usize as HMENU,
        GetModuleHandleW(std::ptr::null()),
        std::ptr::null(),
    )
}

unsafe fn add_columns(
    list: HWND,
    columns: &[(&str, i32)],
    dpi: u32,
    numeric: impl Fn(usize) -> bool,
) {
    for (index, &(name, width)) in columns.iter().enumerate() {
        let mut name = wide(name);
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
            fmt: if numeric(index) {
                LVCFMT_RIGHT
            } else {
                LVCFMT_LEFT
            },
            pszText: name.as_mut_ptr(),
            cx: scale(width, dpi),
            ..Default::default()
        };
        SendMessageW(
            list,
            LVM_INSERTCOLUMNW,
            index,
            &col as *const LVCOLUMNW as LPARAM,
        );
    }
}

struct ListWriter {
    list: HWND,
    text: Vec<u16>,
}

impl ListWriter {
    fn new(list: HWND) -> Self {
        Self {
            list,
            text: Vec::new(),
        }
    }

    unsafe fn set_row<const N: usize>(&mut self, index: usize, insert: bool, cells: [&str; N]) {
        for (column, text) in cells.into_iter().enumerate() {
            self.set_cell(index, column, insert && column == 0, text);
        }
    }

    unsafe fn set_cell(&mut self, index: usize, column: usize, insert: bool, text: &str) -> bool {
        // The synchronous list-view message copies the text before the buffer is reused.
        encode_wide(text, &mut self.text);
        let item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: index as i32,
            iSubItem: column as i32,
            pszText: self.text.as_mut_ptr(),
            ..Default::default()
        };
        let message = if insert {
            LVM_INSERTITEMW
        } else {
            LVM_SETITEMTEXTW
        };
        let result = SendMessageW(self.list, message, index, &item as *const LVITEMW as LPARAM);
        if insert {
            result != -1
        } else {
            result != 0
        }
    }
}

unsafe fn set_enabled(control: HWND, enabled: bool) {
    if (IsWindowEnabled(control) != 0) != enabled {
        EnableWindow(control, i32::from(enabled));
    }
}

unsafe fn selected_index(list: HWND) -> Option<usize> {
    SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as LPARAM)
        .try_into()
        .ok()
}

unsafe fn select_row(list: HWND, index: Option<usize>) {
    let state_mask = LVIS_SELECTED | LVIS_FOCUSED;
    let item = LVITEMW {
        state: if index.is_some() { state_mask } else { 0 },
        stateMask: state_mask,
        ..Default::default()
    };
    SendMessageW(
        list,
        LVM_SETITEMSTATE,
        index.unwrap_or(usize::MAX),
        &item as *const LVITEMW as LPARAM,
    );
}

unsafe fn update_sort_arrow(list: HWND, column_count: usize, sort: ColumnSort) {
    let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    for index in 0..column_count {
        let mut item = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        SendMessageW(
            header,
            HDM_GETITEMW,
            index,
            &mut item as *mut HDITEMW as LPARAM,
        );
        item.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
        if index == sort.index {
            item.fmt |= if sort.descending {
                HDF_SORTDOWN
            } else {
                HDF_SORTUP
            };
        }
        SendMessageW(
            header,
            HDM_SETITEMW,
            index,
            &item as *const HDITEMW as LPARAM,
        );
    }
}

unsafe fn work_area(window: HWND) -> RECT {
    let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info) != 0 {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

fn scale(dip: i32, dpi: u32) -> i32 {
    (dip * dpi as i32 + 48) / 96
}

fn wide(text: &str) -> Vec<u16> {
    let mut units = Vec::new();
    encode_wide(text, &mut units);
    units
}

fn encode_wide(text: &str, units: &mut Vec<u16>) {
    units.clear();
    units.extend(
        text.encode_utf16()
            .map(|unit| if unit == 0 { 0xfffd } else { unit })
            .chain([0]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_cell_updates_skip_values_at_the_same_display_precision() {
        let mut row = Row {
            pid: 42,
            cpu: Some(12.31),
            ..Row::default()
        };
        let previous = process_cells(&row, "Renderer");
        row.cpu = Some(12.34);
        let current = process_cells(&row, "Renderer");
        assert_eq!(previous, current);
        assert_eq!(process_cell_updates(Some(&previous), &current).count(), 0);

        row.cpu = Some(12.39);
        let current = process_cells(&row, "Renderer");
        assert_eq!(
            process_cell_updates(Some(&previous), &current).collect::<Vec<_>>(),
            [(2, "12.4")]
        );
        assert_eq!(
            process_cell_updates(None, &current).count(),
            PROCESS_COLUMNS.len()
        );
    }

    #[test]
    fn extension_snapshot_label_requires_the_same_renderer_identity() {
        let roles = ExtensionRoles::from([(42, (123, ExtensionFrameRole::Shared))]);
        let mut row = Row {
            pid: 42,
            started_at: Some(123),
            role: "Renderer".into(),
            ..Row::default()
        };
        assert_eq!(process_role(&roles, &row), "Shared extension frames");
        row.started_at = Some(124);
        assert_eq!(process_role(&roles, &row), "Renderer");
        row.started_at = None;
        assert_eq!(process_role(&roles, &row), "Renderer");
        row.started_at = Some(123);
        row.role = "GPU".into();
        assert_eq!(process_role(&roles, &row), "GPU");
    }

    #[test]
    fn gpu_process_cells_keep_lower_bounds_combined_activity_and_missing_values_distinct() {
        let codec = Row {
            dedicated_gpu: Some(GpuMemory::AtLeast(2 * 1_048_576)),
            shared_gpu: Some(GpuMemory::Measured(0)),
            video_codec: Some(17.5),
            ..Row::default()
        };
        let decode = Row {
            video_decode: Some(0.0),
            ..Row::default()
        };
        let cells = process_cells(&codec, &codec.role);
        assert_eq!(cells[6], "≥2.0");
        assert_eq!(cells[7], "0.0");
        assert_eq!(cells[PROCESS_VIDEO_DECODE_COLUMN], "—");
        assert_eq!(cells[PROCESS_VIDEO_CODEC_COLUMN], "17.5");
        for descending in [false, true] {
            let sort = ColumnSort {
                index: PROCESS_VIDEO_DECODE_COLUMN,
                descending,
            };
            assert_eq!(
                compare_process(&decode, &codec, sort, |row| row.role.as_str()),
                Ordering::Less
            );
        }
    }

    #[test]
    fn find_renderer_prefers_the_largest_available_working_set() {
        let row = |pid, role: &str, working_set_bytes, memory_available| Row {
            pid,
            role: role.into(),
            working_set_bytes,
            memory_available,
            ..Row::default()
        };
        let processes = [
            row(1, "Renderer", 500, false),
            row(2, "Renderer", 10, true),
            row(3, "GPU", 1_000, true),
            row(4, "Renderer", 20, true),
            row(5, "Renderer", 20, true),
            row(6, "Renderer", 500, true),
        ];
        let usage = Usage {
            pids: vec![1, 2, 3, 4, 5],
            shared: true,
            ..Usage::default()
        };
        assert_eq!(heaviest_renderer(&processes, &usage), Some(3));
        assert_eq!(heaviest_renderer(&processes, &Usage::default()), None);
    }

    #[test]
    fn playback_observation_defers_a_new_watch_during_brief_audio_gaps() {
        let tab = TabRow {
            id: 1,
            title: "",
            state: "",
            hidden: false,
            activity_clock: None,
            last_activity_at: None,
            displayed_activity_seconds: None,
            audio_source: None,
            playback: None,
            window: 1,
            url: "",
            frame: None,
            usage: Usage::default(),
            can_suspend: false,
            can_wake: false,
            can_inspect: true,
            keep_awake: false,
        };
        let mut observation = PlaybackObservation::default();
        assert!(observation.refresh(&tab, true).is_none());
        assert!(matches!(
            observation.refresh(&tab, false),
            Some(Playback::Checking)
        ));
        assert!(observation.refresh(&tab, true).is_none());
        assert_eq!(observation.attempts, 0);

        assert!(matches!(
            observation.refresh(&tab, false),
            Some(Playback::Checking)
        ));
        assert_eq!(observation.attempts, 0);
        let _ = observation.refresh(&tab, false);
        assert_eq!(observation.attempts, 1);
    }

    #[test]
    fn tab_metrics_sort_by_value_with_unavailable_samples_last() {
        let now = Instant::now() + std::time::Duration::from_secs(10);
        let tab = |id, age: Option<u64>, playback, usage| TabRow {
            id,
            title: "",
            state: "",
            hidden: false,
            activity_clock: None,
            last_activity_at: age.map(|seconds| now - std::time::Duration::from_secs(seconds)),
            displayed_activity_seconds: age,
            audio_source: None,
            playback,
            window: 1,
            url: "",
            frame: None,
            usage,
            can_suspend: false,
            can_wake: false,
            can_inspect: false,
            keep_awake: false,
        };
        let tabs = [
            tab(1, None, None, Usage::default()),
            tab(
                2,
                Some(2),
                Some(Playback::AudioPlaying),
                Usage {
                    pids: vec![2, 100],
                    shared: true,
                    ..Usage::default()
                },
            ),
            tab(
                3,
                Some(10),
                Some(Playback::NoAudio),
                Usage {
                    pids: vec![10],
                    working_set_bytes: Some(10 * 1_048_576),
                    ..Usage::default()
                },
            ),
            tab(
                4,
                None,
                None,
                Usage {
                    pids: vec![1000],
                    working_set_bytes: Some(2 * 1_048_576),
                    ..Usage::default()
                },
            ),
        ];
        let scope = renderer_scope(2, &tabs);
        assert!(scope.contains("Audio playing"));
        assert!(scope.contains("RAM measurements cover the whole renderer"));
        let order = |sort| {
            let mut rows = tabs.each_ref();
            rows.sort_by(|left, right| compare_tab(left, right, sort));
            rows.map(|row| row.id)
        };

        let activity = ColumnSort::clicked(None, TAB_LAST_ACTIVITY_COLUMN, true);
        assert_eq!(order(activity), [3, 2, 1, 4]);
        assert_eq!(
            order(ColumnSort::clicked(
                Some(activity),
                TAB_LAST_ACTIVITY_COLUMN,
                true
            )),
            [2, 3, 1, 4]
        );
        assert_eq!(
            activity_age_label(
                tabs[2]
                    .last_activity()
                    .map(|activity| activity.display_seconds(now))
            ),
            "10 s"
        );
        let later = now + std::time::Duration::from_secs(119);
        assert_eq!(
            activity_age_label(
                tabs[2]
                    .last_activity()
                    .map(|activity| activity.display_seconds(later))
            ),
            "2 min"
        );
        assert_eq!(
            activity_age_label(
                tabs[1]
                    .last_activity()
                    .map(|activity| activity.display_seconds(later))
            ),
            "Now"
        );

        let playback = ColumnSort::clicked(Some(activity), TAB_PLAYBACK_COLUMN, true);
        assert_eq!(order(playback), [2, 3, 1, 4]);
        assert_eq!(
            order(ColumnSort::clicked(
                Some(playback),
                TAB_PLAYBACK_COLUMN,
                true
            )),
            [3, 2, 1, 4]
        );

        let pid = ColumnSort::clicked(None, TAB_RENDERER_PID_COLUMN, false);
        assert_eq!(order(pid), [2, 3, 4, 1]);
        assert_eq!(
            order(ColumnSort::clicked(
                Some(pid),
                TAB_RENDERER_PID_COLUMN,
                false
            )),
            [4, 3, 2, 1]
        );

        let ram = ColumnSort::clicked(None, TAB_RENDERER_RAM_COLUMN, true);
        assert_eq!(order(ram), [3, 4, 1, 2]);
        assert_eq!(
            order(ColumnSort::clicked(
                Some(ram),
                TAB_RENDERER_RAM_COLUMN,
                true
            )),
            [4, 3, 1, 2]
        );
        assert_eq!(renderer_cells(&tabs[0].usage), ["—", "—"]);
        assert_eq!(renderer_cells(&tabs[1].usage), ["2 + 100", "Shared"]);
        assert_eq!(renderer_cells(&tabs[2].usage), ["10", "10.0"]);
    }
}
