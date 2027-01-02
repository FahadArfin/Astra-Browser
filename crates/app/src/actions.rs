//! Route shell commands on the owning UI thread, after COM callbacks have returned.
mod astra_updates;
pub(crate) mod downloads;
mod media_controls;
mod share_qr;
pub(crate) use astra_updates::{check_automatic_updates, command as update_check_command};
pub(crate) use media_controls::MediaControlsReady;

use super::*;
use crate::wizard::task_page::TaskPage;
use engine::{privacy, tools};
use extension_ui::{ActionScope, EntryPoint};
use model::Action::*;
use model::PageTheme;
use profile_tools::Tool;

enum AboutOutcome {
    Dismissed,
    ExitRequested,
    RestartRequested,
}

fn about_astra(
    hwnd: HWND,
    environment: Option<&Environment>,
    private: bool,
    can_restart: bool,
    dir: &std::path::Path,
) -> AboutOutcome {
    use engine::runtime_updates::InstalledVersion;
    use windows_sys::Win32::UI::WindowsAndMessaging::IDCLOSE;

    const TITLE: &str = "About Astra and updates";
    const WEBVIEW2_UPDATES: &str = "https://developer.microsoft.com/microsoft-edge/webview2/";
    const ASTRA_RELEASES: &str = astra_updates::RELEASES_PAGE;
    const WEBRUST2_RELEASES: &str = "https://github.com/FahadArfin/WebRust2/releases";
    const ASTRA_ICON: u16 = 1;
    const OPEN_WEBVIEW2_UPDATES: i32 = 100;
    const OPEN_ASTRA_RELEASES: i32 = 101;
    const OPEN_WEBRUST2_RELEASES: i32 = 102;
    const CHECK_ASTRA_RELEASE: i32 = 103;
    const EXIT_FOR_WEBVIEW2_UPDATE: i32 = 104;
    const RESTART_FOR_WEBVIEW2_UPDATE: i32 = 105;
    const TOGGLE_DOWNLOADS: i32 = 106;

    let report = engine::runtime_updates::report(environment);
    let guidance = if report.restart {
        "WebView2 has a new version available. Save your work and finish downloads. \
         Close all Astra windows, including private windows and other profiles, then reopen Astra. \
         Private tabs will be lost. The close action exits only this profile or private session."
    } else if environment.is_none() {
        "WebView2 is inactive. It starts when you open a website."
    } else if !report.compared {
        "Astra could not compare the running and installed WebView2 versions."
    } else {
        "The local check found no newer WebView2 version."
    };
    let notices = match (environment.is_some(), report.listening) {
        (_, true) => "Live WebView2 update notices are active.",
        (true, false) => {
            "Live runtime update notices are unavailable. Reopen About to check local versions again."
        }
        (false, false) => "Microsoft maintains the WebView2 runtime.",
    };
    let running = report
        .running
        .as_deref()
        .unwrap_or(if environment.is_some() {
            "Unknown"
        } else {
            "Inactive"
        });
    let installed: &str = match &report.installed {
        InstalledVersion::Available(version) => version,
        InstalledVersion::Unavailable => "Unavailable",
        InstalledVersion::SkippedByOverride => "Skipped because a WebView2 launch override is set",
    };
    let heading = concat!("Astra Browser ", env!("CARGO_PKG_VERSION"));
    let mut content = format!(
        "Running WebView2    {running}\nInstalled WebView2    {installed}\n\n\
         {guidance}\n{notices}\nThis check reads local versions only."
    );
    let mut footer = String::from(
        "Release pages open in your default browser. Install Astra releases manually. \
         Use Windows to check the publisher’s signature before installing.",
    );
    let mut buttons = vec![
        (OPEN_WEBVIEW2_UPDATES, "Open Microsoft WebView2 updates"),
        (OPEN_ASTRA_RELEASES, "Open Astra releases on GitHub"),
        (
            OPEN_WEBRUST2_RELEASES,
            "Open releases for optional WebRust2",
        ),
    ];
    if !private {
        footer.push_str(
            "\n\nChoosing “Check for Astra updates” requests public release metadata from GitHub. \
             Astra downloads newer stable packages for review and checks their SHA-256 digests.",
        );
        let ready = astra_updates::ready_version();
        if let Some(version) = &ready {
            content.push_str(&format!("\n\nAstra {version} is ready for review."));
        }
        buttons.insert(
            0,
            (
                CHECK_ASTRA_RELEASE,
                if ready.is_some() {
                    "Review downloaded update"
                } else {
                    "Check for Astra updates"
                },
            ),
        );
        buttons.insert(
            1,
            (
                TOGGLE_DOWNLOADS,
                if astra_updates::automatic(dir) {
                    "Turn off automatic downloads"
                } else {
                    "Turn on automatic downloads"
                },
            ),
        );
    }
    if report.restart {
        buttons.push((EXIT_FOR_WEBVIEW2_UPDATE, "Close this Astra session"));
    }
    if report.restart && can_restart {
        content.push_str(
            "\n\nRestart this Astra profile saves the session and reopens it. Close other Astra sessions first.",
        );
        buttons.push((RESTART_FOR_WEBVIEW2_UPDATE, "Restart this Astra profile"));
    }
    buttons.push((IDCLOSE, "Close"));
    let page = TaskPage {
        title: TITLE,
        instruction: heading,
        content: &content,
        footer: &footer,
        buttons: &buttons,
        stack_actions: true,
        icon: Some(ASTRA_ICON),
        default_button: Some(IDCLOSE),
        hide_cancel: true,
        ..TaskPage::default()
    };
    let Some(selected) = page.show(hwnd) else {
        let exit_hint = if report.restart {
            "\n\nChoose Exit in the main menu to close this Astra session."
        } else {
            ""
        };
        dialog::report(
            hwnd,
            TITLE,
            &format!(
                "{heading}\n\n{content}\n\n{footer}\n\nMicrosoft WebView2\n{WEBVIEW2_UPDATES}\n\n\
                 Astra releases\n{ASTRA_RELEASES}\n\nOptional WebRust2 releases\n{WEBRUST2_RELEASES}{exit_hint}"
            ),
        );
        return AboutOutcome::Dismissed;
    };
    let destination = match selected {
        OPEN_WEBVIEW2_UPDATES => WEBVIEW2_UPDATES,
        OPEN_ASTRA_RELEASES => ASTRA_RELEASES,
        OPEN_WEBRUST2_RELEASES => WEBRUST2_RELEASES,
        CHECK_ASTRA_RELEASE if !private => {
            if astra_updates::check(hwnd, dir) {
                return AboutOutcome::ExitRequested;
            }
            return AboutOutcome::Dismissed;
        }
        TOGGLE_DOWNLOADS if !private => {
            astra_updates::toggle(hwnd, dir);
            return AboutOutcome::Dismissed;
        }
        EXIT_FOR_WEBVIEW2_UPDATE if report.restart => return AboutOutcome::ExitRequested,
        RESTART_FOR_WEBVIEW2_UPDATE if report.restart && can_restart => {
            return AboutOutcome::RestartRequested;
        }
        _ => return AboutOutcome::Dismissed,
    };
    if !platform::open_external(hwnd, destination) {
        dialog::info(
            hwnd,
            TITLE,
            &format!("Windows could not open the default browser.\n\n{destination}"),
        );
    }
    AboutOutcome::Dismissed
}

fn note(hwnd: HWND, title: &'static str, msg: String) {
    queue(Msg::Exec(Box::new(move || {
        if unsafe { IsWindow(hwnd) } != 0 {
            dialog::info(hwnd, title, &msg)
        }
    })));
}

pub(super) fn toggle_page_pip(hwnd: HWND, core: &ICoreWebView2, document: engine::DocumentStamp) {
    use media::PipOutcome;

    if !document.is_current() {
        return;
    }
    media::toggle_pip(core, move |outcome| {
        let guidance = match outcome {
            PipOutcome::Opened | PipOutcome::Closed => return,
            PipOutcome::NoVideo => {
                "Astra found no video in the main page. For an embedded player, use its own picture-in-picture control if available."
            }
            PipOutcome::VideoNotReady => "Start the video and wait for its first frame, then try again.",
            PipOutcome::PlayerDisabled => "This player has disabled picture-in-picture.",
            PipOutcome::PolicyDisabled => {
                "The page or WebView2 policy has disabled picture-in-picture."
            }
            PipOutcome::ActivationRequired => {
                "Click the video and try again, or use the player's own picture-in-picture control if available."
            }
            PipOutcome::Unavailable => "WebView2 could not complete the picture-in-picture request.",
        };
        document_note(
            hwnd,
            "Picture-in-picture",
            format!("{guidance}\n\nTo keep the entire tab above other windows, choose Float this tab above other windows from the Tools menu."),
            document,
        );
    });
}

fn document_note(hwnd: HWND, title: &'static str, msg: String, document: engine::DocumentStamp) {
    queue(Msg::Exec(Box::new(move || {
        if document.is_current() && unsafe { IsWindow(hwnd) } != 0 {
            dialog::info(hwnd, title, &msg);
        }
    })));
}

fn open_reader(hwnd: HWND, view: &engine::View) -> Result<(), String> {
    let Some((_, document)) = view.committed_document_source() else {
        note(
            hwnd,
            "Reader",
            "Wait for the page to load, then try Reader again.".into(),
        );
        return Ok(());
    };
    let controller = view.controller.clone();
    check(tools::reader(&view.core, move |text| {
        // Present only after the script callback returns and while its original view is visible.
        queue(Msg::Exec(Box::new(move || {
            if !document.is_current() || unsafe { IsWindow(hwnd) } == 0 {
                return;
            }
            let mut visible = windows::core::BOOL::default();
            if unsafe { controller.IsVisible(&mut visible) }.is_err() || !visible.as_bool() {
                return;
            }
            if let Some(text) = text {
                dialog::reader(hwnd, &text);
            } else {
                dialog::info(
                    hwnd,
                    "Reader",
                    "Reader view could not find a readable article on this page.",
                );
            }
        })));
    }))
}

fn playback_statistics(hwnd: HWND, view: &engine::View, document: engine::DocumentStamp) {
    let active = view.core.clone();
    let controller = view.controller.clone();
    media::probe(&view.core, move |snap| {
        let (mut summary, has_video) = snap.map_or_else(
            || ("Page statistics unavailable".into(), false),
            |s| (s.summary, s.has_video),
        );
        // Avoid a nested WebView2 call while its script completion is on the stack.
        queue(Msg::Exec(Box::new(move || {
            if !document.is_current() || unsafe { IsWindow(hwnd) } == 0 {
                return;
            }
            if has_video {
                summary.push_str("\n\n");
                summary.push_str(&metrics::adapter::playback_display(&controller));
                summary.push_str("\nWebView2 video HDR presentation • unverified");
            }
            let fallback = summary.clone();
            let inspected = document.clone();
            if engine::video_info::inspect(&active, move |details| {
                document_note(
                    hwnd,
                    "Playback statistics",
                    format!("{summary}\n\n{details}"),
                    inspected,
                );
            })
            .is_err()
            {
                document_note(
                    hwnd,
                    "Playback statistics",
                    format!("{fallback}\n\nDecoder information unavailable."),
                    document,
                );
            }
        })));
    });
}

fn check(r: windows::core::Result<()>) -> Result<(), String> {
    r.map_err(|e| {
        format!(
            "This operation is unavailable on the current page or WebView2 version. ({})",
            e.code()
        )
    })
}
impl App {
    pub(super) fn apply_preferences(
        &mut self,
        wid: u64,
        hwnd: HWND,
        next: model::Settings,
        follow: Option<Action>,
    ) {
        let old_theme = self.state.settings.theme.clone();
        let old_page_theme = self.state.settings.page_theme;
        let previous = &self.state.settings;
        let sleep_policy_changed = previous.sleep_minutes != next.sleep_minutes
            || previous.exclusions != next.exclusions
            || previous.mode != next.mode
            || previous.memory_mb != next.memory_mb
            || previous.lean_streaming != next.lean_streaming
            || previous.lightweight_x != next.lightweight_x
            || previous.slickdeals_lite != next.slickdeals_lite
            || previous.release_sleepers != next.release_sleepers
            || previous.compatibility_sites != next.compatibility_sites;
        if self.state.settings.auto_native_player != next.auto_native_player {
            self.native_players.retain(|p| !(p.pending && p.automatic));
        }
        self.state.settings = next;
        self.dirty = true;
        if sleep_policy_changed {
            self.apply_sleep_preferences();
        }
        self.cache_policy();
        let s = &self.state.settings;
        // A controller can still be in flight when no view is live.
        if let Some(environment) = &self.env {
            environment.refresh_preferences(self.profile.private, s);
        }
        let mut filter_failed = false;
        for l in self.live.values() {
            filter_failed |= l.view.update_preferences(s).is_err();
            let _ = privacy::set_tracking(&l.view.core, &s.tracking);
        }
        if s.page_theme != old_page_theme
            || (s.page_theme == PageTheme::MatchBrowser && s.theme != old_theme)
        {
            self.update_page_theme(hwnd);
        }
        if filter_failed {
            dialog::info(hwnd, "Content filters", "Some tabs could not apply the updated rules. Their previous rules are still active. Close and reopen those tabs to retry.");
        }
        if let Some(Action::Extensions) = follow {
            if let Err(error) =
                self.request_profile_tool(wid, Tool::Extensions(EntryPoint::Manager))
            {
                dialog::info(hwnd, "Extensions", &error);
            }
        } else if let Some(next) = follow {
            queue(Msg::Act(wid, next));
        }
    }

    pub(super) fn apply_site_setting(
        &mut self,
        tab: u64,
        origin: &str,
        setting: site_ui::SiteSetting,
        document: &engine::DocumentStamp,
    ) -> Result<(), String> {
        if self.closing.is_some() || self.state.session.tab(tab).is_none() {
            return Ok(());
        }
        let current = !origin.is_empty()
            && !origin.contains('*')
            && self.live.get(&tab).is_some_and(|live| {
                live.view
                    .committed_document_source()
                    .is_some_and(|(url, _)| {
                        navigation::origin(&url) == origin && document.is_current()
                    })
            });
        if !current {
            return Err("The site changed. Open Site information again.".into());
        }
        if !setting.is_valid() {
            return Err("This site setting is unavailable. Open Site information again.".into());
        }
        let Some(previous) = setting.replace(&mut self.state.settings, origin) else {
            return Ok(());
        };
        let was_dirty = self.dirty;
        self.dirty = true;
        if let Err(error) = self.save() {
            let _ = previous.replace(&mut self.state.settings, origin);
            self.dirty = was_dirty;
            return Err(error);
        }
        if matches!(setting, site_ui::SiteSetting::PopupException(_)) {
            if let Some(environment) = &self.env {
                environment.refresh_preferences(self.profile.private, &self.state.settings);
            }
        }
        Ok(())
    }

    pub(super) fn apply_site_compatibility(
        &mut self,
        tab: u64,
        origin: &str,
        enabled: bool,
        document: &engine::DocumentStamp,
    ) -> Result<(), String> {
        if self.closing.is_some()
            || self.state.session.tab(tab).is_none()
            || origin.is_empty()
            || origin.contains('*')
        {
            return Ok(());
        }
        let Some(live) = self.live.get(&tab) else {
            return Ok(());
        };
        let is_current = |view: &engine::View| {
            view.committed_document_source()
                .is_some_and(|(url, _)| navigation::origin(&url) == origin && document.is_current())
        };
        if !is_current(&live.view) {
            return Err("The site changed. Open Site information again.".into());
        }

        let sites = &mut self.state.settings.compatibility_sites;
        let changed = if enabled {
            sites.insert(origin.to_owned())
        } else {
            sites.remove(origin)
        };
        if !changed {
            return Ok(());
        }
        let was_dirty = self.dirty;
        self.dirty = true;
        if let Err(error) = self.save() {
            let sites = &mut self.state.settings.compatibility_sites;
            if enabled {
                sites.remove(origin);
            } else {
                sites.insert(origin.to_owned());
            }
            self.dirty = was_dirty;
            return Err(error);
        }
        let settings = &self.state.settings;
        if let Some(environment) = &self.env {
            environment.refresh_preferences(self.profile.private, settings);
        }
        let mut failed = false;
        let mut current_failed = false;
        for (&id, live) in &self.live {
            if live.view.update_preferences(settings).is_err() {
                failed = true;
                current_failed |= id == tab;
            }
        }
        self.apply_sleep_preferences();
        if current_failed {
            return Err("Reopen this tab to apply the saved compatibility setting. Its content filters could not update.".into());
        }
        let Some(live) = self.live.get(&tab).filter(|live| is_current(&live.view)) else {
            return Err(
                "Compatibility mode changed for the site. The tab changed before it could reload."
                    .into(),
            );
        };
        unsafe { live.view.core.Reload() }.map_err(|_| {
            "Compatibility mode changed for the site. Reload the tab to use it.".to_owned()
        })?;
        if failed {
            return Err("Other tabs could not update their content filters. Reopen affected tabs to apply the saved compatibility setting.".into());
        }
        Ok(())
    }

    pub(super) fn action(
        &mut self,
        wid: u64,
        a: Action,
        target: Option<u64>,
        point: Option<(i32, i32)>,
    ) -> Result<(), String> {
        self.action_with_view_focus(wid, a, target, point, true)
    }

    pub(super) fn select_accessible_tab(&mut self, wid: u64, tab: u64) -> Result<(), String> {
        if self.state.session.window_for_tab(tab) != Some(wid) {
            return Ok(());
        }
        self.action_with_view_focus(wid, Action::Select(tab), None, None, false)
    }

    fn action_with_view_focus(
        &mut self,
        wid: u64,
        a: Action,
        target: Option<u64>,
        point: Option<(i32, i32)>,
        focus_view: bool,
    ) -> Result<(), String> {
        self.modifiers = [false; 3];
        let Some(f) = self.frames.get(&wid) else {
            return Ok(());
        };
        let Some(w) = self.state.session.window(wid) else {
            return Ok(());
        };
        let hwnd = f.hwnd;
        let previously_active = w.active;
        let previously_split = w.split.is_some();
        let id = target.unwrap_or(w.active);
        let url = self
            .state
            .session
            .tab(id)
            .map(|t| t.url.clone())
            .unwrap_or_default();
        let private = self.profile.private;
        if matches!(
            a,
            Action::Back | Action::Forward | Action::Stop | Action::Reload | Action::HardReload
        ) {
            self.revoke_restore_preview(wid, id);
        }
        let (x, y) = point.unwrap_or_else(|| {
            let mut r = RECT::default();
            unsafe {
                GetClientRect(hwnd, &mut r);
            }
            (r.right - 8, 80)
        });
        self.popup.hide();
        self.dirty = true;
        if private
            && matches!(
                a,
                Import
                    | EncryptedSync
                    | Bookmark
                    | BookmarkGroup
                    | Bookmarks
                    | ToggleBookmarkBar
                    | SetBookmarkBar(_)
                    | BookmarkBarItem(_)
                    | BookmarkBarOverflow
                    | BookmarkBarMenu
                    | History
                    | SidePanel
                    | RecentlyClosed
                    | SavedGroups
                    | Extensions
                    | PinnedExtension(_)
                    | OpenExtensionAction
                    | OpenPasswordManagerExtension
                    | PasswordManagers
                    | AddressAutofill
                    | InstallSiteApp
                    | Profiles
                    | Translate
                    | TranslatePage
                    | TogglePageTranslationOffers
                    | SignIn
                    | WebRust2Mse
                    | WebRust2MseSandboxed
                    | WebRust2Gecko
            )
        {
            dialog::info(
                hwnd,
                "Private browsing",
                "This feature is available in a regular Astra window.",
            );
            return Ok(());
        }
        if matches!(
            a,
            Group | NewGroup | AddToGroup(_) | EditGroup(_) | SavedGroups
        ) {
            let outcome =
                tab_commands::group_action(hwnd, &mut self.state.session, wid, id, a, private);
            if let tab_commands::GroupOutcome::Close(group) = outcome {
                return self.request_close(wid, Operation::Group(group));
            }
            if let tab_commands::GroupOutcome::SaveAndClose(group) = outcome {
                return self.request_close(wid, Operation::SaveGroupAndClose(group));
            }
            self.dirty = true;
            self.sync()?;
            if let tab_commands::GroupOutcome::Focus(target) = outcome {
                if let Some(frame) = self.frames.get(&target) {
                    unsafe {
                        if IsIconic(frame.hwnd) != 0 {
                            ShowWindow(frame.hwnd, SW_RESTORE);
                        }
                        SetForegroundWindow(frame.hwnd);
                    }
                    if self
                        .state
                        .session
                        .window(target)
                        .and_then(|w| w.active_tab())
                        .is_some_and(|t| t.url.is_empty())
                    {
                        frame.focus_address();
                    } else {
                        self.focus_view(target);
                    }
                }
            }
            return Ok(());
        }
        if matches!(a, CloseRight | CloseOthers) {
            return self.request_close(wid, Operation::Neighbors(id, a == CloseRight));
        }
        if a == Menu {
            let reddit_commands = reddit::commands(&url);
            let anchor = f.menu_anchor().or(point).unwrap_or((x, y));
            if let Some(action) = f.track_chrome_menu(|| {
                ui::menu::main_menu(
                    hwnd,
                    anchor,
                    w,
                    &self.state.settings,
                    private,
                    &reddit_commands,
                    self.env
                        .as_ref()
                        .is_some_and(Environment::runtime_update_pending)
                        || (!private && astra_updates::ready()),
                )
            }) {
                return self.action(wid, action, None, None);
            }
            return Ok(());
        }
        if let TabMenu(tab) = a {
            if let Some(t) = w.tabs.iter().find(|t| t.id == tab) {
                let selected = f.selected_tabs(w, tab);
                if !selected.is_empty() {
                    if let Some(command) = f.track_chrome_menu(|| {
                        ui::menu::tab_selection_menu(hwnd, (x, y), w, &selected, private)
                    }) {
                        return self.tab_selection_action(wid, hwnd, tab, &selected, command);
                    }
                    return Ok(());
                }
                let preview = !private
                    && self.state.settings.tab_previews
                    && !t.url.is_empty()
                    && w.active != tab
                    && w.split != Some(tab);
                if let Some(action) =
                    f.track_chrome_menu(|| ui::menu::tab_menu(hwnd, x, y, t, w, preview))
                {
                    if action == PreviewTab {
                        if preview {
                            f.show_preview(tab);
                        }
                        return Ok(());
                    }
                    return self.action(wid, action, Some(tab), None);
                }
            }
            return Ok(());
        }
        if matches!(
            a,
            NextTab
                | PrevTab
                | SelectIndex(_)
                | Select(_)
                | Pin
                | Duplicate
                | CloseRight
                | CloseOthers
                | KeepAwake
                | Detach
                | Ungroup
                | ToggleGroup(_)
                | Workspace
                | Organize
                | MoveLeft
                | MoveRight
                | Split
                | Mute
                | MuteSite
        ) {
            if matches!(a, NextTab | PrevTab | SelectIndex(_) | Select(_)) {
                f.clear_tab_selection();
            }
            tab_commands::run(hwnd, &mut self.state, wid, id, a);
            if matches!(a, KeepAwake | Pin) {
                if let (Some(live), Some(tab)) =
                    (self.live.get_mut(&id), self.state.session.tab_mut(id))
                {
                    if tab.keep_awake || tab.pinned {
                        live.cancel_sleep(tab);
                    }
                }
            }
            if !previously_split && matches!(a, NextTab | PrevTab | SelectIndex(_) | Select(_)) {
                self.maybe_auto_float(wid, previously_active);
            }
            self.sync()?;
            if focus_view && matches!(a, NextTab | PrevTab | SelectIndex(_) | Select(_)) {
                self.focus_view(wid);
            }
            return Ok(());
        }
        match a {
            Reddit(command) => {
                if id != previously_active {
                    return Ok(());
                }
                if let Some(destination) = reddit::destination(&url, command) {
                    return self.go(wid, destination.as_str());
                }
                return Ok(());
            }
            SignIn => {
                let Some(tab) = signin::show(hwnd, &mut self.state, wid) else {
                    return Ok(());
                };
                // The import report may open this action before imported windows have frames.
                self.sync()?;
                if let Some(dest) = self
                    .state
                    .session
                    .window_for_tab(tab)
                    .and_then(|w| self.frames.get(&w))
                {
                    unsafe {
                        if IsIconic(dest.hwnd) != 0 {
                            ShowWindow(dest.hwnd, SW_RESTORE);
                        }
                        SetForegroundWindow(dest.hwnd);
                    }
                }
                return Ok(());
            }
            Streaming => streaming::open(hwnd, &mut self.state.session, wid),
            Float => self.float_tab(wid, id)?,
            Pip => {
                let target = self
                    .live
                    .get(&id)
                    .filter(|live| live.suspended_at.is_none())
                    .and_then(|live| {
                        live.view
                            .document_stamp()
                            .map(|document| (&live.view.core, document))
                    });
                if let Some((core, document)) = target {
                    toggle_page_pip(hwnd, core, document);
                } else {
                    dialog::info(
                        hwnd,
                        "Picture-in-picture",
                        "Open or wake the tab, wait for the page to load, and start a video.",
                    );
                }
            }
            NewTab => {
                self.state.session.new_tab(wid, String::new(), true);
                if !previously_split {
                    self.maybe_auto_float(wid, previously_active);
                }
                self.sync()?;
                self.frames[&wid].focus_address();
                return Ok(());
            }
            NewWindow => {
                let new = self.state.session.new_window(String::new());
                self.sync()?;
                self.frames[&new].focus_address();
                return Ok(());
            }
            PrivateWindow => self.profile.spawn(&self.profile.name, true)?,
            Action::CloseWindow => return self.handle(Msg::Close(wid)),
            Reopen => {
                self.state.session.reopen_recent(wid);
            }
            ReopenWindow => {
                self.state.session.reopen_window();
            }
            RecentlyClosed => {
                let Some(dest) = library::recently_closed(hwnd, &mut self.state.session, wid)
                else {
                    return Ok(());
                };
                self.sync()?;
                if let Some(frame) = self.frames.get(&dest) {
                    unsafe {
                        if IsIconic(frame.hwnd) != 0 {
                            ShowWindow(frame.hwnd, SW_RESTORE);
                        }
                        SetForegroundWindow(frame.hwnd);
                    }
                    self.focus_view(dest);
                }
                return Ok(());
            }
            CloseTab | Close(_) => {
                let tab = if let Close(t) = a { t } else { id };
                if self.return_auto_float_tab(wid, tab)? {
                    return Ok(());
                }
                return self.request_close(wid, Operation::Tab(tab));
            }
            FocusControls | FocusControlsBack => {
                if f.fullscreen {
                    self.frames.get_mut(&wid).unwrap().toggle_fullscreen();
                    self.sync()?;
                }
                match self.frames[&wid].keyboard(VK_F6, a == FocusControlsBack, false) {
                    frame::keyboard::Result::Content => self.focus_view(wid),
                    frame::keyboard::Result::Unhandled => self.frames[&wid].focus_address(),
                    frame::keyboard::Result::Handled => {}
                }
                return Ok(());
            }
            FocusAddress => {
                if f.fullscreen {
                    self.frames.get_mut(&wid).unwrap().toggle_fullscreen();
                    self.sync()?;
                }
                self.frames[&wid].focus_address();
                return Ok(());
            }
            Navigate => return self.go(wid, &f.text()),
            PasteGo => {
                let Some(input) = platform::paste(hwnd) else {
                    return Ok(());
                };
                if let Err(error) = self.go(wid, &input) {
                    let Some(frame) = self.frames.get(&wid) else {
                        return Err(error);
                    };
                    frame.show_address_error(&error);
                }
                return Ok(());
            }
            CopyClean => {
                let clean = navigation::clean(&url);
                if !clean.is_empty() && !platform::copy(hwnd, &clean) {
                    return Err("The clipboard is unavailable.".into());
                }
            }
            ShareQr => return share_qr::show(hwnd, &url),
            InstallSiteApp => {
                let active_document = self
                    .live
                    .get(&id)
                    .and_then(|live| live.view.committed_document_source());
                let Some((source, stamp)) = active_document else {
                    return Err("Wait for the website to load before installing it.".into());
                };
                let origin = navigation::site_app_origin(&source)
                    .filter(|origin| navigation::site_app_origin(&url).as_ref() == Some(origin))
                    .ok_or("This page cannot be installed as a website app.")?;
                return crate::site_apps::install(hwnd, &self.profile, &origin, &stamp);
            }
            External => {
                if !url.is_empty()
                    && (!private
                        || dialog::confirm(
                            hwnd,
                            "Leave private browsing?",
                            "The default browser may record this address in its normal history.",
                        ))
                    && !platform::open_external(hwnd, &url)
                {
                    return Err("The system could not open this page.".into());
                }
            }
            Quick(i) => {
                if let Some((_, url)) = ui::home::site(i) {
                    return self.go(wid, url);
                }
            }
            Home => {
                if !self.state.settings.home.is_empty() {
                    return self.go(wid, &self.state.settings.home.clone());
                }
                return self.request_close(wid, Operation::Home(id));
            }
            ToggleBookmarkBar => {
                use model::BookmarkBarMode::{Always, Hidden, NewTabOnly};
                self.state.settings.bookmark_bar = match self.state.settings.bookmark_bar {
                    Always => Hidden,
                    NewTabOnly if w.active_tab().is_none_or(|tab| tab.url.is_empty()) => Hidden,
                    Hidden | NewTabOnly => Always,
                };
            }
            SetBookmarkBar(mode) => self.state.settings.bookmark_bar = mode,
            BookmarkBarMenu => {
                if let Some(action) = ui::menu::bookmark_bar(hwnd, (x, y), &self.state.settings) {
                    return self.action(wid, action, target, point);
                }
            }
            BookmarkBarItem(_) | BookmarkBarOverflow => {
                use frame::bookmark_bar::{self, Item};
                let Some(anchor) = frame::action_anchor(hwnd, a) else {
                    return Ok(());
                };
                let selected = match a {
                    BookmarkBarItem(index) => match bookmark_bar::item_at(hwnd, index, &self.state)
                    {
                        Some(Item::Link(index)) => Some(index),
                        Some(Item::Folder(path)) => crate::bookmark_folders::show_bookmark_folder(
                            hwnd,
                            &self.state,
                            &path,
                            anchor,
                        ),
                        None => None,
                    },
                    _ => {
                        let items = bookmark_bar::overflow(hwnd);
                        if items.is_empty() {
                            return self.action(wid, Bookmarks, target, point);
                        }
                        crate::bookmark_folders::show_bookmark_overflow(
                            hwnd,
                            &self.state,
                            &items,
                            anchor,
                        )
                    }
                };
                if let Some(link) = selected.and_then(|index| self.state.bookmarks.get(index)) {
                    let url = link.url.clone();
                    return self.go(wid, &url);
                }
            }
            SidePanel => return self.toggle_side_panel(wid),
            Bookmark | Bookmarks | BookmarkGroup | History | SearchTabs | Duplicates => {
                let selected = if a == Duplicates {
                    match library::duplicates(hwnd, &self.state.session, wid) {
                        Some(library::DuplicateOutcome::Switch(tab)) => Some(tab),
                        Some(library::DuplicateOutcome::Close(ids)) => {
                            return self.request_close(wid, Operation::Duplicates(ids));
                        }
                        None => None,
                    }
                } else {
                    library::show(
                        hwnd,
                        &mut self.state,
                        &mut self.bookmark_undo,
                        wid,
                        a,
                        self.store.as_ref(),
                    )
                };
                if matches!(a, Bookmark | Bookmarks | BookmarkGroup) {
                    self.refresh_bookmark_bar();
                }
                for frame in self.frames.values() {
                    if matches!(a, Bookmark | Bookmarks | BookmarkGroup) {
                        frame.invalidate_side_panel(model::SidePanelSection::ReadingList);
                    } else if a == History {
                        frame.invalidate_side_panel(model::SidePanelSection::History);
                    }
                }
                if let Some(tab) = selected {
                    self.state.session.select(tab);
                    if let Some(dest) = self
                        .state
                        .session
                        .window_for_tab(tab)
                        .and_then(|d| self.frames.get(&d))
                    {
                        unsafe {
                            SetForegroundWindow(dest.hwnd);
                        }
                    }
                }
            }
            Profiles => {
                let mut names = self.profile.list();
                names.retain(|n| !n.eq_ignore_ascii_case(&self.profile.name));
                names.insert(0, "Create a new profile…".into());
                let selected = frame::with_action_flyout(hwnd, Profiles, || {
                    dialog::choose(hwnd, &format!("Profiles · {}", self.profile.name), &names)
                });
                if let Some(i) = selected {
                    if i == 0 {
                        if let Some(n) =
                            dialog::ask(hwnd, "New profile", "Choose a local profile name.", "")
                        {
                            self.profile.create(&n)?;
                            self.profile.spawn(&n, false)?;
                        }
                    } else {
                        self.profile.spawn(&names[i], false)?
                    }
                }
            }
            Import => self.import(wid, hwnd, false)?,
            EncryptedSync => return self.open_encrypted_sync(wid, hwnd),
            Settings => return self.open_settings(wid, settings::StartAt::Appearance),
            SiteInfo | Find if url == model::SETTINGS_URL => {
                if let Some(tab) = self.settings_tabs.get(&id) {
                    tab.panel.focus_search();
                }
                return Ok(());
            }
            Reload | HardReload if url == model::SETTINGS_URL => {
                if let Some(tab) = self.settings_tabs.get(&id) {
                    tab.panel.refresh();
                }
                return Ok(());
            }
            Vertical => self.state.settings.vertical = !self.state.settings.vertical,
            CollapseSidebar => self.state.settings.collapsed = !self.state.settings.collapsed,
            Compact => self.state.settings.compact = !self.state.settings.compact,
            ToggleTheme => {
                self.state.settings.theme = if ui::dark(&self.state.settings) {
                    "light"
                } else {
                    "dark"
                }
                .into();
                if self.state.settings.page_theme == PageTheme::MatchBrowser {
                    self.update_page_theme(hwnd);
                }
            }
            Fullscreen => self.frames.get_mut(&wid).unwrap().toggle_fullscreen(),
            Topmost => self.frames.get_mut(&wid).unwrap().toggle_topmost(),
            Escape => {
                if f.fullscreen {
                    self.frames.get_mut(&wid).unwrap().toggle_fullscreen();
                } else if unsafe { GetFocus() } == f.edit {
                    f.reset_address(self.state.session.tab(id));
                    self.focus_view(wid);
                } else if f.clear_tab_selection() {
                    return Ok(());
                } else if let Some(l) = self.live.get(&id) {
                    let _ = tools::stop_find(&l.view.core);
                    if self.state.session.tab(id).is_some_and(|t| t.loading) {
                        unsafe {
                            let _ = l.view.core.Stop();
                        }
                    }
                }
            }
            About => {
                let can_restart = self.restart_options.is_some() && self.state.settings.restore;
                match about_astra(
                    hwnd,
                    self.env.as_ref(),
                    private,
                    can_restart,
                    &self.profile.dir,
                ) {
                    AboutOutcome::Dismissed => {}
                    AboutOutcome::ExitRequested => return self.request_close(wid, Operation::Exit),
                    AboutOutcome::RestartRequested => {
                        return self.request_close(wid, Operation::RestartForUpdate);
                    }
                }
            }
            Help => dialog::report(
                hwnd,
                "Astra keyboard shortcuts",
                &model::shortcuts::help_for(&self.state.settings),
            ),
            WebRust2Mse | WebRust2MseSandboxed | WebRust2Gecko => {
                if id == w.active && self.closing.is_none() {
                    let engine = match a {
                        WebRust2Mse => webrust2_routes::Engine::Mse,
                        WebRust2MseSandboxed => webrust2_routes::Engine::MseSandboxed,
                        WebRust2Gecko => webrust2_routes::Engine::Gecko,
                        _ => unreachable!(),
                    };
                    let draft = if a == WebRust2Mse {
                        f.focused_address_draft()
                    } else {
                        None
                    };
                    // An edited address is the destination the user chose. An
                    // invalid draft must never suggest the old page instead.
                    let request = match draft.as_deref() {
                        Some(input) if !input.trim().is_empty() => {
                            let Some(website) = model::player::focused_address(input) else {
                                f.show_address_error(webrust2_routes::VIDEO_LINK_GUIDANCE);
                                return Ok(());
                            };
                            webrust2_routes::offer_video(hwnd, &website)?
                        }
                        active => webrust2_routes::offer(hwnd, engine, active.unwrap_or(&url))?,
                    };
                    let Some(request) = request else {
                        return Ok(());
                    };
                    if self.state.session.tab(id).is_none_or(|t| t.url != url)
                        || self
                            .state
                            .session
                            .window(wid)
                            .is_none_or(|w| w.active != id)
                        || self.closing.is_some()
                    {
                        return Err("The page changed. Open WebRust2 again.".into());
                    }
                    return request.open_window();
                }
            }
            WebRust2 => {
                if !private {
                    if let Some(choice) = webrust2::offer(hwnd, &url)? {
                        if self.state.session.tab(id).is_none_or(|t| t.url != url)
                            || self
                                .state
                                .session
                                .window(wid)
                                .is_none_or(|w| w.active != id)
                            || self.closing.is_some()
                        {
                            return Err("The page changed. Open WebRust2 again.".into());
                        }
                        let address = match choice {
                            webrust2::Choice::Tab(player) => player.address(),
                            webrust2::Choice::Window(request) => return request.open_window(),
                        };
                        if url == address {
                            self.focus_view(wid);
                            return Ok(());
                        }
                        if model::player::from_site(&url).is_some_and(|t| t.address() == address) {
                            // Replacing the full site frees its controller and back/forward
                            // cache. toggle_player asks before dropping that history.
                            return self.toggle_player(hwnd, id, &url);
                        }
                        if self.focus_existing_lightweight_player(&address)? {
                            return Ok(());
                        }
                        self.state.session.new_tab(wid, address, true);
                        self.dirty = true;
                        return self.sync();
                    }
                    return Ok(());
                }
            }
            NativePlayer => {
                if !private && id == w.active {
                    return self.native_menu(wid, id, &url);
                }
            }
            ToggleAutoNativeSite => {
                if id == w.active {
                    return self.toggle_auto_native_site(&url);
                }
            }
            LightweightPlayer => {
                if id == w.active {
                    return self.toggle_player(hwnd, id, &url);
                }
            }
            CompactJavascript => {
                const TITLE: &str = "Compact JavaScript (experimental)";
                if self.profile.private && (self.compact_requested.is_some() || self.compact_once) {
                    dialog::info(hwnd, TITLE, "Private preferences expire when this window closes. To change this setting, open a fresh private window and select it before loading the first site, or launch with --private --compact-js.");
                    return Ok(());
                }
                let enable = !self.state.settings.compact_javascript;
                let timing = if self.compact_once {
                    "This launch uses --compact-js. The checkmark controls future launches without that option."
                } else if self
                    .compact_requested
                    .is_some_and(|current| current != enable)
                {
                    "To apply the change, close all windows for this profile and reopen Astra. Current tabs will keep their settings."
                } else if self.compact_requested.is_some() {
                    "This restores the preference used at startup. No restart is needed."
                } else {
                    "This takes effect when you open the first site."
                };
                let question = if enable {
                    "Ask JavaScript to use less memory on every site in this profile? This experimental WebView2 setting may increase CPU use or slow down pages. With Lean streaming enabled, Astra also requests V8 memory saver. A runtime update may ignore it."
                } else {
                    "Return to the default JavaScript memory policy for this profile?"
                };
                if dialog::confirm(hwnd, TITLE, &format!("{question}\n\n{timing}")) {
                    self.state.settings.compact_javascript = enable;
                    self.cache_policy();
                    self.dirty = true;
                    self.save()?;
                }
            }
            LeanStreaming => {
                let s = &mut self.state.settings;
                if !s.lean_streaming && !dialog::confirm(hwnd,"Lean streaming",
                    "Skip YouTube recommendation images and Twitch preview artwork on player pages? Some images will be blank. This also defers loading extra startup tabs and asks quiet background pages to use less RAM sooner.\n\nStream quality is unchanged. With Compact JavaScript, this also requests V8 memory saver for all sites after restart. Reload an open page to see the artwork change.") {
                    return Ok(());
                }
                s.lean_streaming = !s.lean_streaming;
                self.dirty = true;
                if let Some(environment) = &self.env {
                    environment.refresh_preferences(self.profile.private, s);
                }
                let mut failed = false;
                for live in self.live.values() {
                    failed |= live.view.update_preferences(s).is_err();
                }
                if failed {
                    dialog::info(hwnd,"Lean streaming","Some tabs kept their previous settings. Close and reopen those tabs to retry.");
                }
                self.cache_policy();
            }
            GamingMode => {
                self.state.settings.gaming_mode = !self.state.settings.gaming_mode;
                self.gaming_active = false;
                self.dirty = true;
            }
            FreeMemory => self.free_memory(),
            GpuMemory => self.gpu_memory(hwnd, id),
            TaskManager => {
                use task_ui::{TabActivity, TabStatus};
                let details = self
                    .state
                    .session
                    .windows
                    .iter()
                    .flat_map(|w| w.tabs.iter())
                    .map(|t| {
                        let live = self.live.get(&t.id);
                        let activity = match live {
                            None if self.creating.contains_key(&t.id) => TabActivity::Restoring,
                            None if t.url.is_empty() => TabActivity::StartPage,
                            None => TabActivity::Unloaded,
                            Some(l) if l.hidden.is_none() => TabActivity::Foreground,
                            Some(_) if t.sleeping => TabActivity::Suspended,
                            Some(l) if l.low => TabActivity::LowMemory,
                            Some(l)
                                if t.audio
                                    || l.inspecting
                                    || t.keep_awake
                                    || t.pinned
                                    || engine::downloads::active(t.id)
                                    || model::lifecycle::excluded_for_sleep(
                                        &t.url,
                                        &self.state.settings.exclusions,
                                        false,
                                    ) =>
                            {
                                TabActivity::ActiveBackground
                            }
                            Some(l)
                                if l.hidden.is_some_and(|at| {
                                    model::lifecycle::low_memory_after(
                                        &self.state.settings,
                                        self.pressure,
                                    )
                                    .is_some_and(|age| at.elapsed() >= age / 2)
                                }) =>
                            {
                                TabActivity::Idle
                            }
                            Some(_) => TabActivity::Background,
                        };
                        (
                            t.id,
                            TabStatus {
                                activity,
                                hidden: live.is_some_and(|l| l.hidden.is_some()),
                                view: live.map(|l| &l.view),
                            },
                        )
                    })
                    .collect();
                if let Some((tab, action)) = task_ui::show(
                    hwnd,
                    previously_active,
                    self.env.as_ref().map(|v| &v.raw),
                    &self.state,
                    &details,
                    self.trend.description(),
                    self.native_players
                        .iter()
                        .map(|p| (p.handle() as usize, p.tab))
                        .collect(),
                ) {
                    if let Some(w) = self.state.session.window_for_tab(tab) {
                        return self.action(w, action, Some(tab), None);
                    }
                }
            }
            MoveVideoToServo => return self.move_video(wid, id, None),
            UnloadTab => return self.request_unload(wid, id),
            Sleep => self.probe(id, true),
            Wake => {
                self.state.session.select(id);
            }
            Exit => return self.request_close(wid, Operation::Exit),
            ZoomIn | ZoomOut | ZoomReset => {
                let origin = navigation::origin(&url);
                self.state.settings.adjust_zoom(origin, a);
            }
            PageAppearance => self.choose_page_appearance(id, hwnd, &url),
            Reload | HardReload
                if self
                    .native_players
                    .iter()
                    .any(|p| p.tab == id && !p.pending) =>
            {
                let source = crate::native_player::Source::parse(&url)
                    .ok_or("Cannot refresh this stream.")?;
                self.native_players.retain(|p| p.tab != id);
                self.state.session.tab_mut(id).unwrap().url.clear();
                return self.open_native(wid, source, None);
            }
            SiteInfo if !self.live.contains_key(&id) && navigation::web_url(&url).is_some() => {
                self.servo_site_info(hwnd, id, &url);
            }
            Stop if self.servo_tabs.contains_key(&id) && !self.live.contains_key(&id) => {
                self.stop_servo(id);
            }
            Reload | HardReload if !self.live.contains_key(&id) => {
                self.servo_tabs.remove(&id);
                if let Some(t) = self.state.session.tab_mut(id) {
                    t.failed = false;
                    self.engine_failed = false;
                    if !t.url.is_empty() && !self.eager.contains(&id) {
                        self.eager.push_back(id);
                    }
                }
            }
            Translate => translation::open(hwnd, self.live.get(&id).map(|l| &l.view.core)),
            TranslatePage => self.request_page_translation(wid, id, false),
            TogglePageTranslationOffers => {
                self.state.settings.offer_page_translation =
                    !self.state.settings.offer_page_translation;
                self.check_page_translation_offer(id);
            }
            ClearData => return self.request_profile_tool(wid, Tool::ClearData),
            Extensions => {
                return self.request_profile_tool(wid, Tool::Extensions(EntryPoint::Toolbar(wid)))
            }
            PinnedExtension(id) => {
                if self.extensions
                    && self
                        .state
                        .settings
                        .toolbar_extensions
                        .iter()
                        .any(|pin| pin.id == id)
                {
                    return self
                        .request_profile_tool(wid, Tool::Extensions(EntryPoint::Pinned(id)));
                }
            }
            OpenExtensionAction | OpenPasswordManagerExtension => {
                let scope = if a == OpenPasswordManagerExtension {
                    ActionScope::PasswordManagers
                } else {
                    ActionScope::All
                };
                return self
                    .request_profile_tool(wid, Tool::Extensions(EntryPoint::ActionPicker(scope)));
            }
            PasswordManagers | AddressAutofill => {
                use site_ui::{PasswordManagerAction, PreferenceState, ProfileOptions};

                let core = self.live.get(&id).map(|live| &live.view.core);
                let profile = (!self.profile.private).then(|| {
                    let passwords = self.profile.password_saving();
                    let autofill = self.profile.general_autofill();
                    ProfileOptions {
                        name: &self.profile.name,
                        password_saving: PreferenceState {
                            current: self.env.as_ref().map_or(
                                passwords && !self.password_saving_revoked,
                                engine::Environment::password_saving_preference,
                            ),
                            saved: passwords,
                        },
                        general_autofill: PreferenceState {
                            current: self.env.as_ref().map_or(
                                autofill && !self.general_autofill_revoked,
                                engine::Environment::general_autofill_preference,
                            ),
                            saved: autofill,
                        },
                    }
                });
                let action = if a == AddressAutofill {
                    profile.and_then(|profile| site_ui::show_address_autofill(hwnd, profile))
                } else {
                    site_ui::show_password_managers(hwnd, core, profile)
                };
                match action {
                    Some(PasswordManagerAction::ViewStatus) => {
                        return self.request_profile_tool(wid, Tool::PasswordStatus);
                    }
                    Some(PasswordManagerAction::OpenExtension) => {
                        return self.request_profile_tool(
                            wid,
                            Tool::Extensions(EntryPoint::ActionPicker(
                                ActionScope::PasswordManagers,
                            )),
                        );
                    }
                    Some(PasswordManagerAction::Extensions) => {
                        return self
                            .request_profile_tool(wid, Tool::Extensions(EntryPoint::Manager));
                    }
                    Some(PasswordManagerAction::ClearSavedPasswords) => {
                        return self.request_profile_tool(wid, Tool::ClearSavedPasswords);
                    }
                    Some(PasswordManagerAction::ClearSavedAutofill) => {
                        return self.request_profile_tool(wid, Tool::ClearSavedAutofill);
                    }
                    Some(PasswordManagerAction::SetAutofill(preference, enabled)) => {
                        return self
                            .request_profile_tool(wid, Tool::SetAutofill(preference, enabled));
                    }
                    None => return Ok(()),
                }
            }
            Downloads => return self.open_downloads(wid, hwnd, id),
            Media => return self.media_controls(wid, hwnd, id),
            _ => {
                if matches!(a, Reload | HardReload | DevTools) {
                    if let (Some(live), Some(tab)) =
                        (self.live.get_mut(&id), self.state.session.tab_mut(id))
                    {
                        live.cancel_sleep(tab);
                    }
                }
                let Some(l) = self.live.get(&id) else {
                    match a {
                        Find | FindNext | FindPrevious => dialog::info(
                            hwnd,
                            "Find in page",
                            "Open a web page to search its contents.",
                        ),
                        Print | PrintSystemDialog => {
                            dialog::info(hwnd, "Print", "Open a web page to print it.")
                        }
                        PrintToPdf => {
                            dialog::info(hwnd, "Print to PDF", "Open a web page to print it.")
                        }
                        _ => {}
                    }
                    return Ok(());
                };
                if matches!(a, Back | Forward | Stop | Reload | HardReload) {
                    l.view.cancel_network_retry();
                }
                let c = &l.view.core;
                match a {
                    Back => unsafe {
                        let _ = c.GoBack();
                    },
                    Forward => unsafe {
                        let _ = c.GoForward();
                    },
                    Stop => unsafe {
                        let _ = c.Stop();
                    },
                    Reload => unsafe { check(c.Reload())? },
                    DevTools => {
                        unsafe { check(c.OpenDevToolsWindow())? };
                        // WebView2 supplies no reliable DevTools-closed signal.
                        if let Some(live) = self.live.get_mut(&id) {
                            live.inspecting = true;
                        }
                    }
                    Find | FindNext | FindPrevious => {
                        let complete = move |result: windows::core::Result<()>| {
                            if let Err(error) = result {
                                note(
                                    hwnd,
                                    "Find in page",
                                    format!(
                                        "WebView2 could not search this page. ({})",
                                        error.code()
                                    ),
                                );
                            }
                        };
                        let started = if a == Find {
                            tools::find_with_completion(c, "", complete)
                        } else {
                            tools::find_match(c, a == FindPrevious, complete)
                        };
                        complete(started);
                    }
                    HardReload => check(tools::hard_reload(c))?,
                    Print | PrintSystemDialog => {
                        let (title, result) = if a == Print {
                            ("Print preview", tools::print(c))
                        } else {
                            ("Print using system dialog", tools::print_system_dialog(c))
                        };
                        if let Err(error) = result {
                            note(
                                hwnd,
                                title,
                                format!(
                                    "WebView2 could not open the print dialog for this page. ({})",
                                    error.code()
                                ),
                            );
                        }
                    }
                    PrintToPdf => {
                        let Some(document) = l.view.document_stamp() else {
                            note(
                                hwnd,
                                "Print to PDF",
                                "Wait for the page to finish loading.".into(),
                            );
                            return Ok(());
                        };
                        let complete = move |result: Result<(), String>| {
                            if let Err(reason) = result {
                                note(hwnd, "Print to PDF", reason);
                            }
                        };
                        complete(tools::print_to_pdf(
                            c,
                            document,
                            || dialog::save_pdf(hwnd),
                            complete,
                        ));
                    }
                    SavePage => tools::save(c, move |result| {
                        if let Err(reason) = result {
                            note(hwnd, "Save page", reason)
                        }
                    }),
                    PlayPause => media::command(c, media::Command::PlayPause),
                    Play => media::command(c, media::Command::Play),
                    Pause => media::command(c, media::Command::Pause),
                    SeekForward => media::command(c, media::Command::SeekForward),
                    SeekBack => media::command(c, media::Command::SeekBack),
                    PlaybackStats => {
                        if let Some(document) = l.view.document_stamp() {
                            playback_statistics(hwnd, &l.view, document);
                        }
                    }
                    ImageZoomIn | ImageZoomOut | ImageZoomReset => {
                        use engine::image_zoom::{zoom, ZoomAction};
                        let mode = match a {
                            ImageZoomIn => ZoomAction::In,
                            ImageZoomOut => ZoomAction::Out,
                            _ => ZoomAction::Reset,
                        };
                        zoom(c, mode, move |message| {
                            if !message.starts_with("Image zoom ")
                                || message.contains("unavailable")
                            {
                                note(hwnd, "Image zoom", message);
                            }
                        });
                    }
                    Reader => open_reader(hwnd, &l.view)?,
                    Screenshot => {
                        if let Some(path) = dialog::save_png(hwnd) {
                            check(tools::screenshot(c, &path, move |ok| {
                                if !ok {
                                    note(
                                        hwnd,
                                        "Screenshot",
                                        "Could not save this page as PNG.".into(),
                                    )
                                }
                            }))?
                        }
                    }
                    SiteInfo => {
                        if let Some(failure) = l
                            .view
                            .connection_failure()
                            .filter(|_| engine::security::last_certificate_error(c).is_none())
                        {
                            site_ui::show_connection_failure(hwnd, failure);
                            return Ok(());
                        }
                        let origin = navigation::origin(&url);
                        let blocked = l
                            .view
                            .screen_share_control_available()
                            .then(|| self.state.settings.blocked_screen_share.contains(&origin));
                        let committed = l.view.committed_document_source().filter(|(source, _)| {
                            !origin.is_empty()
                                && !origin.contains('*')
                                && navigation::origin(source) == origin
                        });
                        let settings = committed.as_ref().map(|(_, document)| {
                            let settings_origin = origin.clone();
                            site_ui::SiteSettings::new(
                                &self.state.settings,
                                &origin,
                                document.clone(),
                                Rc::new(move |setting, document| {
                                    queue(Msg::SetSiteSetting {
                                        tab: id,
                                        origin: settings_origin.clone(),
                                        setting,
                                        document,
                                    })
                                }),
                            )
                        });
                        let compatibility = committed.map(|(_, document)| {
                            let origin = origin.clone();
                            site_ui::Compatibility {
                                enabled: self.state.settings.compatibility_mode(&url),
                                document,
                                set_enabled: Rc::new(move |enabled, document| {
                                    queue(Msg::SetCompatibilityMode {
                                        tab: id,
                                        origin: origin.clone(),
                                        enabled,
                                        document,
                                    })
                                }),
                            }
                        });
                        let open_history: Option<Rc<dyn Fn(String)>> = if private {
                            None
                        } else {
                            Some(Rc::new(move |origin| queue(Msg::SiteHistory(wid, origin))))
                        };
                        site_ui::show(
                            hwnd,
                            c,
                            &url,
                            post(),
                            l.view.document_stamp(),
                            site_ui::SitePreferences {
                                engine: self.engine_preference(id, &url),
                                share_blocked: blocked,
                                set_share_blocked: Rc::new(move |block| {
                                    queue(Msg::ScreenShare(origin.clone(), block))
                                }),
                                compatibility,
                                settings,
                                open_history,
                            },
                        );
                    }
                    _ => {}
                }
            }
        }
        self.sync()
    }

    fn tab_selection_action(
        &mut self,
        wid: u64,
        hwnd: HWND,
        clicked: u64,
        selected: &[u64],
        command: ui::menu::SelectionCommand,
    ) -> Result<(), String> {
        use ui::menu::SelectionCommand;

        let session = &mut self.state.session;
        if session.visible_selection(wid, selected).as_slice() != selected {
            return Ok(());
        }
        let destination = match command {
            SelectionCommand::Close => {
                return self.request_close(wid, Operation::Selected(selected.to_vec()));
            }
            SelectionCommand::NewGroup => {
                tab_commands::new_selection_group(hwnd, session, wid, clicked, selected);
                None
            }
            SelectionCommand::AddToGroup(group) => {
                if session.set_group_for_tabs(wid, selected, Some(group)) > 0 {
                    session.suggest_group_name(wid, group);
                }
                None
            }
            SelectionCommand::Ungroup => {
                session.set_group_for_tabs(wid, selected, None);
                None
            }
            SelectionCommand::MoveWorkspace => {
                tab_commands::move_selection_to_workspace(hwnd, session, wid, selected);
                None
            }
            SelectionCommand::MoveWindow => session.detach_tabs(wid, selected),
            SelectionCommand::Bookmark => {
                if !self.profile.private {
                    library::bookmark_selected(hwnd, &mut self.state, wid, selected);
                }
                None
            }
        };
        self.sync()?;
        if let Some(dest) = destination {
            if let Some(frame) = self.frames.get(&dest) {
                unsafe { SetForegroundWindow(frame.hwnd) };
                if self
                    .state
                    .session
                    .window(dest)
                    .and_then(|window| window.active_tab())
                    .is_some_and(|tab| tab.url.is_empty())
                {
                    frame.focus_address();
                } else {
                    self.focus_view(dest);
                }
            }
        }
        Ok(())
    }

    pub(super) fn import(&mut self, wid: u64, hwnd: HWND, from_setup: bool) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let can_rollback = !from_setup && store.has_import_checkpoint()?;
        let decision = wizard::run(hwnd, &self.state, &self.profile, from_setup, can_rollback);
        if from_setup {
            self.state.settings.first_run = false;
            self.dirty = true;
            if decision.is_none() {
                store.save_ref(&self.state)?;
                if let Some(frame) = self.frames.get(&wid) {
                    frame.focus_address();
                }
            }
        }
        let Some(decision) = decision else {
            return Ok(());
        };
        match decision {
            wizard::Decision::Guided(mut draft) => {
                draft.settings.first_run = false;
                if self.env.is_none() && !self.initializing {
                    self.extensions = draft.settings.extensions;
                }
                self.apply_preferences(wid, hwnd, draft.settings, None);
                self.save()?;
                self.sync()?;
                if draft.import {
                    self.import(wid, hwnd, false)?;
                }
                if draft.google {
                    queue(Msg::DroppedLink(wid, "https://accounts.google.com/".into()));
                }
                if draft.microsoft {
                    queue(Msg::DroppedLink(
                        wid,
                        "https://account.microsoft.com/".into(),
                    ));
                }
                if draft.reading {
                    if self.extensions {
                        return self
                            .request_profile_tool(wid, Tool::Extensions(EntryPoint::Reading));
                    }
                    dialog::info(hwnd,"Reading Time","Restart Astra, then choose Extensions → Get extensions → Astra Reading Time.");
                }
            }
            wizard::Decision::Merge(request) => {
                import_adapter::check_window_capacity(
                    self.state.session.windows.len(),
                    request.plan.windows.len(),
                )?;
                let mut next = self.state.clone();
                let report = import_adapter::apply(&mut next, request);
                if next != self.state {
                    store.commit_import(&self.state, &next)?;
                    self.state = next;
                    self.refresh_bookmark_bar();
                }
                if wizard::report(hwnd, &report, signin::has_sites(&self.state)) {
                    return self.action(wid, SignIn, None, None);
                }
            }
            wizard::Decision::Rollback => return self.request_close(wid, Operation::Rollback),
            wizard::Decision::New(name, request) => {
                let report = import_adapter::apply_to_new_profile(&self.profile, &name, request)?;
                let launch = self.profile.spawn(&name, false);
                wizard::report(hwnd, &report, false);
                if let Err(error) = launch {
                    dialog::info(
                        hwnd,
                        "Imported profile saved",
                        &format!("Open {name} from the Profiles menu.\n\n{error}"),
                    );
                }
            }
        }
        Ok(())
    }
}
