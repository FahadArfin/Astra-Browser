#![windows_subsystem = "windows"]
//! Single STA owner. Window procedures and WebView callbacks only enqueue work.
//! No pointer received from an OS message is interpreted as an application event.
mod actions;
mod auto_float;
mod bookmark_bar_order;
mod bookmark_folders;
mod browser;
mod cli_info;
mod closing;
mod color_swatch;
mod dislikes;
mod emotes;
mod encrypted_sync;
mod filter_import;
mod hash;
mod multi_import;
mod page_theme;
mod recovery;
mod reddit;
mod segments;
mod spelling;
use closing::Operation;
mod extension_ui;
mod frame;
mod gaming;
mod import_adapter;
mod library;
mod media_keys;
mod metrics;
mod native_player;
mod navigation_history;
mod notices;
mod notify;
mod platform;
mod profile_tools;
mod profiles;
mod resources;
mod runtime_restart;
mod servo_dock;
mod servo_tabs;
mod settings;
mod settings_page;
mod signin;
mod site_apps;
mod site_search;
mod site_ui;
mod sleep;
mod streaming;
mod suggestions;
mod tab_commands;
mod task_ui;
mod translation;
mod transport;
mod unload;
mod webrust2;
mod webrust2_routes;
mod wizard;
use engine::{media, Environment, Event, View};
use frame::Frame;
use model::{navigation, Action, State};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    ptr::null_mut,
    rc::Rc,
    time::Instant,
};
use storage::Store;
use ui::dialog;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    System::{
        Ole::{OleInitialize, OleUninitialize},
        Threading::GetCurrentThreadId,
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Default)]
struct Args {
    root: Option<PathBuf>,
    profile: String,
    private: bool,
    no_first: bool,
    no_restore: bool,
    open_settings: bool,
    no_address_menu_clipboard: bool,
    require_unelevated: bool,
    lazy: bool,
    lean: bool,
    compact_js: bool,
    player: bool,
    native: Option<native_player::Source>,
    media_session: bool,
    memory_saver: bool,
    size: Option<(i32, i32)>,
    site_app: Option<String>,
    urls: Vec<String>,
}
impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = std::env::args_os().skip(1);
        let mut a = Args {
            profile: "Default".into(),
            ..Default::default()
        };
        let mut native = false;
        while let Some(arg) = args.next() {
            let s = arg.to_string_lossy();
            match s.as_ref() {
                "--data-dir" => {
                    a.root = Some(PathBuf::from(
                        args.next().ok_or("Expected an Astra data folder")?,
                    ))
                }
                "--profile" => {
                    a.profile = args
                        .next()
                        .ok_or("Expected a profile name")?
                        .to_string_lossy()
                        .into_owned()
                }
                "--private" => a.private = true,
                "--no-first-run" => a.no_first = true,
                "--no-restore" => a.no_restore = true,
                "--settings" => a.open_settings = true,
                "--no-address-menu-clipboard" => a.no_address_menu_clipboard = true,
                "--require-unelevated" => a.require_unelevated = true,
                "--lazy" => a.lazy = true,
                "--native-player" if !native => native = true,
                "--lightweight-player" => a.player = true,
                "--webrust2-player" if !a.media_session => a.media_session = true,
                "--lean-streaming" => a.lean = true,
                "--compact-js" => a.compact_js = true,
                "--memory-saver" => a.memory_saver = true,
                "--site-app" if a.site_app.is_none() => {
                    let url = args.next().ok_or("Expected a website app address.")?;
                    a.site_app = url.to_str().and_then(navigation::site_app_origin);
                    if a.site_app.is_none() {
                        return Err("Website apps require HTTPS or a loopback address.".into());
                    }
                }
                "--size" => {
                    let size = args.next().ok_or("Expected width x height")?;
                    let (x, y) = size
                        .to_str()
                        .and_then(|s| s.split_once('x'))
                        .ok_or("Use --size 1280x800")?;
                    a.size = Some((
                        x.parse::<i32>()
                            .map_err(|_| "Invalid width")?
                            .clamp(480, 7680),
                        y.parse::<i32>()
                            .map_err(|_| "Invalid height")?
                            .clamp(350, 4320),
                    ));
                }
                _ if navigation::allowed(&s) => a.urls.push(s.to_string()),
                _ => {
                    return Err(
                        "Expected an HTTP(S) address or launch option. Run astra.exe --help for supported options."
                            .into(),
                    );
                }
            }
        }
        if a.site_app.is_some() {
            if native
                || a.private
                || a.open_settings
                || a.player
                || a.media_session
                || a.no_first
                || a.no_restore
                || a.no_address_menu_clipboard
                || a.lean
                || a.lazy
                || a.compact_js
                || a.memory_saver
                || a.size.is_some()
                || !a.urls.is_empty()
            {
                return Err(
                    "Use --site-app with one website and optional profile settings.".into(),
                );
            }
            return Ok(a);
        }
        if native {
            if a.private || a.open_settings || a.media_session || a.player || a.urls.len() != 1 {
                return Err(
                    "Use --native-player with one public video or channel in a regular window."
                        .into(),
                );
            }
            a.native = Some(
                native_player::Source::parse(&a.urls.remove(0))
                    .ok_or("Use a direct public YouTube, Twitch or Kick playback URL.")?,
            );
            a.lazy = true;
        }
        if a.open_settings && (a.media_session || a.player) {
            return Err("Open Settings in a regular browser window, outside player mode.".into());
        }
        if a.memory_saver {
            if !a.media_session {
                return Err("Use --memory-saver only with --webrust2-player.".into());
            }
            a.compact_js = true;
        }
        if a.media_session {
            let [url] = a.urls.as_mut_slice() else {
                return Err(
                    "WebRust2 Player expects exactly one public video or channel link.".into(),
                );
            };
            if a.player {
                return Err("Choose either --webrust2-player or --lightweight-player.".into());
            }
            *url = engine::player::Player::parse(url)
                .ok_or("Use a direct YouTube video, Twitch channel or Twitch video URL without extra parameters.")?
                .address();
            // One transient controller, no previous session, extensions or
            // duplicate Servo process. Never replace a saved profile session.
            a.private = true;
            a.no_first = true;
            a.no_restore = true;
            a.lazy = true;
        } else if a.player {
            let url = a
                .urls
                .first_mut()
                .ok_or("Pass a YouTube video or Twitch channel URL with --lightweight-player.")?;
            *url = model::player::from_site(url)
                .ok_or("This address cannot be opened in the lightweight player.")?
                .address();
            a.lazy = true;
        }
        Ok(a)
    }
}

enum Msg {
    Engine(u64, Event),
    SystemResumed(Instant),
    Resize(u64),
    RestorePreview(u64),
    RefreshAppearance(u64),
    Close(u64),
    Act(u64, Action),
    SelectTabs(u64, u64, frame::TabSelectionGesture),
    EditSites(u64),
    ToggleAds(u64),
    ExtensionSettings(u64),
    TabWheel(u64, i32),
    TabVolume(u64, u64, String, i8),
    AccessibilitySelect(u64, u64),
    MediaKey(u64, media::Command),
    MediaKeyReady(media_keys::Request),
    ExtensionPages(String, Option<engine::extensions::Pages>),
    ExtensionPin([u8; 32], Option<String>),
    ExtensionPinInventory(Vec<model::ToolbarExtension>),
    TransportSnapshot(usize, Option<engine::transport::Snapshot>),
    TransportButton(u64, usize, media::Command),
    MediaControlsReady(actions::MediaControlsReady),
    At(u64, Action, i32, i32),
    NavigationHistory(u64, bool),
    NavigationHistoryReady(navigation_history::Reply),
    SiteHistory(u64, String),
    GroupDrop(u64, u64, u64),
    MoveGroup(u64, u64, Action, bool),
    TransferGroup(u64, u64, u64, usize),
    TearGroup(u64, u64, i32, i32, bool, frame::DragGrip),
    CancelGroup(u64, u64, frame::DragOrigin),
    Drag(u64, u64, u64, usize, Option<u64>),
    TearOff(u64, u64, i32, i32, bool, frame::DragGrip),
    PeekGroup(u64, u64, u64),
    SnapDrag(
        u64,
        Action,
        u64,
        usize,
        Option<u64>,
        i32,
        i32,
        frame::DragGrip,
    ),
    ReturnTab(u64, u64, frame::DragOrigin, Option<bool>),
    SettingsApply(u64, u64, Box<model::Settings>, Option<Action>),
    SplitDrop {
        wid: u64,
        dragged: u64,
        active: u64,
        on_left: bool,
    },
    Edit(u64),
    Blur(u64),
    Go(u64, String),
    CopyCleanAddress(u64, String),
    DroppedLink(u64, String),
    SearchDroppedText(u64, String),
    BookmarkDroppedLink(u64, String),
    SidePanel(u64, frame::side_panel::Command),
    BookmarkBarMove(u64, model::BookmarkBarKey, bookmark_bar_order::Destination),
    LinkMenu(
        u64,
        u64,
        engine::video_link::MenuStamp,
        engine::video_link::Command,
    ),
    AutoFloat(auto_float::Check, bool),
    PageTranslation(translation::page::Probe, Option<String>),
    UnloadChecked(Box<unload::Check>, bool, Option<i32>),
    NoticeDismiss(u64),
    NoticePermissionChecked(u64, bool),
    NoticeDone(u64, bool),
    ProbeReady(u64, u64),
    Probe(u64, u64, Option<media::Snapshot>, bool),
    Slept(u64, u64, bool),
    Exec(Box<dyn FnOnce()>),
    ScreenShare(String, bool),
    SetSiteEngine(u64, String, model::settings::SiteEngine),
    SetCompatibilityMode {
        tab: u64,
        origin: String,
        enabled: bool,
        document: engine::DocumentStamp,
    },
    SetSiteSetting {
        tab: u64,
        origin: String,
        setting: site_ui::SiteSetting,
        document: engine::DocumentStamp,
    },
    Cleared(u64, bool),
    SavedPasswordsCleared(u64, bool),
    SavedAutofillCleared(u64, bool),
    Welcome(u64),
    ResetKeys,
    Checked(u64, u64, bool, Option<i32>),
    Thumbnail(u64, u64, u64, Option<Vec<u8>>),
}
const MESSAGE_BATCH: usize = 128;
thread_local! {
    static QUEUE: RefCell<VecDeque<Msg>> = const { RefCell::new(VecDeque::new()) };
    static QUEUE_CLOSED: Cell<bool> = const { Cell::new(false) };
}
fn queue(msg: Msg) {
    if QUEUE_CLOSED.get() {
        return;
    }
    let wake = QUEUE.with(|q| enqueue(&mut q.borrow_mut(), msg));
    if wake {
        unsafe {
            PostThreadMessageW(GetCurrentThreadId(), WM_APP + 31, 0, 0);
        }
    }
}

fn enqueue(messages: &mut VecDeque<Msg>, msg: Msg) -> bool {
    let wake = messages.is_empty();
    // A native dialog can temporarily own the pump. Coalesce replaceable
    // UI events for the same controller, preserving navigation order.
    if let Msg::Engine(token, event) = &msg {
        if matches!(
            event,
            Event::Title(..)
                | Event::Audio(..)
                | Event::Icon(..)
                | Event::Status(..)
                | Event::NavigationBlocked(..)
                | Event::DownloadStarted(..)
                | Event::DownloadWarning(..)
        ) {
            let kind = std::mem::discriminant(event);
            if let Some(index) = messages.iter().rposition(|queued| {
                matches!(queued, Msg::Engine(key, other)
                    if key == token && std::mem::discriminant(other) == kind)
            }) {
                let previous_has_priority = match (&messages[index], event) {
                    (
                        Msg::Engine(_, Event::DownloadWarning(_, previous)),
                        Event::DownloadWarning(_, incoming),
                    ) => previous.takes_precedence_over(*incoming),
                    (
                        Msg::Engine(_, Event::NavigationBlocked(_, previous)),
                        Event::NavigationBlocked(_, incoming),
                    ) => previous.takes_precedence_over(*incoming),
                    _ => false,
                };
                if previous_has_priority {
                    return false;
                }
                messages.remove(index);
            }
        }
    }
    messages.push_back(msg);
    wake
}

type Post = Rc<dyn Fn(Box<dyn FnOnce()>)>;
fn post() -> Post {
    Rc::new(|f| queue(Msg::Exec(f)))
}
fn send(token: u64) -> engine::SendEvent {
    Rc::new(move |e| queue(Msg::Engine(token, e)))
}
struct Capture {
    key: u64,
    id: u64,
    timer: usize,
    started: Instant,
    lease: Rc<ICoreWebView2>,
    restore: Option<(Box<str>, engine::DocumentStamp)>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.timer != 0 {
            unsafe {
                KillTimer(null_mut(), self.timer);
            }
        }
    }
}

struct Live {
    // Opener id and controller generation. Never persisted across restores.
    sign_in: Option<(u64, u64, Instant)>,
    view: View,
    parent: HWND,
    hidden: Option<Instant>,
    suspended_at: Option<Instant>,
    suspended_manually: bool,
    page_appearance: Option<page_theme::Override>,
    navigation_count: u8,
    inspecting: bool,
    generation: u64,
    epoch: u64,
    shown: bool,
    bounds: Option<[i32; 4]>,
    origin: String,
    low: bool,
    normal_restore_pending: bool,
    manual_low: bool,
    probe: Option<sleep::Pending>,
    restore_scroll: bool,
    focus_after_restore: bool,
    zoom: f64,
    muted: bool,
}
struct App {
    transport: Option<transport::Session>,
    last_system_resume: Option<Instant>,
    live: HashMap<u64, Live>,
    creating: browser::Creations,
    signins: HashMap<u64, browser::PendingSignIn>,
    eager: VecDeque<u64>,
    serial: u64,
    env: Option<Environment>,
    profile_tool: Option<profile_tools::Request>,
    encrypted_sync: Option<encrypted_sync::Pending>,
    password_saving_revoked: bool,
    general_autofill_revoked: bool,
    initializing: bool,
    engine_failed: bool,
    extensions: bool,
    compact_once: bool,
    memory_saver: bool,
    compact_requested: Option<bool>,
    popup: suggestions::Suggestions,
    settings_tabs: HashMap<u64, settings_page::Tab>,
    navigation_history: navigation_history::Pending,
    frames: HashMap<u64, Frame>,
    bookmark_bar: std::rc::Rc<frame::bookmark_bar::Projection>,
    state: State,
    bookmark_undo: library::BookmarkUndo,
    store: Option<Store>,
    profile: profiles::Profile,
    size: Option<(i32, i32)>,
    no_address_menu_clipboard: bool,
    running: bool,
    closing: Option<closing::Closing>,
    restart_options: Option<runtime_restart::Options>,
    restart: Option<runtime_restart::Restart>,
    storage_warned: bool,
    capture_pending: Option<Capture>,
    reclaim: sleep::Reclaim,
    gpu_report: Option<resources::GpuReport>,
    dirty: bool,
    modifiers: [bool; 3],
    servo_tabs: HashMap<u64, servo_tabs::Session>,
    eager_servo_trial: bool,
    cycle_trial: bool,
    native_players: Vec<native_player::Session>,
    player_hold: std::cell::Cell<Option<native_player::Hold>>,
    native_attempts: HashMap<u64, native_player::Attempt>,
    video_handoff: Option<unload::Handoff>,
    last_sweep: Instant,
    gaming_active: bool,
    pressure: model::lifecycle::Pressure,
    trend: metrics::trend::Trend,
    auto_float: auto_float::AutoFloat,
    media_key_target: Option<media_keys::Target>,
    banner: Option<notices::Banner>,
    pending_notices: VecDeque<notices::Pending>,
    last_notice: Option<Instant>,
}

// Native modal loops dispatch the shell timer without running App::run.
unsafe extern "system" fn expire_previews(_: HWND, _: u32, _: usize, _: u32) {
    ui::previews::expire_idle();
}

impl App {
    fn new(a: Args, profile: profiles::Profile) -> Result<Self, String> {
        let restart_options = runtime_restart::Options::for_startup(&a);
        let fresh = !a.private
            && !a.no_first
            && !profile.dir.join("session.sqlite3").exists()
            && profile.list().len() == 1;
        let (store, mut state, unclean) = if a.private {
            (None, State::default(), false)
        } else {
            let (s, d, c) = Store::open(&profile.dir)?;
            (Some(s), d, c)
        };
        navigation::sanitize(&mut state);
        extension_ui::pins::sanitize(&mut state.settings);
        let mut eager_servo_trial = false;
        let mut cycle_trial = false;
        // Explicit opt-in for a local comparison. Only applies to an X Home launch.
        if !a.private && a.root.is_some() && a.urls.iter().any(|url| url == "https://x.com/home") {
            use model::settings::SiteEngine;
            let choice = match std::env::var("ASTRA_X_TAB_TRIAL").as_deref() {
                Ok("servo") => Some(SiteEngine::ForceServo),
                Ok("webview2") => Some(SiteEngine::WebView2),
                _ => None,
            };
            if let Some(choice) = choice {
                let eight_tab_trial = a.no_first
                    && a.no_restore
                    && a.urls.len() == 8
                    && a.urls.iter().all(|u| u.starts_with("https://x.com/"))
                    && std::env::var("ASTRA_SERVO_BENCH_ALL").as_deref() == Ok("1");
                eager_servo_trial = eight_tab_trial && choice == SiteEngine::ForceServo;
                cycle_trial =
                    eight_tab_trial && std::env::var("ASTRA_SERVO_CYCLE").as_deref() == Ok("1");
                state.settings.set_site_engine("https://x.com/", choice);
            }
        }
        let first = state.settings.first_run && fresh;
        if a.no_restore || !state.settings.restore {
            state.session.windows.clear();
            state.session.closed.clear();
            state.session.closed_windows.clear();
        }
        if unclean && !state.session.windows.is_empty() {
            recovery::restore(&mut state.session, !a.no_first)?;
        }
        // Private settings never reach the persistent store. In a regular
        // window the menu checkmark always reflects the saved preference.
        if a.private && a.compact_js {
            state.settings.compact_javascript = true;
        }
        if a.media_session {
            state.settings.tab_previews = false;
        }
        if a.lean {
            state.settings.lean_streaming = true;
        }
        let lazy = a.lazy || state.settings.lean_streaming;
        let mut eager = VecDeque::new();
        let wid = if !a.urls.is_empty() || state.session.windows.is_empty() {
            let mut urls = a.urls.into_iter();
            let first_url = urls.next().unwrap_or_default();
            let existing = if a.player {
                streaming::existing_lightweight_tab(&state.session, &first_url)
            } else {
                None
            };
            let wid = if let Some((wid, id)) = existing {
                state.session.select(id);
                wid
            } else {
                state.session.new_window(first_url)
            };
            if !lazy {
                if let Some(tab) = state
                    .session
                    .window(wid)
                    .and_then(|w| w.active_tab())
                    .filter(|t| !t.url.is_empty())
                {
                    eager.push_back(tab.id);
                }
            }
            for url in urls {
                let id = state.session.new_tab(wid, url, false);
                if !lazy {
                    eager.push_back(id);
                }
            }
            wid
        } else {
            state.session.windows[0].id
        };
        let extensions = state.settings.extensions && !a.private;
        let mut app = Self {
            last_system_resume: None,
            live: HashMap::new(),
            creating: Default::default(),
            signins: Default::default(),
            eager,
            serial: 0,
            env: None,
            profile_tool: None,
            encrypted_sync: None,
            password_saving_revoked: false,
            general_autofill_revoked: false,
            initializing: false,
            engine_failed: false,
            extensions,
            compact_once: a.compact_js,
            memory_saver: a.memory_saver,
            compact_requested: None,
            popup: Default::default(),
            settings_tabs: HashMap::new(),
            navigation_history: Default::default(),
            frames: HashMap::new(),
            bookmark_bar: Default::default(),
            state,
            bookmark_undo: Default::default(),
            store,
            profile,
            size: a.size,
            no_address_menu_clipboard: a.no_address_menu_clipboard,
            running: true,
            closing: None,
            restart_options,
            restart: None,
            storage_warned: false,
            capture_pending: None,
            reclaim: Default::default(),
            gpu_report: None,
            dirty: true,
            modifiers: [false; 3],
            servo_tabs: HashMap::new(),
            eager_servo_trial,
            cycle_trial,
            native_players: Vec::new(),
            player_hold: std::cell::Cell::new(None),
            native_attempts: HashMap::new(),
            video_handoff: None,
            last_sweep: Instant::now(),
            gaming_active: false,
            pressure: Default::default(),
            trend: Default::default(),
            auto_float: Default::default(),
            transport: None,
            media_key_target: None,
            banner: None,
            pending_notices: VecDeque::new(),
            last_notice: None,
        };
        // Honor Windows pressure even before the first periodic sweep.
        let system = metrics::system_memory();
        app.pressure = model::lifecycle::Pressure::from_usage(&app.state.settings, 0, system);
        // Publish paused background tabs in the first native frame snapshot.
        // App::sync will still reconcile visible panes and explicit loads.
        for window in &mut app.state.session.windows {
            for tab in &mut window.tabs {
                if !tab.url.is_empty()
                    && tab.url != model::SETTINGS_URL
                    && tab.id != window.active
                    && Some(tab.id) != window.split
                {
                    tab.sleeping = true;
                    tab.discarded = true;
                }
            }
        }
        app.cache_policy();
        app.refresh_bookmark_bar();
        // Show secondary frames without activating them, then show the primary
        // window, the chosen recovery window or the command-line URL window.
        for window in app
            .state
            .session
            .windows
            .iter()
            .filter(|window| window.id != wid)
            .chain(app.state.session.window(wid))
        {
            let show = if window.id == wid {
                SW_SHOW
            } else {
                SW_SHOWNOACTIVATE
            };
            let frame = Frame::new(
                window,
                &app.state.settings,
                app.profile.private,
                app.size,
                show,
                app.no_address_menu_clipboard,
            )?;
            app.frames.insert(window.id, frame);
        }
        if a.open_settings {
            app.open_settings(wid, settings::StartAt::Appearance)?;
        } else {
            app.sync()?;
        }
        if app.extensions && !app.state.settings.extension_pins.is_empty() {
            let _ = app.request_profile_tool(wid, profile_tools::Tool::CheckExtensionPins);
        }
        if let Some(source) = a.native {
            app.open_native(wid, source, None)?;
        } else if !a.open_settings && first {
            queue(Msg::Welcome(wid))
        } else if app
            .state
            .session
            .window(wid)
            .is_some_and(|w| w.active_tab().is_some_and(|t| t.url.is_empty()))
        {
            app.frames[&wid].focus_address();
        }
        app.save()?;
        Ok(app)
    }
    fn save(&mut self) -> Result<(), String> {
        if self.dirty {
            if let Some(store) = &self.store {
                for w in &mut self.state.session.windows {
                    if let Some(f) = self.frames.get(&w.id) {
                        if !f.fullscreen {
                            w.bounds = f.bounds().or(w.bounds);
                        }
                    }
                }
                store.save_ref(&self.state)?;
            }
            self.dirty = false;
        }
        Ok(())
    }
    fn keyboard(&mut self, msg: &MSG) -> bool {
        if msg.message == WM_KILLFOCUS {
            self.modifiers = [false; 3];
        }
        if !matches!(
            msg.message,
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
        ) {
            return false;
        }
        let native_tab = self.settings_target(msg.hwnd);
        let Some((&wid, f)) = self.frames.iter().find(|(id, f)| {
            msg.hwnd == f.hwnd
                || msg.hwnd == f.edit
                || f.contains_side_panel(msg.hwnd)
                || native_tab.is_some_and(|tab| tab.wid == **id)
        }) else {
            return false;
        };
        let down = msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN;
        let vk = msg.wParam as u32;
        let keys = [VK_CONTROL, VK_SHIFT, VK_MENU];
        if let Some(i) = keys.iter().position(|k| *k as u32 == vk) {
            self.modifiers[i] = down;
            return false;
        }
        let [ctrl, shift, alt] = std::array::from_fn(|i| {
            self.modifiers[i] || unsafe { GetKeyState(keys[i] as i32) } < 0
        });
        if (msg.hwnd == f.edit && frame::keyboard::address_owns_key(msg, ctrl, alt)) || !down {
            return false;
        }
        if msg.hwnd == f.hwnd
            && !ctrl
            && !alt
            && !shift
            && self.native_key(wid, vk as u16, msg.lParam & (1 << 30) != 0)
        {
            return true;
        }
        let action = model::shortcuts::lookup(vk, ctrl, shift, alt, &self.state.settings);
        if action == Some(Action::TaskManager) {
            if msg.lParam & (1 << 30) == 0 {
                queue(Msg::Act(wid, Action::TaskManager));
            }
            return true;
        }
        let side_panel = f.contains_side_panel(msg.hwnd);
        if side_panel || native_tab.is_some() {
            // Let the child handle editing, mnemonics, and arrows. Browser
            // accelerators (including Ctrl+W and Ctrl+Tab) still work here.
            if action == Some(Action::Find) {
                if side_panel {
                    f.focus_side_panel_search();
                } else if let Some(tab) = native_tab {
                    tab.panel.focus_search();
                }
                return true;
            }
            if !(ctrl || alt || matches!(vk as u16, VK_F5 | VK_F6 | VK_F11 | VK_F12))
                || (ctrl && !alt && matches!(vk, 0x41 | 0x43 | 0x56 | 0x58 | 0x59 | 0x5a))
            {
                return false;
            }
        }
        // Keep local dismissal for unmodified Escape. Other assigned chords
        // must reach the browser command before the address and chrome handle them.
        let local_navigation = action.is_none()
            || (action == Some(Action::Escape)
                && vk == u32::from(VK_ESCAPE)
                && !(ctrl || shift || alt));
        if local_navigation
            && msg.hwnd == f.edit
            && !ctrl
            && !alt
            && !shift
            && !f.address_is_composing()
        {
            if let Some(site) = f.search_site() {
                match vk as u16 {
                    VK_ESCAPE | VK_BACK if vk as u16 == VK_ESCAPE || f.text().is_empty() => {
                        self.popup.hide();
                        f.set_search_site(None, site.domain());
                        return true;
                    }
                    VK_RETURN => {
                        if msg.lParam & (1 << 30) == 0 {
                            if let Some(url) = self.popup.value().or_else(|| site.query(&f.text()))
                            {
                                self.popup.hide();
                                queue(Msg::Go(wid, url));
                            }
                        }
                        return true;
                    }
                    _ => {}
                }
            } else if vk as u16 == VK_TAB && msg.lParam & (1 << 30) == 0 {
                if let Some(site) = site_search::Site::detect(&f.text()) {
                    self.popup.hide();
                    f.set_search_site(Some(site), "");
                    return true;
                }
            }
        }
        if local_navigation
            && !ctrl
            && !alt
            && vk != u32::from(VK_F6)
            && (msg.hwnd == f.hwnd || (vk == u32::from(VK_TAB) && !self.popup.is_visible()))
        {
            match f.keyboard(vk as u16, shift, msg.lParam & (1 << 30) != 0) {
                frame::keyboard::Result::Unhandled => {}
                frame::keyboard::Result::Handled => return true,
                frame::keyboard::Result::Content => {
                    self.focus_view(wid);
                    return true;
                }
            }
        }
        if local_navigation && msg.hwnd == f.edit {
            if ctrl
                && !shift
                && !alt
                && vk == u32::from(VK_DOWN)
                && f.search_site().is_none()
                && !f.address_is_composing()
            {
                self.popup.show(
                    f.hwnd,
                    f.edit,
                    wid,
                    navigation::suggestions(&f.text(), &self.state),
                );
                return true;
            }
            if ctrl && !alt && !shift && vk == 0x41 {
                f.focus_address();
                return true;
            }
            match vk as u16 {
                VK_RETURN if msg.lParam & (1 << 30) != 0 => return true,
                VK_RETURN => {
                    let input = self.popup.value().unwrap_or_else(|| f.text());
                    self.popup.hide();
                    queue(Msg::Go(wid, input));
                    return true;
                }
                VK_DOWN | VK_UP if self.popup.is_visible() => {
                    self.popup.step(vk == VK_DOWN as u32);
                    return true;
                }
                VK_ESCAPE if self.popup.is_visible() => {
                    self.popup.hide();
                    return true;
                }
                VK_TAB if !ctrl => {
                    self.focus_view(wid);
                    return true;
                }
                _ => {}
            }
        }
        if let Some(action) = action {
            if (msg.lParam & (1 << 30)) == 0
                || matches!(
                    action,
                    Action::ZoomIn | Action::ZoomOut | Action::NextTab | Action::PrevTab
                )
            {
                if vk == u32::from(VK_MEDIA_PLAY_PAUSE) && action == Action::PlayPause {
                    queue(Msg::MediaKey(wid, media::Command::PlayPause));
                } else {
                    queue(Msg::Act(wid, action));
                }
            }
            return true;
        }
        false
    }
    fn run(&mut self) -> Result<(), String> {
        let mut m = MSG::default();
        let timer = unsafe { SetTimer(null_mut(), 0, 750, Some(expire_previews)) };
        // The disposable eight-tab benchmark can exercise the real tab switch path
        // on its non-input desktop. No global keyboard or mouse events are sent.
        let mut cycle = self.cycle_trial.then(|| {
            let delay = if std::env::var("ASTRA_SERVO_LATE_CYCLE").as_deref() == Ok("1") {
                24
            } else {
                9
            };
            (Instant::now() + std::time::Duration::from_secs(delay), 8u8)
        });
        let mut active_trial = (!self.profile.private
            && std::env::var("ASTRA_X_ACTIVE_TRIAL").as_deref() == Ok("1"))
        .then(Instant::now);
        let mut retention = (!self.profile.private
            && std::env::var("ASTRA_X_RETENTION_TRIAL").as_deref() == Ok("1"))
        .then(resources::XRetention::new);
        let mut x_sample = (retention.is_none()
            && !self.profile.private
            && std::env::var_os("ASTRA_X_MEMORY_ONCE").as_deref()
                == Some(std::ffi::OsStr::new("1")))
        .then(Instant::now);
        // Give Chromium time to age idle script sources in a diagnostic run.
        let x_delay = if std::env::var("ASTRA_X_SETTLED_ONCE").as_deref() == Ok("aged") {
            72
        } else if std::env::var("ASTRA_X_SETTLED_ONCE").as_deref() == Ok("1") {
            24
        } else {
            8
        };
        let mut slickdeals_sample = (!self.profile.private
            && std::env::var_os("ASTRA_SLICKDEALS_ONCE").as_deref()
                == Some(std::ffi::OsStr::new("1")))
        .then(Instant::now);
        while self.running {
            let r = unsafe { GetMessageW(&mut m, null_mut(), 0, 0) };
            if r < 0 {
                return Err("Windows message loop failed.".into());
            }
            if r == 0 {
                break;
            }
            if m.message == suggestions::predict::READY && m.hwnd.is_null() {
                self.popup.finish(&self.frames, &self.state.settings);
            } else if m.message == WM_TIMER
                && m.hwnd.is_null()
                && self
                    .gpu_report
                    .as_ref()
                    .is_some_and(|r| r.timer != 0 && m.wParam == r.timer)
            {
                self.poll_gpu_report();
            } else if m.message == WM_TIMER
                && m.hwnd.is_null()
                && self.reclaim.waiting_for_sample(m.wParam)
            {
                self.finish_reclaim_sample();
            } else if m.message == WM_TIMER
                && m.hwnd.is_null()
                && self
                    .capture_pending
                    .as_ref()
                    .is_some_and(|c| c.timer != 0 && c.timer == m.wParam)
            {
                if self
                    .capture_pending
                    .as_ref()
                    .is_some_and(|c| c.started.elapsed().as_millis() >= 180)
                {
                    self.hide_capture();
                }
            } else if m.message == WM_TIMER && m.hwnd.is_null() && m.wParam == timer {
                self.gaming_active =
                    self.state.settings.gaming_mode && gaming::foreign_fullscreen_is_foreground();
                self.pump_notices();
                self.poll_native();
                self.poll_servo()?;
                if let Some((start_at, remaining)) = cycle.as_mut() {
                    if Instant::now() >= *start_at
                        && if self.eager_servo_trial {
                            self.servo_tabs.len() == 8
                                && self.servo_tabs.values().all(servo_tabs::Session::attached)
                        } else {
                            self.live.len() == 8
                        }
                    {
                        if let [window] = self.state.session.windows.as_slice() {
                            queue(Msg::Act(window.id, Action::NextTab));
                        }
                        if std::env::var("ASTRA_SERVO_VERIFY_SLOTS").as_deref() == Ok("1") {
                            *start_at = Instant::now() + std::time::Duration::from_millis(1800);
                        }
                        *remaining -= 1;
                        if *remaining == 0 {
                            cycle = None;
                        }
                    }
                }
                if let Some(start) = active_trial {
                    let seconds = start.elapsed().as_secs();
                    if seconds >= 30 {
                        active_trial = None;
                    } else if seconds >= 4 {
                        resources::sample_active_x(self, seconds);
                    }
                }
                if let Some(probe) = retention.as_mut() {
                    if probe.finished(self) {
                        retention = None;
                    }
                }
                if x_sample.is_some_and(|start| start.elapsed().as_secs() >= x_delay) {
                    x_sample = None;
                    self.sample_visible_x();
                }
                if slickdeals_sample.is_some_and(|start| {
                    start.elapsed().as_secs() >= 8
                        && self.sample_visible_slickdeals(start.elapsed().as_secs() >= 20)
                }) {
                    slickdeals_sample = None;
                }
                self.auto_native(true);
                self.poll_transport();
                self.poll_network_recovery();
                self.expire_auto_float()?;
                self.navigation_history.retire_stale_watch();
                self.poll_dislike_lookup();
                self.poll_encrypted_sync();
                self.poll_gpu_report();
                if self.capture_pending.as_ref().is_some_and(|c| {
                    c.started.elapsed().as_millis() >= if c.timer == 0 { 2200 } else { 250 }
                }) {
                    self.stop_capture();
                }
                ui::previews::expire_idle();
                self.retire_missing_restore_previews();
                for frame in self.frames.values() {
                    frame.refresh_side_panel(
                        &self.state.history,
                        &self.state.bookmarks,
                        self.store.as_ref(),
                        true,
                    );
                }
                if !self.gaming_active {
                    for frame in self.frames.values() {
                        frame.refresh_preview(self.env.as_ref().map(|env| &env.raw), |id| {
                            self.live.get(&id).map(|live| &live.view.core)
                        });
                    }
                }
                self.pump_video_handoff();
                self.pump_reclaim();
                if let Err(e) = self.check_timeout() {
                    dialog::info(null_mut(), "Close pages", &e);
                }
                if self.restart.is_some() {
                    // The restart has committed and closed the profile store.
                    break;
                }
                let error = self
                    .save()
                    .err()
                    .or_else(|| self.store.as_ref().and_then(Store::take_error));
                if let Some(error) = error {
                    self.dirty = true;
                    if !self.storage_warned {
                        self.storage_warned = true;
                        dialog::info(null_mut(),"Could not save session",&format!("{error}\n\nAstra will retry. Check disk space and profile permissions before closing."));
                    }
                }
                if self.last_sweep.elapsed().as_secs() >= 15 {
                    self.last_sweep = Instant::now();
                    self.sweep();
                    if !self.gaming_active && !self.profile.private && self.closing.is_none() {
                        actions::check_automatic_updates(&self.profile.dir);
                    }
                }
            } else if !self.player_input_message(&m)
                && !segments::dialog_message(&m)
                && !self.keyboard(&m)
                && !self.side_panel_dialog_message(&m)
                && !self.settings_dialog_message(&m)
            {
                unsafe {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            for _ in 0..MESSAGE_BATCH {
                if !self.running {
                    break;
                }
                let Some(msg) = QUEUE.with(|q| q.borrow_mut().pop_front()) else {
                    break;
                };
                if let Err(e) = self.handle(msg) {
                    dialog::info(null_mut(), "Astra", &e)
                }
            }
            let has_more = QUEUE.with(|queue| {
                let mut messages = queue.borrow_mut();
                // A modal window can allow the queue to grow well beyond a
                // normal dispatch batch. Release the burst buffer once idle.
                if messages.is_empty() && messages.capacity() > 4 * MESSAGE_BATCH {
                    *messages = VecDeque::new();
                }
                !messages.is_empty()
            });
            if has_more {
                unsafe {
                    PostThreadMessageW(GetCurrentThreadId(), WM_APP + 31, 0, 0);
                }
            }
        }
        unsafe {
            KillTimer(null_mut(), timer);
        }
        self.save()?;
        if let Some(s) = &self.store {
            s.close()?;
        }
        self.popup.hide();
        self.banner.take();
        self.capture_pending = None;
        self.live.clear();
        self.servo_tabs.clear();
        self.frames.clear();
        servo_tabs::drain();
        Ok(())
    }
}
fn main() {
    if let Some(status) = cli_info::command() {
        std::process::exit(status);
    }
    if let Some(status) = actions::update_check_command() {
        std::process::exit(status);
    }
    // These standalone hosts need no Astra profile, UI thread or WebView2 runtime.
    if let Some(result) = webrust2_routes::direct() {
        if let Err(error) = result {
            eprintln!("Astra: {error}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = engine::harden_browser_process() {
        dialog::info(null_mut(), "Astra Browser", &error.message());
        std::process::exit(1);
    }
    let stock_servo = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--webrust2");
    let args = if stock_servo {
        None
    } else {
        match Args::parse() {
            Ok(args) => Some(args),
            Err(error) => {
                dialog::info(null_mut(), "Astra Browser", &error);
                return;
            }
        }
    };
    if args.as_ref().is_some_and(|args| args.require_unelevated) {
        if let Err(error) = engine::require_unelevated_browser_process() {
            cli_info::report_error(&error.message());
            std::process::exit(1);
        }
    }
    unsafe {
        // OLE supplies the STA for WebView2 and the native drop targets.
        if OleInitialize(null_mut()) < 0 {
            return;
        }
        let mut private_profile = None;
        let result = (|| {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(windows::core::w!(
                "io.github.fahadarfin.astrabrowser"
            ))
            .map_err(|_| "Unable to set the Astra application identity.")?;
            let Some(args) = args else {
                // No profile, WebView2 environment, or session restore on this path.
                return webrust2::direct().map(|()| None);
            };
            if args.site_app.is_none() {
                frame::register()?;
            }
            let mut profile = profiles::open(args.root.clone(), &args.profile, args.private)?;
            profile.require_unelevated = args.require_unelevated;
            if let Some(origin) = args.site_app.as_deref() {
                return site_apps::run(&profile, origin).map(|()| None);
            }
            if profile.private {
                private_profile = Some(profile.clone());
            }
            let mut app = App::new(args, profile)?;
            app.run()?;
            Ok(app.restart.take())
        })();
        // Queued WebView2 completions can still own a controller or environment.
        // Release them outside the RefCell borrow and discard callbacks during COM teardown.
        QUEUE_CLOSED.set(true);
        drop(QUEUE.with(|q| std::mem::take(&mut *q.borrow_mut())));
        // Drop UI-thread drawing resources while the apartment is still alive.
        ui::release_paint_cache();
        OleUninitialize();
        drop(private_profile);
        let result = result.and_then(|restart| restart.map_or(Ok(()), |restart| restart.launch()));
        if let Err(error) = result {
            dialog::info(null_mut(), "Astra Browser", &error);
            ui::release_paint_cache();
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::{enqueue, Event, Msg};
    use engine::downloads::Warning;
    use engine::security::NavigationBlock::{ExternalApp, UnsafeDestination};
    use std::collections::VecDeque;

    #[test]
    fn queued_external_app_veto_takes_precedence_per_controller() {
        for (first, second) in [
            (ExternalApp, UnsafeDestination),
            (UnsafeDestination, ExternalApp),
        ] {
            let mut messages = VecDeque::new();
            assert!(enqueue(
                &mut messages,
                Msg::Engine(1, Event::NavigationBlocked(7, first)),
            ));
            assert!(!enqueue(
                &mut messages,
                Msg::Engine(1, Event::NavigationBlocked(7, second)),
            ));
            assert!(!enqueue(
                &mut messages,
                Msg::Engine(2, Event::NavigationBlocked(8, UnsafeDestination)),
            ));
            assert!(matches!(
                messages.pop_front(),
                Some(Msg::Engine(1, Event::NavigationBlocked(7, ExternalApp)))
            ));
            assert!(matches!(
                messages.pop_front(),
                Some(Msg::Engine(
                    2,
                    Event::NavigationBlocked(8, UnsafeDestination)
                ))
            ));
            assert!(messages.is_empty());
        }
    }

    #[test]
    fn queued_download_warnings_keep_the_highest_priority_per_controller() {
        for (first, second) in [
            (Warning::Malicious, Warning::ReputationRequired),
            (Warning::ReputationRequired, Warning::Malicious),
        ] {
            let mut messages = VecDeque::new();
            assert!(enqueue(
                &mut messages,
                Msg::Engine(1, Event::DownloadWarning(7, first)),
            ));
            assert!(!enqueue(
                &mut messages,
                Msg::Engine(1, Event::DownloadWarning(7, second)),
            ));
            assert!(!enqueue(
                &mut messages,
                Msg::Engine(2, Event::DownloadWarning(8, Warning::PolicyBlocked)),
            ));
            assert!(matches!(
                messages.pop_front(),
                Some(Msg::Engine(
                    1,
                    Event::DownloadWarning(7, Warning::Malicious)
                ))
            ));
            assert!(matches!(
                messages.pop_front(),
                Some(Msg::Engine(
                    2,
                    Event::DownloadWarning(8, Warning::PolicyBlocked)
                ))
            ));
            assert!(messages.is_empty());
        }
    }
}
