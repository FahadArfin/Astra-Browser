//! WebView2 lives on the shell's COM STA. Creation is asynchronous and all
//! callbacks post to the same UI queue. Only visible tabs need a controller.

mod background_link;
pub mod downloads;
mod drafts;
pub mod eme;
pub mod extensions;
pub mod filter;
pub mod gpu_capabilities;
mod icons;
pub mod image_search;
pub mod image_zoom;
mod launch_policy;
mod lightweight_x;
mod slickdeals;
pub mod x_allocations;
pub mod x_diagnostics;
pub use lightweight_x::is_timeline as is_x_timeline;
pub mod media;
pub mod navigation_history;
mod network_retry;
pub mod notification;
pub mod player;
pub mod player_frame;
pub mod privacy;
pub mod runtime_updates;
pub mod security;
mod sharing;
mod sleep_guard;
pub mod tools;
pub mod transport;
pub mod video_info;
pub mod video_link;

pub use launch_policy::{harden_browser_process, require_unelevated_browser_process};
pub use network_retry::ConnectionFailure;
pub use security::reputation::reputation_checks_required;

use model::{settings::SiteEngine, shortcuts, Action, Settings};
use std::{
    cell::{Cell, RefCell},
    ops::Deref,
    path::Path,
    rc::{Rc, Weak},
    sync::LazyLock,
    time::Instant,
};
use webview2_com::{
    take_pwstr, AcceleratorKeyPressedEventHandler, ContainsFullScreenElementChangedEventHandler,
    ContentLoadingEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DocumentTitleChangedEventHandler, IsDocumentPlayingAudioChangedEventHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, ProcessFailedEventHandler, SourceChangedEventHandler,
};
use windows::{
    core::{Error, Interface, Result, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{E_ACCESSDENIED, E_INVALIDARG, E_POINTER, HWND},
        UI::Input::KeyboardAndMouse::{
            GetKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, VK_CONTROL, VK_ESCAPE,
            VK_MEDIA_PLAY_PAUSE, VK_MENU, VK_SHIFT,
        },
    },
};

/// Must enqueue and return. Avoid re-entering the shell, especially during
/// AcceleratorKeyPressed, while the browser is waiting for a synchronous reply.
pub type SendEvent = Rc<dyn Fn(Event)>;

pub enum Event {
    Ready(Environment),
    Created(u64, View),
    Error(Option<u64>, String),
    Source {
        id: u64,
        url: String,
        /// False only for a confirmed in-document change (e.g. replaceState).
        new_document: bool,
    },
    Title(u64, String),
    /// A WebView2 PNG. Empty bytes remove the previous document's icon.
    Icon(u64, Vec<u8>),
    Loading(u64, bool),
    Complete(u64, bool),
    Audio(u64, bool),
    CaptureRequested(u64),
    BackgroundLink(u64, String, DocumentStamp),
    Popup(u64, String, Option<security::SignInPopup>),
    PopupClosed(u64, u64),
    Notice(u64, notification::Notice),
    NotificationPermission(u64, notification::PermissionRequest),
    Action(u64, Action),
    MediaKey(u64),
    Failed(u64),
    Fullscreen(u64, bool),
    Status(u64, String),
    NavigationBlocked(u64, security::NavigationBlock),
    ExternalAppRequested(u64, security::ExternalAppRequest),
    DownloadStarted(u64),
    DownloadWarning(u64, downloads::Warning),
}

#[derive(Clone)]
pub struct Environment {
    pub raw: ICoreWebView2Environment,
    updates: Rc<runtime_updates::Watch>,
    // Default and AstraPrivate must never share policy, even within one environment.
    preferences: [Rc<ProfilePreferences>; 2],
}

/// A single immutable snapshot per profile, plus live security rules which must
/// take effect even on controllers that fail to update their resource filters.
#[derive(Default)]
struct ProfilePreferences {
    https_only: Cell<bool>,
    password_saving: Cell<bool>,
    general_autofill: Cell<bool>,
    current: RefCell<Rc<PreferenceSnapshot>>,
    sharing: Rc<RefCell<Settings>>,
}

#[derive(Default)]
struct PreferenceSnapshot {
    settings: Settings,
    host_rules: Rc<filter::HostRules>,
}

impl Deref for PreferenceSnapshot {
    type Target = Settings;

    fn deref(&self) -> &Self::Target {
        &self.settings
    }
}

impl ProfilePreferences {
    fn refresh(&self, settings: &Settings) {
        self.https_only.set(settings.https_only);
        let mut sharing = self.sharing.borrow_mut();
        if sharing.blocked_screen_share != settings.blocked_screen_share {
            sharing
                .blocked_screen_share
                .clone_from(&settings.blocked_screen_share);
        }
        let mut current = self.current.borrow_mut();
        let hosts_changed = current.host_rules.rules != settings.blocked_hosts;
        if hosts_changed
            || current.lean_streaming != settings.lean_streaming
            || current.lightweight_x != settings.lightweight_x
            || current.slickdeals_lite != settings.slickdeals_lite
            || current.x_click_to_play != settings.x_click_to_play
            || current.compact_javascript != settings.compact_javascript
            || current.block_ads != settings.block_ads
            || current.block_known_trackers != settings.block_known_trackers
            || current.tracker_exceptions != settings.tracker_exceptions
            || current.tracker_site_exceptions != settings.tracker_site_exceptions
            || current.compatibility_sites != settings.compatibility_sites
            || current.shortcuts != settings.shortcuts
            || current.block_popups != settings.block_popups
            || current.popup_exceptions != settings.popup_exceptions
            || current.tracking != settings.tracking
            || current.site_engines != settings.site_engines
        {
            let host_rules = if hosts_changed {
                Rc::new(filter::HostRules::new(settings.blocked_hosts.clone()))
            } else {
                current.host_rules.clone()
            };
            *current = Rc::new(PreferenceSnapshot {
                settings: Settings {
                    lean_streaming: settings.lean_streaming,
                    lightweight_x: settings.lightweight_x,
                    slickdeals_lite: settings.slickdeals_lite,
                    x_click_to_play: settings.x_click_to_play,
                    compact_javascript: settings.compact_javascript,
                    block_ads: settings.block_ads,
                    block_known_trackers: settings.block_known_trackers,
                    tracker_exceptions: settings.tracker_exceptions.clone(),
                    tracker_site_exceptions: settings.tracker_site_exceptions.clone(),
                    compatibility_sites: settings.compatibility_sites.clone(),
                    shortcuts: settings.shortcuts.clone(),
                    block_popups: settings.block_popups,
                    popup_exceptions: settings.popup_exceptions.clone(),
                    tracking: settings.tracking.clone(),
                    site_engines: settings.site_engines.clone(),
                    ..Settings::default()
                },
                host_rules,
            });
        }
    }
}

// The filter and accelerator callbacks share the controller's last successful
// snapshot. Only the pointer is local to a controller.
type AppliedPreferences = Rc<RefCell<Rc<PreferenceSnapshot>>>;

struct ControllerPreferences {
    profile: Rc<ProfilePreferences>,
    applied: AppliedPreferences,
}

impl ControllerPreferences {
    fn new(profile: Rc<ProfilePreferences>) -> Self {
        let applied = Rc::new(RefCell::new(profile.current.borrow().clone()));
        Self { profile, applied }
    }

    fn update(&self, settings: &Settings, register: impl FnOnce(bool) -> Result<()>) -> Result<()> {
        self.profile.refresh(settings);
        let next = self.profile.current.borrow().clone();
        // Do not borrow through a COM call. Always retry registration, even if
        // another view already published this snapshot to the profile.
        register(filter::enabled(&next))?;
        self.applied.replace(next);
        Ok(())
    }
}

pub struct View {
    pub core: ICoreWebView2,
    pub controller: ICoreWebView2Controller,
    navigation: Rc<Navigation>,
    preferences: ControllerPreferences,
    icons: Option<Rc<icons::Watcher>>,
    filter: Option<Rc<filter::Filter>>,
    screen_share_control: bool,
    capture_permission_observed: bool,
    player_registered: Cell<bool>,
}

impl Drop for View {
    fn drop(&mut self) {
        self.navigation.closed.set(true);
        self.icons = None;
        // Close releases the registered handlers, including on partial setup
        // failure or if the tab was closed before its controller arrived.
        let closed = unsafe { self.controller.Close().is_ok() };
        if let Some(filter) = self.filter.take() {
            filter.controller_closed(closed);
        }
    }
}

/// Start the shared environment for this application's user data directory.
/// The caller initializes COM and runs the ordinary UI message loop.
pub fn initialize(
    dir: &Path,
    extensions: bool,
    compact_js: bool,
    memory_saver: bool,
    send: SendEvent,
) -> Result<()> {
    let folder = HSTRING::from(dir.as_os_str());
    if !dir.is_absolute() || folder.contains(&0) {
        return Err(E_INVALIDARG.into());
    }
    launch_policy::check_inherited_options(dir)?;
    // A process environment override takes priority over the path passed to
    // WebView2. Check before startup, then also verify the effective policy.
    if let Some(path) = std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").filter(|p| !p.is_empty()) {
        check_folder(dir, Path::new(&path))?;
    }
    let expected = dir.to_owned();
    let completed =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, raw| {
            let result = result.and_then(|()| {
                let raw = raw.ok_or(E_POINTER)?;
                let mut path = PWSTR::null();
                unsafe {
                    raw.cast::<ICoreWebView2Environment7>()?
                        .UserDataFolder(&mut path)?
                };
                check_folder(&expected, Path::new(&take_pwstr(path)))?;
                Ok(Environment {
                    updates: Rc::new(runtime_updates::Watch::attach(&raw)),
                    raw,
                    preferences: Default::default(),
                })
            });
            match result {
                Ok(env) => send(Event::Ready(env)),
                Err(err) => send(Event::Error(
                    None,
                    format!("WebView2 startup failed ({err})"),
                )),
            }
            Ok(())
        }));
    // SAFETY: The options are configured before sharing the COM object. Input
    // strings live through the call. WebView2 takes a reference to the callback.
    unsafe {
        let options = CoreWebView2EnvironmentOptions::default();
        options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE);
        options.set_exclusive_user_data_folder_access(true);
        options.set_enable_tracking_prevention(true);
        options.set_are_browser_extensions_enabled(extensions);
        // One fixed, opt-in V8 experiment per environment. Keep inherited
        // options, GPU selection and the process environment under their
        // usual policies. An Evergreen runtime may ignore this request.
        if memory_saver {
            // A single fixed value. Do not accept arbitrary JS switches from
            // URLs or relax the policy for inherited runtime arguments.
            // Let V8 start its own idle reducer earlier after page startup.
            // No forced collections, active-tab suspension or hard heap cap.
            let mut args = r#"--js-flags="--optimize-for-size --memory-saver-mode --gc-memory-reducer-start-delay-ms=5000 --memory-reducer-delay-ms=3000 --flush-baseline-code"#.to_owned();
            // Session-only trial. Defer cold code compilation, preserve JIT and Wasm.
            if std::env::var("ASTRA_COMPACT_CODE_TRIAL").as_deref() == Ok("1") {
                args.push_str(" --max-lazy --regexp-tier-up-ticks=1 --bytecode-old-time=30 --invocation-count-for-maglev=800 --memory-reducer-gc-count=4");
            }
            args.push('"');
            // Development A/B only. Fixed strings, never forward user-supplied switches.
            // The environment is shared by every renderer in this session.
            if std::env::var("ASTRA_COMPACT_CACHE_TRIAL").as_deref() == Ok("1") {
                args.push_str(" --enable-features=CompressParkableStrings --disable-features=LessAggressiveParkableString,MemoryCacheStrongReference,PartitionAllocLargeThreadCacheSize,PartitionAllocLargeEmptySlotSpanRing,PartitionAllocAdjustSizeWhenInForeground");
            }
            // Session-only on compact profiles. Retain the GPU blocklist and
            // fallback paths. The runtime can already have rasterization enabled.
            if std::env::var("ASTRA_GPU_RASTER_TRIAL").as_deref() == Ok("1") {
                args.push_str(" --use-angle=d3d11 --enable-gpu-rasterization");
            }
            options.set_additional_browser_arguments(args);
        } else if compact_js {
            options.set_additional_browser_arguments(launch_policy::COMPACT_JS.to_owned());
        }
        options.set_is_custom_crash_reporting_enabled(true);
        let options: ICoreWebView2EnvironmentOptions = options.into();
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &completed)
    }
}

fn check_folder(expected: &Path, actual: &Path) -> Result<()> {
    if expected != actual {
        return Err(Error::new(
            E_ACCESSDENIED,
            "WebView2 data folder was redirected",
        ));
    }
    Ok(())
}

impl Environment {
    /// Use the regular profile's consent for future and pending controllers.
    pub fn set_password_saving_preference(&self, enabled: bool) {
        self.preferences[0].password_saving.set(enabled);
    }

    /// The current process policy for the regular profile.
    pub fn password_saving_preference(&self) -> bool {
        self.preferences[0].password_saving.get()
    }

    /// Use the regular profile's consent for future and pending controllers.
    pub fn set_general_autofill_preference(&self, enabled: bool) {
        self.preferences[0].general_autofill.set(enabled);
    }

    /// The current process policy for the regular profile.
    pub fn general_autofill_preference(&self) -> bool {
        self.preferences[0].general_autofill.get()
    }

    /// Keep already pending controller creations current even without a live view.
    pub fn refresh_preferences(&self, private: bool, settings: &Settings) {
        self.preferences[usize::from(private)].refresh(settings);
    }

    /// Start a single hidden controller. The shell chooses its bounds and
    /// visibility after reconciling Created with the current tab selection.
    pub fn create(
        &self,
        hwnd: isize,
        id: u64,
        private: bool,
        settings: &Settings,
        send: SendEvent,
    ) -> Result<()> {
        self.create_scoped(hwnd, id, private, settings, None, send)
    }

    /// Create a normal website controller bound to one installed origin.
    pub fn create_site_app(&self, hwnd: isize, origin: &str, send: SendEvent) -> Result<()> {
        let scope = model::navigation::site_app_origin(origin)
            .filter(|scope| scope == origin)
            .ok_or(E_INVALIDARG)?;
        self.create_scoped(hwnd, 1, false, &Settings::default(), Some(scope), send)
    }

    fn create_scoped(
        &self,
        hwnd: isize,
        id: u64,
        private: bool,
        settings: &Settings,
        site_app_origin: Option<String>,
        send: SendEvent,
    ) -> Result<()> {
        let preferences = self.preferences[usize::from(private)].clone();
        preferences.refresh(settings);
        let completed = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                let result = result
                    .inspect_err(|_| {
                        // No View will take ownership on a failed completion.
                        if let Some(controller) = &controller {
                            let _ = unsafe { controller.Close() };
                        }
                    })
                    .and_then(|()| {
                        View::configure(
                            controller.ok_or(E_POINTER)?,
                            id,
                            private,
                            preferences,
                            site_app_origin,
                            send.clone(),
                        )
                    });
                match result {
                    Ok(view) => send(Event::Created(id, view)),
                    Err(err) => send(Event::Error(
                        Some(id),
                        format!("WebView2 tab setup failed ({err})"),
                    )),
                }
                Ok(())
            },
        ));
        // No fallback to a regular controller when InPrivate is unavailable.
        unsafe {
            let env = self.raw.cast::<ICoreWebView2Environment10>()?;
            let options = env.CreateCoreWebView2ControllerOptions()?;
            let name = HSTRING::from(privacy::profile_name(private));
            options.SetProfileName(&name)?;
            options.SetIsInPrivateModeEnabled(private)?;
            env.CreateCoreWebView2ControllerWithOptions(HWND(hwnd as *mut _), &options, &completed)
        }
    }
}

impl View {
    /// Open an address with a fresh GET eligible for limited connectivity recovery.
    pub fn navigate_address(&self, url: &str) -> Result<()> {
        self.navigation.network_retry.borrow_mut().prepare(url);
        let result = unsafe { self.core.Navigate(&HSTRING::from(url)) };
        if result.is_err() {
            self.cancel_network_retry();
        }
        result
    }

    /// Permit a cached restoration preview only for the first exact,
    /// nonredirected navigation on this new controller.
    pub fn watch_restored_navigation(
        &self,
        expected: Weak<String>,
        visible: Weak<Cell<bool>>,
        invalidate: impl Fn() + 'static,
    ) -> Result<()> {
        let started = Cell::new(false);
        let handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let Some(flag) = visible.upgrade().filter(|flag| flag.get()) else {
                return Ok(());
            };
            let Some(expected) = expected.upgrade() else {
                return Ok(());
            };
            let matches = !started.replace(true)
                && args.is_some_and(|args| unsafe {
                    let mut redirected = BOOL::default();
                    let mut canceled = BOOL::default();
                    args.IsRedirected(&mut redirected).is_ok()
                        && !redirected.as_bool()
                        && args.Cancel(&mut canceled).is_ok()
                        && !canceled.as_bool()
                        && read_page_text(|out| args.Uri(out), String::from_utf16_lossy)
                            .is_ok_and(|url| url == expected.as_str())
                });
            if !matches {
                flag.set(false);
                invalidate();
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { self.core.add_NavigationStarting(&handler, &mut token) }
    }

    pub fn cancel_network_retry(&self) {
        self.navigation
            .network_retry
            .replace(network_retry::Retry::default());
    }

    /// Return a network diagnosis for the current top-level error document.
    pub fn connection_failure(&self) -> Option<ConnectionFailure> {
        self.navigation.connection_failure()
    }

    pub fn network_retry_ready(&self, now: Instant, resumed: Option<Instant>) -> bool {
        let navigation = &self.navigation;
        !navigation.closed.get()
            && navigation.pending.get().is_none()
            && !navigation.committed_content.get()
            && navigation
                .network_retry
                .borrow()
                .ready(navigation.revision.get(), now, resumed)
    }

    /// Consume the ticket before entering WebView2. Always use a fresh GET.
    pub fn retry_network_navigation(&self, now: Instant, resumed: Option<Instant>) {
        if !self.network_retry_ready(now, resumed) {
            return;
        }
        let url = self.navigation.network_retry.borrow_mut().take();
        if let Some(url) = url {
            let _ = unsafe { self.core.Navigate(&HSTRING::from(url)) };
        }
    }

    /// Provision an app-owned media page before the first explicit navigation.
    /// A normal tab can receive a player URL through the address bar or history.
    /// Never send such a URL to the network when registration fails.
    pub fn prepare_player(&self, destination: &str) -> Result<()> {
        if !self.player_registered.get() && model::player::local(destination).is_some() {
            player::install(&self.core)?;
            self.player_registered.set(true);
        }
        Ok(())
    }

    pub fn set_parent_window(&self, parent: HWND) -> Result<()> {
        // Invalidate menus on both sides of the COM call, which can reenter the STA.
        let placement = &self.navigation.link_menu_placement;
        placement.set(placement.get().wrapping_add(1));
        let result = unsafe { self.controller.SetParentWindow(parent) };
        placement.set(placement.get().wrapping_add(1));
        result
    }

    pub fn activity_clock(&self) -> ActivityClock {
        ActivityClock(Rc::downgrade(&self.navigation))
    }

    pub fn observe_activity(&self) {
        self.navigation.observe_activity();
    }

    /// Restore an evicted favicon through the already loaded WebView.
    pub fn refresh_favicon(&self) {
        if let Some(icons) = &self.icons {
            icons.refresh_evicted();
        }
    }

    /// Track the document through native dialogs, which can pump COM callbacks
    /// before the shell processes its queued navigation events.
    pub fn document_stamp(&self) -> Option<DocumentStamp> {
        self.navigation.stamp(false)
    }

    /// Read the top-level source of a committed document, including while
    /// its subresources are still loading. A provisional or error page
    /// cannot provide this stamp.
    pub fn committed_document_source(&self) -> Option<(String, DocumentStamp)> {
        let document = self.navigation.stamp(true)?;
        let source =
            unsafe { read_page_text(|out| self.core.Source(out), String::from_utf16_lossy) }
                .ok()?;
        document.is_current().then_some((source, document))
    }

    /// Recheck the runtime's fullscreen state when applying a queued entry event.
    pub fn has_fullscreen_element(&self) -> bool {
        let mut active = BOOL::default();
        unsafe { self.core.ContainsFullScreenElement(&mut active) }.is_ok() && active.as_bool()
    }

    /// Bind a fresh stamp to a source already reflected in the shell.
    pub fn document_stamp_for_source(&self, expected: &str) -> Option<DocumentStamp> {
        let document = self.document_stamp()?;
        let source =
            unsafe { read_page_text(|out| self.core.Source(out), String::from_utf16_lossy) }
                .ok()?;
        (source == expected && document.is_current()).then_some(document)
    }

    /// True only if this controller registered the native screen capture handler.
    pub fn screen_share_control_available(&self) -> bool {
        self.screen_share_control
    }

    /// The chooser may be open or an admitted request may still be sharing.
    pub fn may_be_sharing_screen(&self) -> bool {
        self.navigation.display_share_requested.get()
    }

    /// An unobservable or potentially active capture blocks lifecycle changes.
    pub fn capture_blocks_reclaim(&self) -> bool {
        !self.screen_share_control
            || !self.capture_permission_observed
            || self.may_be_sharing_screen()
            || self.navigation.device_capture_requested.get()
    }

    /// Update the native color-scheme preference for every view in this profile.
    pub fn update_page_theme(&self, dark: bool) -> Result<()> {
        let preferred = if dark {
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
        } else {
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT
        };
        unsafe {
            let profile = self.core.cast::<ICoreWebView2_13>()?.Profile()?;
            let mut current = COREWEBVIEW2_PREFERRED_COLOR_SCHEME::default();
            if profile.PreferredColorScheme(&mut current).is_ok() && current == preferred {
                return Ok(());
            }
            profile.SetPreferredColorScheme(preferred)
        }
    }

    /// Update this controller's registration independently of the other views.
    pub fn skipped_artwork(&self) -> u64 {
        self.filter
            .as_ref()
            .map_or(0, |filter| filter.skipped_artwork())
    }

    pub fn update_preferences(&self, settings: &Settings) -> Result<()> {
        let updated = self.preferences.update(settings, |enabled| {
            if let Some(filter) = &self.filter {
                filter.update(enabled, settings.lean_streaming, settings.lightweight_x)?;
            }
            Ok(())
        });
        let settings = self.preferences.profile.current.borrow().clone();
        self.navigation
            .lightweight_x
            .sync_document(&self.core, &settings);
        updated
    }

    fn configure(
        controller: ICoreWebView2Controller,
        id: u64,
        private: bool,
        preferences: Rc<ProfilePreferences>,
        site_app_origin: Option<String>,
        send: SendEvent,
    ) -> Result<Self> {
        let core = unsafe {
            controller.CoreWebView2().inspect_err(|_| {
                let _ = controller.Close();
            })?
        };
        // Read the current policy at completion. Pending creates may finish in
        // any order and must never restore an earlier snapshot.
        let preferences = ControllerPreferences::new(preferences);
        let settings = preferences.applied.borrow().clone();
        let mut view = Self {
            core,
            controller,
            navigation: Rc::new(Navigation::default()),
            preferences,
            icons: None,
            filter: None,
            screen_share_control: false,
            capture_permission_observed: false,
            player_registered: Cell::new(false),
        };
        let profile = unsafe {
            view.controller.SetIsVisible(false)?;
            launch_policy::check_broker(&view.core)?;
            // Verify the effective profile before writing profile-wide settings.
            privacy::checked_profile(&view.core, private)?
        };
        sleep_guard::install(&view.core);
        drafts::install(&view.core);
        // Register policy first so our navigation listener sees cancellations.
        security::install(
            &view.core,
            id,
            private,
            view.preferences.profile.clone(),
            view.navigation.clone(),
            site_app_origin,
            send.clone(),
        )?;
        privacy::set_tracking(&view.core, &settings.tracking)?;
        downloads::install(&view.core, id, private, send.clone())?;
        let _ = background_link::install(
            &view.core,
            id,
            &view.navigation,
            view.preferences.profile.clone(),
            send.clone(),
        );
        // WebView2 does not display a built-in notification permission prompt.
        // Offer our prompt only when the host can display the resulting notices.
        if notification::install(&view.core, id, view.navigation.clone(), send.clone()).is_ok()
            && !private
        {
            let _ = notification::install_permission_prompt(
                &view.core,
                id,
                view.navigation.clone(),
                send.clone(),
            );
        }
        // An unavailable icon must never prevent a page from opening.
        view.icons = icons::watch(&view.core, id, send.clone()).ok();
        view.navigation_events(id, send.clone())?;
        view.content_events(id, send.clone())?;
        let capture_requested = {
            let send = send.clone();
            move || send(Event::CaptureRequested(id))
        };
        view.capture_permission_observed = sharing::install_device_observer(
            &view.core,
            view.navigation.clone(),
            capture_requested.clone(),
        )
        .is_ok();
        view.screen_share_control = sharing::install(
            &view.core,
            view.preferences.profile.sharing.clone(),
            view.navigation.clone(),
            capture_requested,
        )
        .is_ok();
        view.filter = Some(filter::install(
            &view.core,
            &profile,
            private,
            view.preferences.applied.clone(),
            view.preferences.profile.clone(),
            view.navigation.clone(),
        )?);
        view.accelerators(id, send)?;
        Ok(view)
    }

    fn navigation_events(&self, id: u64, send: SendEvent) -> Result<()> {
        let policy = self.preferences.profile.clone();
        let x_source_policy = policy.clone();
        let x_content_policy = policy.clone();
        let x_complete_policy = policy.clone();
        let pending = self.navigation.clone();
        let started = pending.clone();
        let source_navigation = pending.clone();
        let capture_navigation = pending.clone();
        let loading = send.clone();
        let source = send.clone();
        let document_icon = self.icons.as_ref().map(Rc::downgrade).unwrap_or_default();
        let completed_icon = document_icon.clone();
        let last_engine_notice = Cell::new(None::<Instant>);
        let mut token = 0;
        // Event senders are borrowed for each invocation. Handlers never hold
        // references back to their WebView, avoiding a COM reference cycle.
        unsafe {
            self.core.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                    let args = args.ok_or(E_POINTER)?;
                    // Redirects share navigation IDs, so check each destination
                    // before tracking progress. Never replay a blocked request.
                    if policy.https_only.get() {
                        let destination =
                            read_page_text(|out| args.Uri(out), String::from_utf16_lossy);
                        if !destination.is_ok_and(|url| {
                            model::navigation::allowed_in_https_only(&url)
                                || started.checkout_start.borrow().allows_blank(&url)
                        }) {
                            started
                                .network_retry
                                .replace(network_retry::Retry::default());
                            args.SetCancel(true)?;
                            let mut nav = 0;
                            if args.NavigationId(&mut nav).is_ok() {
                                started.finish(nav, false, None);
                            }
                            if started.pending.get().is_none() {
                                loading(Event::Loading(id, false));
                            }
                            loading(Event::Status(
                                id,
                                "HTTPS-only mode blocked this navigation".into(),
                            ));
                            return Ok(());
                        }
                    }
                    let mut nav = 0;
                    let mut canceled = BOOL::default();
                    args.NavigationId(&mut nav)?;
                    args.Cancel(&mut canceled)?;
                    let has_site_rules = !policy.current.borrow().site_engines.is_empty();
                    let force_servo = !canceled.as_bool()
                        && has_site_rules
                        && read_page_text(|out| args.Uri(out), String::from_utf16_lossy).is_ok_and(
                            |url| {
                                policy.current.borrow().site_engine(&url) == SiteEngine::ForceServo
                            },
                        );
                    if force_servo {
                        // WebView2 does not expose the request method here. A user
                        // gesture can submit a form, so leave cross-engine launches
                        // to the browser's address and new-tab entry points.
                        args.SetCancel(true)
                            .and_then(|()| {
                                args.Cancel(&mut canceled)?;
                                if canceled.as_bool() {
                                    Ok(())
                                } else {
                                    Err(E_ACCESSDENIED.into())
                                }
                            })
                            .inspect_err(|_| {
                                if let Some(view) = sender {
                                    let _ = view.Stop();
                                }
                                loading(Event::Failed(id));
                            })?;
                        if last_engine_notice
                            .get()
                            .is_none_or(|at| at.elapsed().as_secs() >= 1)
                        {
                            last_engine_notice.set(Some(Instant::now()));
                            loading(Event::NavigationBlocked(
                                id,
                                security::NavigationBlock::ForceServo,
                            ));
                        }
                    }
                    let fresh_address = if !canceled.as_bool()
                        && started.network_retry.borrow().awaiting_start()
                    {
                        let mut redirected = BOOL::default();
                        let mut kind = COREWEBVIEW2_NAVIGATION_KIND::default();
                        (args.IsRedirected(&mut redirected).is_ok()
                            && !redirected.as_bool()
                            && args
                                .cast::<ICoreWebView2NavigationStartingEventArgs3>()
                                .is_ok_and(|args| args.NavigationKind(&mut kind).is_ok())
                            && kind == COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT)
                            .then(|| read_page_text(|out| args.Uri(out), String::from_utf16_lossy))
                            .and_then(Result::ok)
                    } else {
                        None
                    };
                    started
                        .network_retry
                        .borrow_mut()
                        .start(nav, fresh_address.as_deref());
                    if let Some(busy) = started.start(nav, canceled.as_bool()) {
                        loading(Event::Loading(id, busy));
                    } else if force_servo && started.pending.get().is_none() {
                        loading(Event::Loading(id, false));
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let lite_policy = self.preferences.profile.clone();
            slickdeals::install(&self.core, move |url| {
                slickdeals::eligible(url, &lite_policy.current.borrow())
            })?;
            self.core.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |sender, args| {
                    source_navigation.advance_revision();
                    let mut changed = BOOL::default();
                    let new_document = args.is_none_or(|a| a.IsNewDocument(&mut changed).is_err())
                        || changed.as_bool();
                    if new_document {
                        if let Some(icons) = document_icon.upgrade() {
                            icons.clear();
                        }
                    }
                    let sender = sender.ok_or(E_POINTER)?;
                    let url = read_page_text(|out| sender.Source(out), String::from_utf16_lossy)?;
                    if !new_document {
                        let settings = x_source_policy.current.borrow().clone();
                        source_navigation
                            .lightweight_x
                            .sync_source(&sender, &url, &settings);
                    }
                    source(Event::Source {
                        id,
                        url,
                        new_document,
                    });
                    Ok(())
                })),
                &mut token,
            )?;
            // ContentLoading is for replacement documents, including reloads.
            // If it is unavailable, keep the capture veto until the view closes.
            let _ = self.core.add_ContentLoading(
                &ContentLoadingEventHandler::create(Box::new(move |sender, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut nav = 0;
                    args.NavigationId(&mut nav)?;
                    let mut error_page = BOOL::default();
                    let error_page = args
                        .IsErrorPage(&mut error_page)
                        .is_ok()
                        .then(|| error_page.as_bool());
                    capture_navigation.content_loading(nav, error_page);
                    capture_navigation
                        .network_retry
                        .borrow_mut()
                        .content_loading(nav, error_page == Some(true));
                    if error_page == Some(false) && capture_navigation.pending.get() == Some(nav) {
                        if let Some(sender) = sender {
                            let settings = x_content_policy.current.borrow().clone();
                            capture_navigation
                                .lightweight_x
                                .sync_document(&sender, &settings);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
            self.core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut nav = 0;
                    args.NavigationId(&mut nav)?;
                    if pending.pending.get() != Some(nav) {
                        return Ok(());
                    }
                    let mut success = BOOL::default();
                    let status = args.IsSuccess(&mut success);
                    let mut error = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                    let error_status = (status.is_ok() && !success.as_bool())
                        .then(|| args.WebErrorStatus(&mut error));
                    let observed_error = error_status
                        .as_ref()
                        .is_some_and(Result::is_ok)
                        .then_some(error);
                    if !pending.finish(nav, status.is_ok() && success.as_bool(), observed_error) {
                        return Ok(());
                    }
                    pending.network_retry.borrow_mut().complete(
                        nav,
                        observed_error,
                        pending.revision.get(),
                        Instant::now(),
                    );
                    send(Event::Loading(id, false));
                    status?;
                    if let Some(status) = error_status {
                        status?;
                        if error == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                            return Ok(());
                        }
                    }
                    send(Event::Complete(id, success.as_bool()));
                    if success.as_bool() {
                        // An early ContentLoading script may race a restored page.
                        // Reconcile the committed route without resetting existing players.
                        let settings = x_complete_policy.current.borrow().clone();
                        if let Some(core) = sender.filter(|_| settings.lightweight_x) {
                            if let Ok(source) =
                                read_page_text(|out| core.Source(out), String::from_utf16_lossy)
                            {
                                if model::navigation::web_url(&source)
                                    .as_ref()
                                    .is_some_and(is_x_timeline)
                                {
                                    pending.lightweight_x.sync_source(&core, &source, &settings);
                                }
                            }
                        }
                        if let Some(icons) = completed_icon.upgrade() {
                            icons.refresh_if_missing();
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        Ok(())
    }

    fn content_events(&self, id: u64, send: SendEvent) -> Result<()> {
        let title = send.clone();
        let audio = send.clone();
        let activity = self.navigation.clone();
        let failed_navigation = self.navigation.clone();
        let fullscreen = send.clone();
        let mut token = 0;
        unsafe {
            self.core.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                    let text = read_page_text(
                        |out| sender.ok_or(E_POINTER)?.DocumentTitle(out),
                        tab_title,
                    )?;
                    title(Event::Title(id, text));
                    Ok(())
                })),
                &mut token,
            )?;
            self.core
                .cast::<ICoreWebView2_8>()?
                .add_IsDocumentPlayingAudioChanged(
                    &IsDocumentPlayingAudioChangedEventHandler::create(Box::new(
                        move |sender, _| {
                            let mut playing = BOOL::default();
                            sender
                                .ok_or(E_POINTER)?
                                .cast::<ICoreWebView2_8>()?
                                .IsDocumentPlayingAudio(&mut playing)?;
                            activity.observe_activity();
                            audio(Event::Audio(id, playing.as_bool()));
                            Ok(())
                        },
                    )),
                    &mut token,
                )?;
            self.core.add_ContainsFullScreenElementChanged(
                &ContainsFullScreenElementChangedEventHandler::create(Box::new(
                    move |sender, _| {
                        let mut active = BOOL::default();
                        sender
                            .ok_or(E_POINTER)?
                            .ContainsFullScreenElement(&mut active)?;
                        fullscreen(Event::Fullscreen(id, active.as_bool()));
                        Ok(())
                    },
                )),
                &mut token,
            )?;
            self.core.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    args.ok_or(E_POINTER)?.ProcessFailedKind(&mut kind)?;
                    match kind {
                        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                        | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => {
                            failed_navigation
                                .network_retry
                                .replace(network_retry::Retry::default());
                            send(Event::Failed(id));
                        }
                        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => {
                            send(Event::Status(id, "Page is not responding".into()));
                        }
                        // WebView2 can recover GPU, utility and subframe
                        // failures without replacing the entire page.
                        _ => {}
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        Ok(())
    }

    fn accelerators(&self, id: u64, send: SendEvent) -> Result<()> {
        let keys = self.preferences.applied.clone();
        let mut token = 0;
        unsafe {
            self.controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                    args.KeyEventKind(&mut kind)?;
                    if !matches!(
                        kind,
                        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                            | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                    ) {
                        return Ok(());
                    }
                    let mut vk = 0;
                    args.VirtualKey(&mut vk)?;
                    let ctrl = GetKeyState(VK_CONTROL.0.into()) < 0;
                    let shift = GetKeyState(VK_SHIFT.0.into()) < 0;
                    let alt = GetKeyState(VK_MENU.0.into()) < 0;
                    let (handling, action) = {
                        let Ok(keys) = keys.try_borrow() else {
                            return Ok(());
                        };
                        key_binding(vk, ctrl, shift, alt, &keys)
                    };
                    if handling == KeyHandling::Consume && !ctrl && !alt && is_dead_key(&args, vk) {
                        return Ok(());
                    }
                    match handling {
                        KeyHandling::Pass => {}
                        KeyHandling::Consume => args.SetHandled(true)?,
                        KeyHandling::PassWithoutBrowserAccelerator => {
                            // Disable only the browser feature. The original key event can
                            // continue to WebView2 input without invoking a browser command.
                            let released = args
                                .cast::<ICoreWebView2AcceleratorKeyPressedEventArgs2>()
                                .is_ok_and(|args| {
                                    args.SetIsBrowserAcceleratorKeyEnabled(false).is_ok()
                                });
                            if !released {
                                args.SetHandled(true)?;
                            }
                        }
                    }
                    if let Some(action) = action {
                        let mut key = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                        args.PhysicalKeyStatus(&mut key)?;
                        if !key.WasKeyDown.as_bool()
                            || matches!(
                                action,
                                Action::ZoomIn
                                    | Action::ZoomOut
                                    | Action::NextTab
                                    | Action::PrevTab
                            )
                        {
                            if vk == u32::from(VK_MEDIA_PLAY_PAUSE.0) && action == Action::PlayPause
                            {
                                send(Event::MediaKey(id));
                            } else {
                                send(Event::Action(id, action));
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyHandling {
    Pass,
    Consume,
    PassWithoutBrowserAccelerator,
}

fn is_dead_key(args: &ICoreWebView2AcceleratorKeyPressedEventArgs, vk: u32) -> bool {
    unsafe {
        let mut state = [0; 256];
        let mut key = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
        if GetKeyboardState(&mut state).is_err() || args.PhysicalKeyStatus(&mut key).is_err() {
            return false;
        }
        let mut text = [0; 8];
        // Leave the keyboard state intact for WebView2's own translation.
        const PRESERVE_KEYBOARD_STATE: u32 = 1 << 2;
        ToUnicodeEx(
            vk,
            key.ScanCode,
            &state,
            &mut text,
            PRESERVE_KEYBOARD_STATE,
            Some(GetKeyboardLayout(0)),
        ) < 0
    }
}

fn key_binding(
    vk: u32,
    ctrl: bool,
    shift: bool,
    alt: bool,
    keys: &Settings,
) -> (KeyHandling, Option<Action>) {
    static DEFAULTS: LazyLock<Settings> = LazyLock::new(Settings::default);
    let action = shortcuts::lookup(vk, ctrl, shift, alt, keys);
    // Let unmodified Escape reach HTML fullscreen, IMEs and page menus.
    if vk == u32::from(VK_ESCAPE.0)
        && !(ctrl || shift || alt)
        && matches!(action, Some(Action::Escape) | None)
    {
        return (KeyHandling::Pass, action);
    }
    if action.is_some() {
        return (KeyHandling::Consume, action);
    }
    if keys.shortcuts.is_empty() {
        return (KeyHandling::Pass, None);
    }
    // A former Astra chord belongs to page input, with any equivalent
    // built-in WebView2 browser command suppressed (e.g. F5 or Ctrl+F).
    let handling = if shortcuts::lookup(vk, ctrl, shift, alt, &DEFAULTS).is_some() {
        KeyHandling::PassWithoutBrowserAccelerator
    } else {
        KeyHandling::Pass
    };
    (handling, None)
}

/// Redirects reuse their navigation ID. A new navigation can start before
/// completion of the old one, which must not stop the newer loading indicator.
#[derive(Default)]
struct Navigation {
    link_menu_placement: Cell<u64>,
    checkout_start: RefCell<security::CheckoutStart>,
    network_retry: RefCell<network_retry::Retry>,
    lightweight_x: lightweight_x::Mode,
    pending: Cell<Option<u64>>,
    committed_content: Cell<bool>,
    error_document: Cell<bool>,
    connection_failure: Cell<Option<(u64, ConnectionFailure)>>,
    revision: Cell<u64>,
    closed: Cell<bool>,
    display_share_requested: Cell<bool>,
    device_capture_requested: Cell<bool>,
    last_activity: Cell<Option<Instant>>,
}

/// Observed activity remains readable while a native modal dialog pumps WebView2 callbacks.
pub struct ActivityClock(Weak<Navigation>);

impl ActivityClock {
    fn live_navigation(&self) -> Option<Rc<Navigation>> {
        self.0
            .upgrade()
            .filter(|navigation| !navigation.closed.get())
    }

    pub fn last_observed(&self) -> Option<Instant> {
        self.live_navigation()?.last_activity.get()
    }

    /// Record a confirmed playback sample for the lifetime of this view.
    pub fn observe_playback(&self) -> Option<Instant> {
        Some(self.live_navigation()?.observe_activity())
    }
}

#[derive(Clone)]
pub struct DocumentStamp {
    navigation: Weak<Navigation>,
    revision: u64,
    committed: bool,
}

impl DocumentStamp {
    pub fn is_current(&self) -> bool {
        self.navigation.upgrade().is_some_and(|navigation| {
            !navigation.closed.get()
                && navigation.revision.get() == self.revision
                && if self.committed {
                    navigation.committed_content.get()
                } else {
                    navigation.pending.get().is_none()
                }
        })
    }
}

impl Navigation {
    fn observe_activity(&self) -> Instant {
        let now = Instant::now();
        self.last_activity.set(Some(now));
        now
    }

    fn stamp(self: &Rc<Self>, committed: bool) -> Option<DocumentStamp> {
        let document = DocumentStamp {
            navigation: Rc::downgrade(self),
            revision: self.revision.get(),
            committed,
        };
        document.is_current().then_some(document)
    }

    fn advance_revision(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn start(&self, id: u64, canceled: bool) -> Option<bool> {
        if canceled {
            return self.finish(id, false, None).then_some(false);
        }
        let changed = self.pending.replace(Some(id)) != Some(id);
        if changed {
            self.committed_content.set(false);
            self.error_document.set(false);
            self.advance_revision();
            self.observe_activity();
        }
        changed.then_some(true)
    }

    fn content_loading(&self, id: u64, error_page: Option<bool>) {
        if self.pending.get() == Some(id) {
            self.display_share_requested.set(false);
            self.device_capture_requested.set(false);
            self.committed_content.set(error_page == Some(false));
            self.error_document.set(error_page == Some(true));
        }
    }

    fn finish(&self, id: u64, success: bool, error: Option<COREWEBVIEW2_WEB_ERROR_STATUS>) -> bool {
        if self.pending.get() != Some(id) {
            return false;
        }
        self.pending.set(None);
        let error_document = self.error_document.replace(false);
        let failure = if !success && error_document {
            error.and_then(ConnectionFailure::from_status)
        } else {
            None
        };
        self.connection_failure
            .set(failure.map(|failure| (self.revision.get(), failure)));
        if success {
            self.observe_activity();
        } else {
            self.committed_content.set(false);
        }
        true
    }

    fn connection_failure(&self) -> Option<ConnectionFailure> {
        let (revision, failure) = self.connection_failure.get()?;
        (!self.closed.get() && self.pending.get().is_none() && revision == self.revision.get())
            .then_some(failure)
    }
}

// Consume the runtime's buffer directly. take_pwstr goes through Display,
// allocating a second full string on each history and title update.
// SAFETY: read must be a WebView2 string getter returning a null pointer
// or a NUL-terminated CoTaskMem allocation, including on failure.
unsafe fn read_page_text(
    read: impl FnOnce(&mut PWSTR) -> Result<()>,
    decode: impl FnOnce(&[u16]) -> String,
) -> Result<String> {
    let mut raw = PWSTR::null();
    let result = read(&mut raw);
    let owned = webview2_com::CoTaskMemPWSTR::from(raw);
    result?;
    let borrowed = owned.as_ref();
    let text = borrowed.as_pcwstr();
    if text.is_null() {
        return Ok(String::new());
    }
    Ok(decode(unsafe { text.as_wide() }))
}

fn tab_title(text: &[u16]) -> String {
    char::decode_utf16(text.iter().copied())
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(512)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_policies_are_live_even_if_filter_registration_fails() {
        let url = "https://site.example/";
        let profiles: [Rc<ProfilePreferences>; 2] = Default::default();
        let first = ControllerPreferences::new(profiles[0].clone());
        let second = ControllerPreferences::new(profiles[0].clone());
        let mut settings = Settings {
            https_only: true,
            ..Settings::default()
        };
        assert!(settings.set_site_engine(url, SiteEngine::ForceServo));
        assert!(first
            .update(&settings, |_| Err(E_ACCESSDENIED.into()))
            .is_err());
        assert!(second.profile.https_only.get());
        assert!(!profiles[1].https_only.get());
        assert_eq!(
            second.profile.current.borrow().site_engine(url),
            SiteEngine::ForceServo
        );
        assert_eq!(
            profiles[1].current.borrow().site_engine(url),
            SiteEngine::Auto
        );
        second.update(&Settings::default(), |_| Ok(())).unwrap();
        assert!(!first.profile.https_only.get());
        assert_eq!(
            first.profile.current.borrow().site_engine(url),
            SiteEngine::Auto
        );
    }

    #[test]
    fn pending_and_live_controllers_share_only_profile_policy() {
        let profiles: [Rc<ProfilePreferences>; 2] = Default::default();
        let mut settings = Settings::default();
        settings.zoom.insert("https://zoom.example".into(), 2.0);
        settings.muted_sites.insert("https://muted.example".into());
        settings.blocked_hosts = vec!["blocked.example".into()].into();
        settings
            .compatibility_sites
            .insert("https://site.example".into());
        settings
            .shortcuts
            .insert("Reload".into(), "Disabled".into());
        settings
            .blocked_screen_share
            .insert("https://meeting.example".into());
        let pending = profiles[0].clone();
        pending.refresh(&settings);
        let first = ControllerPreferences::new(profiles[0].clone());
        settings.zoom.clear();
        profiles[0].refresh(&settings);
        let second = ControllerPreferences::new(profiles[0].clone());
        let initial = first.applied.borrow().clone();
        assert!(Rc::ptr_eq(&initial, &second.applied.borrow()));
        assert!(initial.zoom.is_empty() && initial.muted_sites.is_empty());
        assert!(initial.blocked_screen_share.is_empty());
        assert_eq!(initial.shortcuts, settings.shortcuts);
        assert!(std::sync::Arc::ptr_eq(
            &initial.host_rules.rules,
            &settings.blocked_hosts,
        ));
        assert_eq!(
            profiles[0].sharing.borrow().blocked_screen_share,
            settings.blocked_screen_share
        );
        assert!(profiles[1].sharing.borrow().blocked_screen_share.is_empty());
        assert!(profiles[1].current.borrow().host_rules.rules.is_empty());
        assert!(initial.compatibility_mode("https://site.example/page"));
        assert!(!profiles[1]
            .current
            .borrow()
            .compatibility_mode("https://site.example"));

        settings.tracking = "strict".into();
        settings.block_popups = false;
        first.update(&settings, |_| Ok(())).unwrap();
        let late = ControllerPreferences::new(pending);
        let current = late.applied.borrow();
        assert!(Rc::ptr_eq(&current, &first.applied.borrow()));
        assert_eq!(current.tracking, "strict");
        assert!(!current.block_popups);
    }

    #[test]
    fn failed_filter_update_keeps_local_rules_and_applies_sharing_immediately() {
        let profile = Rc::new(ProfilePreferences::default());
        let mut settings = Settings {
            blocked_hosts: vec!["blocked.example".into()].into(),
            compatibility_sites: ["https://site.example".into()].into(),
            ..Settings::default()
        };
        profile.refresh(&settings);
        let first = ControllerPreferences::new(profile.clone());
        let second = ControllerPreferences::new(profile.clone());
        settings.blocked_hosts = Default::default();
        settings.compatibility_sites.clear();
        settings
            .shortcuts
            .insert("Reload".into(), "Disabled".into());
        settings
            .blocked_screen_share
            .insert("https://meeting.example".into());
        assert!(first
            .update(&settings, |enabled| {
                assert!(!enabled);
                assert_eq!(
                    profile.sharing.borrow().blocked_screen_share,
                    settings.blocked_screen_share
                );
                Err(E_ACCESSDENIED.into())
            })
            .is_err());
        second.update(&settings, |_| Ok(())).unwrap();
        assert_eq!(
            first.applied.borrow().host_rules.rules.as_ref(),
            ["blocked.example"]
        );
        assert!(!profile
            .current
            .borrow()
            .compatibility_mode("https://site.example"));
        assert!(second.applied.borrow().host_rules.rules.is_empty());
        let reload = |view: &ControllerPreferences| {
            key_binding(0x74, false, false, false, &view.applied.borrow())
        };
        assert_eq!(reload(&first), (KeyHandling::Consume, Some(Action::Reload)));
        assert_eq!(
            reload(&second),
            (KeyHandling::PassWithoutBrowserAccelerator, None)
        );
        first.update(&settings, |_| Ok(())).unwrap();
        assert!(Rc::ptr_eq(
            &first.applied.borrow(),
            &second.applied.borrow()
        ));
    }

    #[test]
    fn refuse_redirected_profile_storage() {
        let dir = Path::new(r"C:\Astra\private\session-1\WebView2");
        assert!(check_folder(dir, dir).is_ok());
        assert!(check_folder(dir, Path::new(r"C:\Astra\profiles\Default\WebView2")).is_err());
        assert!(check_folder(dir, Path::new("")).is_err());
    }

    #[test]
    fn stale_and_duplicate_completions_are_ignored() {
        let nav = Navigation::default();
        assert_eq!(nav.start(5, false), Some(true));
        assert_eq!(nav.start(6, false), Some(true));
        assert!(!nav.finish(5, true, None));
        assert!(nav.finish(6, true, None));
        assert!(!nav.finish(6, true, None));
    }

    #[test]
    fn redirects_and_policy_cancellations() {
        let nav = Navigation::default();
        assert_eq!(nav.start(1, true), None);
        assert!(!nav.finish(1, true, None));
        assert_eq!(nav.start(2, false), Some(true));
        assert_eq!(nav.start(2, false), None);
        assert_eq!(nav.start(2, true), Some(false));
        assert!(!nav.finish(2, true, None));
    }

    #[test]
    fn screen_share_veto_survives_until_matching_replacement_content() {
        let navigation = Navigation::default();
        let other_tab = Navigation::default();
        navigation.display_share_requested.set(true);

        navigation.advance_revision();
        assert!(navigation.display_share_requested.get());
        assert_eq!(navigation.start(1, false), Some(true));
        assert_eq!(navigation.start(1, true), Some(false));
        navigation.content_loading(1, Some(false));
        assert!(navigation.display_share_requested.get());
        assert!(!other_tab.display_share_requested.get());

        assert_eq!(navigation.start(2, false), Some(true));
        navigation.content_loading(1, Some(false));
        assert!(navigation.display_share_requested.get());
        navigation.content_loading(2, Some(false));
        assert!(!navigation.display_share_requested.get());
    }

    #[test]
    fn committed_stamps_track_the_loaded_main_document() {
        let nav = Rc::new(Navigation::default());
        assert!(nav.stamp(true).is_none());

        nav.start(1, false);
        nav.content_loading(0, Some(false));
        assert!(nav.stamp(true).is_none());
        nav.content_loading(1, None);
        assert!(nav.stamp(true).is_none());

        nav.start(2, false);
        nav.content_loading(2, Some(false));
        let committed = nav.stamp(true).unwrap();
        assert!(nav.stamp(false).is_none());
        assert!(nav.finish(2, true, None));
        assert!(committed.is_current());
        assert!(nav.stamp(false).is_some());

        nav.advance_revision();
        assert!(!committed.is_current());
        let history = nav.stamp(true).unwrap();
        nav.start(3, false);
        assert!(!history.is_current());
        nav.content_loading(3, Some(false));
        let interrupted = nav.stamp(true).unwrap();
        assert!(nav.finish(3, false, None));
        assert!(!interrupted.is_current());
        assert!(nav.stamp(true).is_none());
    }

    #[test]
    fn connection_diagnostics_follow_the_confirmed_error_document() {
        let nav = Navigation::default();
        let offline = Some(COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED);
        nav.start(1, false);
        nav.content_loading(1, Some(true));
        assert!(nav.finish(1, false, offline));
        assert_eq!(
            nav.connection_failure(),
            Some(ConnectionFailure::Disconnected)
        );

        nav.start(2, false);
        nav.content_loading(1, Some(true));
        assert!(!nav.finish(1, false, offline));
        assert!(nav.finish(2, false, offline));
        assert_eq!(nav.connection_failure(), None);

        nav.start(3, false);
        nav.content_loading(3, Some(true));
        assert!(nav.finish(3, false, offline));
        nav.advance_revision();
        assert_eq!(nav.connection_failure(), None);
    }

    #[test]
    fn security_and_cancellation_errors_have_no_connection_diagnosis() {
        let nav = Navigation::default();
        for status in [
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
            COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
            COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED,
        ] {
            nav.start(1, false);
            nav.content_loading(1, Some(true));
            assert!(nav.finish(1, false, Some(status)));
            assert_eq!(nav.connection_failure(), None);
        }
    }

    #[test]
    fn titles_are_bounded_and_single_line() {
        let title = |s: &str| tab_title(&s.encode_utf16().collect::<Vec<_>>());
        assert_eq!(title("\u{202e}A\n⚡\rB\u{2067}"), "A⚡B");
        assert_eq!(title(&"文".repeat(700)).chars().count(), 512);
        assert_eq!(title(&"😀".repeat(513)), "😀".repeat(512));
        assert_eq!(tab_title(&[0xd800, 65]), "\u{fffd}A");
    }

    #[test]
    fn disabled_browser_commands_yield_to_page_input_with_browser_commands_suppressed() {
        let mut keys = Settings::default();
        let reload = |keys: &Settings| key_binding(0x74, false, false, false, keys); // F5
        assert_eq!(reload(&keys), (KeyHandling::Consume, Some(Action::Reload)));
        keys.shortcuts.insert("Reload".into(), "Disabled".into());
        assert_eq!(
            reload(&keys),
            (KeyHandling::PassWithoutBrowserAccelerator, None)
        );
        assert_eq!(
            key_binding(u32::from(b'R'), true, false, false, &keys),
            (KeyHandling::PassWithoutBrowserAccelerator, None)
        );
        assert_eq!(
            key_binding(0x1b, false, false, false, &keys),
            (KeyHandling::Pass, Some(Action::Escape))
        );
        assert_eq!(
            key_binding(0x1b, false, true, false, &keys),
            (KeyHandling::Consume, Some(Action::TaskManager))
        );
        assert_eq!(
            key_binding(0x43, true, false, false, &keys),
            (KeyHandling::Pass, None)
        );
    }

    #[test]
    fn remapping_save_page_frees_ctrl_s_for_web_editors_until_reassigned() {
        let mut keys = Settings::default();
        let save = |keys: &Settings| key_binding(u32::from(b'S'), true, false, false, keys);
        assert_eq!(save(&keys), (KeyHandling::Consume, Some(Action::SavePage)));

        keys.shortcuts
            .insert("SavePage".into(), "Ctrl+Shift+S".into());
        assert_eq!(
            save(&keys),
            (KeyHandling::PassWithoutBrowserAccelerator, None)
        );
        assert_eq!(
            key_binding(u32::from(b'S'), true, true, false, &keys),
            (KeyHandling::Consume, Some(Action::SavePage))
        );

        keys.shortcuts.insert("Find".into(), "Ctrl+S".into());
        assert_eq!(save(&keys), (KeyHandling::Consume, Some(Action::Find)));
        assert_eq!(
            key_binding(u32::from(b'F'), true, false, false, &keys),
            (KeyHandling::PassWithoutBrowserAccelerator, None)
        );
    }

    #[test]
    fn former_paste_and_go_chord_can_pass_after_an_explicit_remap() {
        let mut keys = Settings::default();
        let paste = |keys: &Settings| key_binding(u32::from(b'L'), true, true, false, keys);
        assert_eq!(paste(&keys), (KeyHandling::Consume, Some(Action::PasteGo)));

        keys.shortcuts.insert("PasteGo".into(), "Ctrl+Alt+P".into());
        // Ctrl+Alt is reserved for AltGr and is not an accepted remap.
        assert_eq!(paste(&keys), (KeyHandling::Consume, Some(Action::PasteGo)));

        for binding in ["Ctrl+Shift+K", "Disabled"] {
            keys.shortcuts.insert("PasteGo".into(), binding.into());
            assert_eq!(
                paste(&keys),
                (KeyHandling::PassWithoutBrowserAccelerator, None)
            );
        }

        keys.shortcuts
            .insert("Reload".into(), "Ctrl+Shift+L".into());
        assert_eq!(paste(&keys), (KeyHandling::Consume, Some(Action::Reload)));
    }
}
