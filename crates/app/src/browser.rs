use super::*;
use windows::core::Interface;
use windows::Win32::Foundation::{HWND as Parent, RECT as Bounds};

pub(super) struct PendingSignIn {
    opener: u64,
    generation: u64,
    url: String,
    popup: engine::security::SignInPopup,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Demand {
    Visible,
    Explicit,
    // Switching back can still adopt this tab's own unfinished controller.
    Hidden,
    // Closing, going home or rolling back invalidates the generation forever.
    Retired,
}

struct Creation {
    id: u64,
    token: u64,
    demand: Demand,
}

impl Creation {
    fn wanted(&self) -> bool {
        matches!(self.demand, Demand::Visible | Demand::Explicit)
    }
}

// WebView2 does not return a cancellation handle. Count even abandoned calls
// until their completion arrives. A bounded list also lets us reserve an ID
// across close/reopen without ever handing the old view to the reopened tab.
#[derive(Default)]
pub(super) struct Creations(Vec<Creation>);

impl Creations {
    pub(super) fn contains_key(&self, id: &u64) -> bool {
        self.0.iter().any(|c| c.id == *id && c.wanted())
    }

    pub(super) fn clear(&mut self) {
        for c in &mut self.0 {
            c.demand = Demand::Retired;
        }
    }

    pub(super) fn requeue_after_revocation(&mut self, eager: &mut VecDeque<u64>) {
        eager.extend(
            self.0
                .iter()
                .filter(|creation| creation.demand == Demand::Explicit)
                .map(|creation| creation.id),
        );
        self.clear();
    }

    fn reserved(&self, id: u64) -> bool {
        self.0.iter().any(|c| c.id == id)
    }

    fn reconcile(&mut self, id: u64, visible: bool, explicit: bool) -> Option<bool> {
        let c = self.0.iter_mut().find(|c| c.id == id)?;
        if c.demand != Demand::Retired {
            c.demand = if explicit || c.demand == Demand::Explicit {
                Demand::Explicit
            } else if visible {
                Demand::Visible
            } else {
                Demand::Hidden
            };
        }
        Some(c.wanted())
    }

    fn finish(&mut self, id: u64, token: u64) -> bool {
        let Some(i) = self.0.iter().position(|c| c.id == id && c.token == token) else {
            return false;
        };
        self.0.swap_remove(i).wanted()
    }

    fn capacity(&self, pressure: model::lifecycle::Pressure) -> usize {
        use model::lifecycle::Pressure::*;
        match pressure {
            Critical => 1,
            Elevated => 2,
            // Coalesce rapid switches behind at most two in-flight calls
            // while obsolete requests drain. Rediscover the latest selection
            // on completion instead of queuing every intermediate tab.
            Normal if self.0.iter().any(|c| !c.wanted()) => 2,
            Normal => 4,
        }
    }
}

fn apply_view_mute(view: &View, muted: bool) -> bool {
    unsafe {
        view.core
            .cast::<ICoreWebView2_8>()
            .is_ok_and(|core| core.SetIsMuted(muted).is_ok())
    }
}

pub(super) fn set_bounds(
    controller: &ICoreWebView2Controller,
    [left, top, right, bottom]: [i32; 4],
) -> bool {
    unsafe {
        controller
            .SetBounds(Bounds {
                left,
                top,
                right,
                bottom,
            })
            .is_ok()
    }
}

// Let the compositor finish a scaled capture before WebView2 stops
// producing frames. Keep the outgoing controller entirely offscreen.
fn move_outside(l: &mut Live) -> bool {
    let Some([left, top, right, bottom]) = l.bounds else {
        return false;
    };
    let x = -(right - left).max(1) - 1;
    let y = -(bottom - top).max(1) - 1;
    let bounds = [x, y, -1, -1];
    if l.bounds != Some(bounds) && !set_bounds(&l.view.controller, bounds) {
        return false;
    }
    l.bounds = Some(bounds);
    true
}

// Chromium serializes ordinary same-document addresses with an absolute
// origin and a slash before the path. An exact, already validated origin
// followed by this restricted suffix cannot introduce a different authority
// or any character rejected by the URL policy. Other forms use the parser.
pub(super) fn has_serialized_origin(url: &str, origin: &str) -> bool {
    !origin.is_empty()
        && url.strip_prefix(origin).is_some_and(|path| {
            path.starts_with('/')
                && path
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
        })
}

pub(super) fn validated_serialized_origin(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, _) = rest.split_once('/')?;
    let origin = &url[..scheme.len() + 3 + authority.len()];
    (origin.len() <= 320
        && has_serialized_origin(url, origin)
        && navigation::web_url(origin)
            .is_some_and(|parsed| &parsed[..url::Position::BeforePath] == origin))
    .then_some(origin)
}

// A native dialog or resize can stall dispatch while a feed keeps updating
// history. Compact only the uninterrupted tail, after queue() has replaced
// any stale title. Never discard the last distinct hop (A -> B -> A must
// still invalidate the old preview, scroll offset and sleep request).
fn compact_feed_tail(messages: &mut VecDeque<Msg>, token: u64, id: u64) {
    if messages.len() < 2 {
        return;
    }
    // A title may arrive between history edits. The dispatcher processes it
    // in the same batch, so keep it in place and look past it. Inspect at
    // most three sources and the one title that queue() retains.
    let mut tail = messages.iter().enumerate().rev().take(4).filter(|(_, msg)| {
        !matches!(msg, Msg::Engine(k, Event::Title(tab, _)) if *k == token && *tab == id)
    });
    let mut source = || match tail.next()? {
        (
            index,
            Msg::Engine(
                k,
                Event::Source {
                    id: tab,
                    url,
                    new_document: false,
                },
            ),
        ) if *k == token && *tab == id => Some((index, url.as_str())),
        _ => None,
    };
    let Some((_, latest)) = source() else {
        return;
    };
    let Some((previous_index, previous)) = source() else {
        return;
    };
    if previous == latest {
        messages.remove(previous_index);
        return;
    }
    let Some((oldest_index, oldest)) = source() else {
        return;
    };
    // A feed can put a long cursor or serialized state in the query. Avoid
    // copying that data into a URL parser on the callback stack. Group only
    // exact serialized origins and leave other forms to metadata dispatch.
    let Some(origin) = validated_serialized_origin(latest) else {
        return;
    };
    if has_serialized_origin(previous, origin) && has_serialized_origin(oldest, origin) {
        messages.remove(oldest_index);
    }
}

fn page_events(token: u64, id: u64) -> engine::SendEvent {
    Rc::new(move |event| {
        let history_edit = matches!(
            event,
            Event::Source {
                new_document: false,
                ..
            }
        );
        queue(Msg::Engine(token, event));
        if history_edit {
            QUEUE.with(|queue| compact_feed_tail(&mut queue.borrow_mut(), token, id));
        }
    })
}

impl App {
    pub(super) fn poll_network_recovery(&self) {
        use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};

        if self.closing.is_some() {
            return;
        }
        let now = Instant::now();
        let resumed = self.last_system_resume;
        let Some(live) = self.live.iter().find_map(|(&id, live)| {
            if !live.shown || live.sign_in.is_some() {
                return None;
            }
            let tab = self.state.session.tab(id)?;
            if !tab.failed || tab.loading || !live.view.network_retry_ready(now, resumed) {
                return None;
            }
            let frame = self.frames.get(&self.state.session.window_for_tab(id)?)?;
            (unsafe { IsIconic(frame.hwnd) == 0 && GetFocus() != frame.edit }).then_some(live)
        }) else {
            return;
        };
        // Windows owns the connectivity probe. No third-party request is
        // needed, and this query only runs while a visible error can recover.
        if NetworkInformation::GetInternetConnectionProfile()
            .and_then(|profile| profile.GetNetworkConnectivityLevel())
            .is_ok_and(|level| level == NetworkConnectivityLevel::InternetAccess)
        {
            live.view.retry_network_navigation(now, resumed);
        }
    }

    // Once Chromium has requested pixels, a delayed readback can complete
    // after the renderer is hidden. Stop presenting the controller promptly,
    // then allow a short tail for its already bounded result.
    pub(super) fn hide_capture(&mut self) {
        let Some(pending) = self.capture_pending.as_mut() else {
            return;
        };
        if pending.timer != 0 {
            unsafe {
                KillTimer(null_mut(), pending.timer);
            }
            pending.timer = 0;
        }
        if let Some(l) = self.live.get_mut(&pending.id) {
            if l.hidden.is_some()
                && l.shown
                && unsafe { l.view.controller.SetIsVisible(false) }.is_ok()
            {
                l.shown = false;
            }
        }
    }

    pub(super) fn stop_capture(&mut self) {
        self.hide_capture();
        self.capture_pending = None;
    }

    fn restore_frame(&self, id: u64) -> Option<&Frame> {
        self.state
            .session
            .window_for_tab(id)
            .and_then(|wid| self.frames.get(&wid))
    }

    pub(super) fn revoke_restore_preview(&self, wid: u64, id: u64) {
        if self
            .frames
            .get(&wid)
            .is_some_and(|f| f.clear_restore_preview(Some(id)))
        {
            queue(Msg::RestorePreview(wid));
        }
    }

    pub(super) fn sync(&mut self) -> Result<(), String> {
        self.retire_settings_pages();
        self.native_players.retain(|p| {
            self.state
                .session
                .tab(p.tab)
                .is_some_and(|t| !t.url.is_empty() && t.url != model::SETTINGS_URL)
        });
        for w in &self.state.session.windows {
            if !self.frames.contains_key(&w.id) {
                let frame = Frame::new(
                    w,
                    &self.state.settings,
                    self.profile.private,
                    self.size,
                    SW_SHOW,
                    self.no_address_menu_clipboard,
                )?;
                self.frames.insert(w.id, frame);
            }
        }
        self.prepare_servo();
        self.auto_native(false);
        let _retired_presentation = self.retire_invalid_presentation();
        let presentation = self.auto_float.placement();
        let s = &mut self.state.session;
        if s.windows.is_empty() {
            self.capture_pending = None;
            ui::previews::clear_all();
            self.running = false;
            return Ok(());
        }
        // Lazy tabs are model records only. Keep the transient controller
        // index proportional to live views, pending creations and explicit
        // reloads, even during a busy video session with thousands of tabs.
        let eager: HashSet<_> = self.eager.iter().copied().collect();
        let mut native_home_visible = false;
        let mut visible = Vec::new();
        let mut rects = HashMap::new();
        let mut locations = HashMap::with_capacity(self.live.len() + self.creating.0.len());
        let mut redraw = HashSet::new();
        for (wi, w) in s.windows.iter_mut().enumerate() {
            let frame = self.frames.get_mut(&w.id).unwrap();
            // The native sizing loop can move both visible panes while the
            // application queue is paused. Only accept bounds from this exact
            // controller, including when the drag returned to its start size.
            frame.collect_panes(|id, controller, bounds| {
                if let Some(l) = self.live.get_mut(&id) {
                    if l.view.controller.as_raw() == controller.as_raw() {
                        l.bounds = Some(bounds);
                    }
                }
            });
            let minimized = unsafe { IsIconic(frame.hwnd) } != 0;
            // Resume before publishing the native tab strip. A controller call
            // can service WM_PRINTCLIENT or WM_PAINT while this sync is running.
            if !minimized {
                let visible_tab = self
                    .live
                    .contains_key(&w.active)
                    .then_some(w.active)
                    .filter(|id| presentation.is_none_or(|(floating, _, _)| floating != *id));
                frame.retain_page_fullscreen(visible_tab);
                for t in w.tabs.iter_mut().filter(|t| {
                    t.sleeping
                        && (t.id == w.active
                            || (!frame.fullscreen
                                && Some(t.id) == w.split
                                && t.workspace == w.workspace))
                }) {
                    if let Some(l) = self.live.get_mut(&t.id) {
                        l.cancel_sleep(t);
                    }
                    t.sleeping = false;
                    t.discarded = false;
                }
            }
            let start_restore = frame.selected_tab_changed(w.active)
                && !w.active_tab().is_some_and(|t| t.servo)
                && !self.live.contains_key(&w.active)
                && !self.creating.reserved(w.active)
                && !eager.contains(&w.active)
                && !self.signins.contains_key(&w.active)
                && !self
                    .native_players
                    .iter()
                    .any(|player| player.tab == w.active);
            let restoring = start_restore || frame.showing_restore_preview(w.active);
            let allowed = !restoring
                || !self.state.settings.https_only
                || w.active_tab()
                    .is_some_and(|tab| navigation::allowed_in_https_only(&tab.url));
            frame.set_bookmark_bar(&self.bookmark_bar);
            let (r, second) = frame.sync(w, &self.state.settings);
            frame.refresh_side_panel(
                &self.state.history,
                &self.state.bookmarks,
                self.store.as_ref(),
                false,
            );
            frame.update_restore_preview(
                w,
                r,
                self.state.settings.tab_previews && !minimized && !self.engine_failed && allowed,
                start_restore,
            );
            native_home_visible |= !minimized && w.active_tab().is_none_or(|t| t.url.is_empty());
            frame.set_content_panel(null_mut());
            for (ti, t) in w.tabs.iter_mut().enumerate() {
                if t.url == model::SETTINGS_URL {
                    let shown = t.id == w.active && !minimized;
                    if shown || self.settings_tabs.contains_key(&t.id) {
                        let child = settings_page::present(
                            &mut self.settings_tabs,
                            frame.hwnd,
                            (w.id, t.id),
                            &self.state.settings,
                            &self.profile,
                            r,
                            shown,
                        )?;
                        if shown {
                            frame.set_content_panel(child);
                        }
                    }
                    continue;
                }
                if t.url.is_empty() {
                    continue;
                }
                let which = if w.active == t.id {
                    Some(r)
                } else if w.split == Some(t.id) {
                    second
                } else {
                    None
                };
                if t.servo {
                    if let Some(session) = self.servo_tabs.get_mut(&t.id) {
                        let panel = session.present(frame.hwnd, which.filter(|_| !minimized));
                        if t.id == w.active {
                            frame.set_content_panel(panel);
                        }
                    }
                    continue;
                }
                if let Some(player) = self
                    .native_players
                    .iter_mut()
                    .find(|p| p.tab == t.id && !p.pending)
                {
                    let muted = t.muted
                        || self
                            .state
                            .settings
                            .muted_sites
                            .contains(&navigation::origin(&t.url));
                    player.present(w.id, frame.hwnd, which.filter(|_| !minimized), muted);
                    if t.id == w.active {
                        frame.set_content_panel(player.handle());
                    }
                    continue;
                }
                let placement = presentation.filter(|(id, _, _)| *id == t.id);
                let shown = placement
                    .map(|(_, _, rect)| rect)
                    .or_else(|| which.filter(|_| !minimized));
                let parent = placement.map_or(frame.hwnd, |(_, parent, _)| parent);
                let explicit = eager.contains(&t.id);
                let attached = self.live.contains_key(&t.id);
                let reservation = self.creating.reconcile(t.id, shown.is_some(), explicit);
                let pending = reservation == Some(true);
                if attached || shown.is_some() || explicit || reservation.is_some() {
                    locations.insert(t.id, (wi, ti, parent));
                }
                if pending && (!t.loading || t.sleeping) {
                    t.loading = true;
                    t.sleeping = false;
                    t.discarded = false;
                    redraw.insert(w.id);
                }
                if let Some(rect) = shown {
                    rects.insert(t.id, rect);
                    if !t.failed && !attached && reservation.is_none() {
                        visible.push(t.id);
                    }
                } else if !attached && !pending && (!t.sleeping || t.loading) {
                    redraw.insert(w.id);
                    t.loading = false;
                    t.sleeping = true;
                    t.discarded = true;
                }
            }
        }
        if !native_home_visible || self.state.settings.new_tab_background == "plain" {
            ui::home::release_wallpaper();
        }
        self.signins.retain(|id, p| {
            locations.contains_key(id)
                && locations.contains_key(&p.opener)
                && s.tab(*id).is_some_and(|t| !t.failed && t.url == p.url)
                && self
                    .live
                    .get(&p.opener)
                    .is_some_and(|l| l.generation == p.generation)
        });
        for c in &mut self.creating.0 {
            if !locations.contains_key(&c.id) {
                c.demand = Demand::Retired;
            }
        }
        // Revoke the weak capture lease before controller teardown can pump
        // completion callbacks. A removed tab must not block the next switch.
        if self
            .capture_pending
            .as_ref()
            .is_some_and(|c| !locations.contains_key(&c.id) || !self.live.contains_key(&c.id))
        {
            self.capture_pending = None;
        }
        self.live.retain(|k, _| {
            if locations.contains_key(k) {
                true
            } else {
                ui::icons::clear(*k);
                ui::previews::clear(*k);
                false
            }
        });
        let mut detached = Vec::new();
        for (&id, l) in &mut self.live {
            let (wi, ti, parent) = locations[&id];
            let w = &mut s.windows[wi];
            let t = &mut w.tabs[ti];
            let origin = &l.origin;
            let muted = t.muted || self.state.settings.muted_sites.contains(origin);
            let zoom = self.state.settings.page_zoom(origin);
            unsafe {
                if parent != l.parent && super::auto_float::reparent_player(l, parent).is_err() {
                    detached.push(id);
                    continue;
                }
                if muted != l.muted && apply_view_mute(&l.view, muted) {
                    l.muted = muted;
                }
                if zoom != l.zoom && l.view.controller.SetZoomFactor(zoom).is_ok() {
                    l.zoom = zoom;
                }
                if let Some(r) = rects.get(&id) {
                    if self.capture_pending.as_ref().is_some_and(|c| c.id == id) {
                        self.capture_pending = None;
                    }
                    let was_hidden = l.hidden.take().is_some();
                    if was_hidden {
                        self.serial += 1;
                        l.epoch = self.serial;
                        l.cancel_sleep(t);
                    }
                    let coords = [r.left, r.top, r.right, r.bottom];
                    if l.bounds != Some(coords) && !set_bounds(&l.view.controller, coords) {
                        detached.push(id);
                        continue;
                    }
                    l.bounds = Some(coords);
                    let frame = &self.frames[&w.id];
                    if !l.shown && !frame.showing_restore_preview(id) {
                        // A hidden controller misses host move and display
                        // notifications. Refresh its output before showing it
                        // even when its client bounds have not changed.
                        let _ = l.view.controller.NotifyParentWindowPositionChanged();
                        l.shown = l.view.controller.SetIsVisible(true).is_ok();
                        if l.shown {
                            l.view.observe_activity();
                            if std::mem::take(&mut l.focus_after_restore)
                                && w.active == id
                                && frame.can_focus_new_content()
                            {
                                let _ = l
                                    .view
                                    .controller
                                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                            }
                        } else {
                            detached.push(id);
                        }
                    }
                    if l.shown && was_hidden && !ui::icons::contains(id) {
                        l.view.refresh_favicon();
                    }
                    if l.shown && parent == self.frames[&w.id].hwnd {
                        self.frames[&w.id].track_pane(
                            id != w.active,
                            id,
                            &l.view.controller,
                            coords,
                        );
                    }
                } else {
                    if l.shown {
                        let minimized = IsIconic(parent) != 0;
                        let capturing = self
                            .capture_pending
                            .as_ref()
                            .is_some_and(|c| c.id == id && c.timer != 0);
                        // A minimized parent has no outgoing pane to present.
                        // Dropping the capture revokes its lease and stops its timer.
                        if minimized && capturing {
                            self.capture_pending = None;
                        }
                        // Keep a surface briefly for an outstanding preview or
                        // Auto Float probe only while its parent can be displayed.
                        if !minimized
                            && ((self.auto_float.inspecting(id, l.epoch) && move_outside(l))
                                || capturing)
                        {
                            continue;
                        }
                        // Only take a preview on a real switch from a loaded visible
                        // page. Never wake a tab or retain pixels for private windows.
                        if !minimized
                            && !self.profile.private
                            && self.state.settings.tab_previews
                            && ui::previews::should_capture(id)
                            && !t.url.starts_with(model::player::ROOT)
                            && !engine::tools::preview_player_route(&t.url)
                            && self.capture_pending.as_ref().is_none_or(|p| p.timer == 0)
                            && l.hidden.is_none()
                            && !t.loading
                            && !t.failed
                            && w.active != id
                            && !t.audio
                            && !t.keep_awake
                            && move_outside(l)
                        {
                            let timer = SetTimer(null_mut(), 0, 200, None);
                            if timer == 0 {
                                if l.view.controller.SetIsVisible(false).is_err() {
                                    detached.push(id);
                                }
                                l.shown = false;
                                l.hidden = Some(Instant::now());
                                continue;
                            }
                            self.serial += 1;
                            let capture = self.serial;
                            let pending = Capture {
                                key: capture,
                                id,
                                timer,
                                started: Instant::now(),
                                lease: Rc::new(l.view.core.clone()),
                                restore: (t.url.len() <= ui::previews::MAX_RESTORE_ADDRESS
                                    && navigation::storable_url(&t.url).is_some()
                                    && !navigation::credentials::sensitive_title(&t.title))
                                .then(|| l.view.document_stamp_for_source(&t.url))
                                .flatten()
                                .map(|stamp| (t.url.as_str().into(), stamp)),
                            };
                            let lease = Rc::downgrade(&pending.lease);
                            self.capture_pending = Some(pending);
                            let epoch = l.epoch;
                            engine::tools::tab_thumbnail(
                                lease,
                                ui::previews::begin_capture(),
                                move |b| queue(Msg::Thumbnail(id, epoch, capture, b)),
                            );
                            l.hidden = Some(Instant::now());
                            continue;
                        }
                        if l.view.controller.SetIsVisible(false).is_err() {
                            detached.push(id);
                        }
                        l.shown = false;
                    }
                    l.hidden.get_or_insert_with(Instant::now);
                }
            }
        }
        let mut fullscreen_released = false;
        for id in detached {
            if self.capture_pending.as_ref().is_some_and(|c| c.id == id) {
                self.capture_pending = None;
            }
            ui::previews::clear(id);
            self.live.remove(&id);
            let wid = s.windows[locations[&id].0].id;
            if let Some(t) = s.tab_mut(id) {
                t.failed = true;
                t.loading = false;
                t.audio = false;
                t.title = "View unavailable. Reload to retry.".into();
                redraw.insert(wid);
            }
            let frame = self.frames.get_mut(&wid).unwrap();
            let was_fullscreen = frame.fullscreen;
            frame.page_fullscreen_changed(id, false);
            fullscreen_released |= was_fullscreen && !frame.fullscreen;
        }
        if fullscreen_released {
            // The fullscreen layout omitted the split pane. Recompute visibility
            // against the restored frame now that the failed controller is gone.
            return self.sync();
        }
        self.navigation_history.retire_stale_watch();
        crate::segments::retire_stale_document();
        self.frames.retain(|id, _| s.window(*id).is_some());
        self.eager.retain(|id| {
            locations.contains_key(id)
                && !self.live.contains_key(id)
                && !self.creating.contains_key(id)
        });
        if self.env.is_none()
            && (!visible.is_empty() || !self.eager.is_empty() || self.profile_tool.is_some())
            && !self.initializing
            && !self.engine_failed
        {
            self.initializing = true;
            let compact = self.compact_once || self.state.settings.compact_javascript;
            self.compact_requested = Some(compact);
            // V8 startup options apply to the whole environment, never a single URL.
            self.memory_saver |=
                self.state.settings.compact_javascript && self.state.settings.lean_streaming;
            if let Err(e) = engine::initialize(
                &self.profile.dir.join("WebView2"),
                self.extensions,
                compact,
                self.memory_saver,
                send(0),
            ) {
                self.initializing = false;
                self.engine_failed = true;
                self.profile_tool = None;
                return Err(format!("WebView2 could not start. Install or repair Microsoft Edge WebView2 Evergreen. {e}"));
            }
        }
        if let Some(env) = &self.env {
            // Visible candidates are rediscovered on every sync. Only explicitly
            // requested loads survive across creation slots.
            let capacity = self.creating.capacity(self.pressure);
            if visible.len() > 1 {
                let foreground = unsafe { GetForegroundWindow() };
                visible.sort_by_key(|id| {
                    let (wi, _, parent) = locations[id];
                    (parent != foreground, s.windows[wi].active != *id)
                });
            }
            for id in visible.into_iter().chain(self.eager.iter().copied()) {
                // Keep one slot available for a foreground switch when possible.
                let limit = if rects.contains_key(&id) {
                    capacity
                } else {
                    (capacity - 1).max(1)
                };
                if self.creating.0.len() >= limit {
                    break;
                }
                let Some(&(wi, ti, parent)) = locations.get(&id) else {
                    continue;
                };
                if self.live.contains_key(&id)
                    || self.creating.reserved(id)
                    || s.windows[wi].tabs[ti].failed
                {
                    continue;
                }
                let tab = &mut s.windows[wi].tabs[ti];
                tab.loading = true;
                tab.sleeping = false;
                tab.discarded = false;
                redraw.insert(s.windows[locations[&id].0].id);
                self.serial += 1;
                let token = self.serial;
                self.creating.0.push(Creation {
                    id,
                    token,
                    demand: if eager.contains(&id) {
                        Demand::Explicit
                    } else {
                        Demand::Visible
                    },
                });
                if let Err(e) = env.create(
                    parent as isize,
                    id,
                    self.profile.private,
                    &self.state.settings,
                    page_events(token, id),
                ) {
                    queue(Msg::Engine(
                        token,
                        Event::Error(Some(id), format!("Unable to create this tab. {e}")),
                    ));
                }
            }
            self.eager.retain(|id| {
                !self.creating.contains_key(id)
                    && locations
                        .get(id)
                        .is_some_and(|&(wi, ti, _)| !s.windows[wi].tabs[ti].failed)
            });
        }
        for id in redraw {
            if let (Some(w), Some(f)) = (s.window(id), self.frames.get_mut(&id)) {
                f.sync(w, &self.state.settings);
            }
        }
        self.retire_notices();
        self.start_profile_tool()
    }
    pub(super) fn focus_view(&self, wid: u64) {
        if let Some(w) = self.state.session.window(wid) {
            if let Some(session) = self.servo_tabs.get(&w.active).filter(|s| s.attached()) {
                session.focus();
            } else if let Some(tab) = self
                .settings_tabs
                .get(&w.active)
                .filter(|_| w.active_tab().is_some_and(|t| t.url == model::SETTINGS_URL))
            {
                tab.panel.focus();
            } else if let Some(l) = self.live.get(&w.active).filter(|_| {
                !self
                    .frames
                    .get(&wid)
                    .is_some_and(|frame| frame.showing_restore_preview(w.active))
            }) {
                unsafe {
                    let _ = l
                        .view
                        .controller
                        .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                }
            } else if let Some(f) = self.frames.get(&wid) {
                unsafe {
                    SetFocus(f.hwnd);
                }
            }
        }
    }
    pub(super) fn go(&mut self, wid: u64, input: &str) -> Result<(), String> {
        let Some(w) = self.state.session.window(wid) else {
            return Ok(());
        };
        let id = w.active;
        if settings_page::is_address(input) {
            return self.open_settings(wid, settings::StartAt::Appearance);
        }
        let url = navigation::resolve_for_settings(input, &self.state.settings)?;
        if !navigation::allowed(&url) {
            return Err("Only HTTP and HTTPS pages can be opened here.".into());
        }
        if self
            .native_attempts
            .get(&id)
            .is_some_and(|attempt| !attempt.matches_url(&url))
        {
            self.native_attempts.remove(&id);
        }
        self.revoke_restore_preview(wid, id);
        self.popup.hide();
        self.native_players.retain(|p| p.tab != id);
        self.servo_tabs.remove(&id);
        if crate::servo_tabs::chosen(self.state.settings.site_engine(&url)) {
            self.live.remove(&id);
        }
        if self.state.session.tab(id).is_none() {
            self.state.session.new_tab(wid, url, true);
        } else if let Some(l) = self.live.get(&id) {
            l.view
                .prepare_player(&url)
                .map_err(|_| "Could not prepare the local lightweight player.")?;
            l.view
                .navigate_address(&url)
                .map_err(|_| "Navigation was declined.")?;
            if let Some(t) = self.state.session.tab_mut(id) {
                t.loading = true;
                // Keep the current document's address until WebView2 reports
                // a different top-level source.
                self.frames[&wid].set_text(&t.url);
            }
        } else {
            if let Some(t) = self.state.session.tab_mut(id) {
                t.url = url;
                t.title.clear();
                t.failed = false;
                t.loading = true;
                t.scroll = 0;
                // A submitted address is explicit even if the user switches
                // away before the runtime or a creation slot becomes available.
                if !self.eager.contains(&id) {
                    self.eager.push_back(id);
                }
            }
            self.engine_failed = false;
        }
        self.focus_view(wid);
        self.dirty = true;
        self.sync()
    }
    // Feed items can update history, the title and playback while the user
    // scrolls. Keep native chrome current without reconciling the visibility,
    // zoom and lifecycle of every controller on each such notification.
    fn page_location(&self, id: u64) -> Option<(usize, usize)> {
        self.state
            .session
            .windows
            .iter()
            .enumerate()
            .find_map(|(wi, w)| w.tabs.iter().position(|t| t.id == id).map(|ti| (wi, ti)))
    }

    fn adjust_tab_volume(&self, wid: u64, id: u64, source: &str, percent: i8) {
        let Some(tab) = self
            .state
            .session
            .window(wid)
            .and_then(|window| window.visible_tabs().find(|tab| tab.id == id))
        else {
            return;
        };
        if tab.url != source
            || !tab.audio
            || tab.muted
            || tab.loading
            || tab.sleeping
            || tab.discarded
            || tab.failed
            || self
                .state
                .settings
                .muted_sites
                .contains(&navigation::origin(source))
        {
            return;
        }
        if let Some(player) = self
            .native_players
            .iter()
            .find(|p| p.tab == id && !p.pending)
        {
            player.adjust_tab_volume(percent);
        } else if let Some(live) = self.live.get(&id) {
            if !live.muted
                && live.suspended_at.is_none()
                && live
                    .view
                    .committed_document_source()
                    .is_some_and(|(current, document)| current == source && document.is_current())
            {
                media::adjust_playing_volume(&live.view.core, source, percent);
            }
        }
    }

    fn sync_page_chrome(&mut self, wi: usize, ti: usize) -> Result<(), String> {
        let window = &self.state.session.windows[wi];
        let tab = &window.tabs[ti];
        let id = tab.id;
        let Some(frame) = self.frames.get_mut(&window.id) else {
            return self.sync();
        };
        // Switching workspaces or leaving fullscreen rebuilds the snapshot
        // from the model. Keep both panes current even without a tab strip.
        if window.active == id
            || window.split == Some(id)
            || (!frame.fullscreen && tab.workspace == window.workspace)
        {
            frame.sync(window, &self.state.settings);
        }
        self.retire_notices();
        Ok(())
    }

    fn page_metadata(&mut self, token: u64, id: u64, first: Event) -> Result<(), String> {
        let Some((wi, ti)) = self.page_location(id) else {
            return Ok(());
        };
        let wid = self.state.session.windows[wi].id;
        // Consume only adjacent updates from this controller. Never hold the
        // queue borrow across a WebView call, or cross a document boundary.
        let adjacent = std::iter::from_fn(|| {
            QUEUE.with(|queue| {
                let mut queue = queue.borrow_mut();
                match queue.front()? {
                    Msg::Engine(
                        k,
                        Event::Title(tab, _)
                        | Event::Source {
                            id: tab,
                            new_document: false,
                            ..
                        },
                    ) if *k == token && *tab == id => {}
                    _ => return None,
                }
                let Msg::Engine(_, event) = queue.pop_front()? else {
                    unreachable!()
                };
                Some(event)
            })
        });
        let mut changed = false;
        let mut invalidated = false;
        let mut preview_revoked = false;
        // Bound work per dispatch so an active feed still yields to input.
        for event in std::iter::once(first).chain(adjacent).take(8) {
            match event {
                Event::Title(_, title) => {
                    let t = &mut self.state.session.windows[wi].tabs[ti];
                    if t.title != title {
                        t.title = title;
                        changed = true;
                    }
                }
                Event::Source {
                    url, new_document, ..
                } => {
                    let first_restore_source = self.frames.get(&wid).is_some_and(|frame| {
                        frame.keep_first_restore_source(id, &url, new_document)
                    });
                    if !invalidated && !first_restore_source {
                        preview_revoked |= self
                            .frames
                            .get(&wid)
                            .is_some_and(|frame| frame.clear_restore_preview(Some(id)));
                        if self.capture_pending.as_ref().is_some_and(|c| c.id == id) {
                            self.stop_capture();
                        }
                        ui::previews::clear(id);
                        invalidated = true;
                    }
                    let t = &mut self.state.session.windows[wi].tabs[ti];
                    let url_changed = t.url != url;
                    if !new_document && !url_changed {
                        continue;
                    }
                    let live = self.live.get_mut(&id).unwrap();
                    crate::segments::retire_on_source_change(&live.view.core, &url);
                    // Skip allocating and canonicalizing long feed cursors
                    // when the source proves its previously validated origin.
                    // Parse new documents and addresses outside that subset.
                    let same_origin = if !new_document && has_serialized_origin(&url, &live.origin)
                    {
                        true
                    } else {
                        let Some(parsed) = navigation::web_url(&url) else {
                            continue;
                        };
                        let origin = &parsed[..url::Position::BeforePath];
                        let same = live.origin == origin;
                        if !same {
                            ui::icons::clear(id);
                            origin.clone_into(&mut live.origin);
                        }
                        same
                    };
                    if url_changed {
                        if !t.loading {
                            live.navigation_count = live.navigation_count.max(2);
                        }
                        // A background feed can rewrite its history indefinitely.
                        // Invalidate outstanding probes and memory hints, but
                        // retain time hidden for the next fresh activity check.
                        let hidden = live.hidden.filter(|_| {
                            !new_document
                                && same_origin
                                && !live.shown
                                && !live.inspecting
                                && !t.loading
                                && !t.sleeping
                                && !t.audio
                        });
                        live.cancel_sleep(t);
                        if let Some(since) = hidden {
                            live.hidden = Some(since);
                        }
                        self.serial += 1;
                        live.epoch = self.serial;
                        t.scroll = 0;
                        t.url = url;
                    }
                    // Loading edges reconcile controllers separately. History
                    // edits during a long load still need only the local frame.
                    if new_document || !same_origin || self.auto_float.presenting(id) {
                        self.dirty = true;
                        return self.sync();
                    }
                    changed = true;
                }
                _ => unreachable!(),
            }
        }
        if preview_revoked {
            self.dirty |= changed;
            return self.sync();
        }
        if changed {
            self.dirty = true;
            return self.sync_page_chrome(wi, ti);
        }
        Ok(())
    }

    fn engine(&mut self, token: u64, event: Event) -> Result<(), String> {
        use Event::*;
        if self
            .profile_tool
            .is_some_and(|r| r.generation == Some(token))
        {
            match event {
                Created(_, view) => {
                    if let Some(request) = self.profile_tool.take() {
                        return self.finish_profile_tool(request, view);
                    }
                    return Ok(());
                }
                Error(_, text) => {
                    self.profile_tool = None;
                    return Err(text);
                }
                _ => return Ok(()),
            }
        }
        let id = match &event {
            Ready(_) | Error(..) | Created(..) => None,
            Icon(id, _)
            | Title(id, _)
            | Source { id, .. }
            | Audio(id, _)
            | CaptureRequested(id)
            | Loading(id, _)
            | Complete(id, _)
            | BackgroundLink(id, ..)
            | Popup(id, ..)
            | PopupClosed(id, _)
            | Notice(id, _)
            | NotificationPermission(id, _)
            | Action(id, _)
            | MediaKey(id)
            | Fullscreen(id, _)
            | Status(id, _)
            | NavigationBlocked(id, _)
            | ExternalAppRequested(id, _)
            | DownloadStarted(id)
            | DownloadWarning(id, _)
            | Failed(id) => Some(*id),
        };
        if let Some(id) = id {
            if self.live.get(&id).is_none_or(|l| l.generation != token) {
                return Ok(());
            }
            // Invalidate both the compositor lease and any queued decoder job
            // before processing navigation, including same-URL reloads.
            let first_restore_load = matches!(&event, Loading(_, true))
                && self.live[&id].navigation_count == 0
                && self
                    .restore_frame(id)
                    .is_some_and(|f| f.showing_restore_preview(id));
            if !first_restore_load
                && matches!(
                    &event,
                    Loading(..) | Complete(..) | Failed(_) | Audio(_, true)
                )
            {
                let revoked = self
                    .restore_frame(id)
                    .is_some_and(|frame| frame.clear_restore_preview(Some(id)));
                if revoked && matches!(&event, Audio(_, true)) {
                    if let Some(wid) = self.state.session.window_for_tab(id) {
                        queue(Msg::RestorePreview(wid));
                    }
                }
            }
            if !first_restore_load
                && matches!(&event, Loading(_, true) | Failed(_) | Audio(_, true))
            {
                if self.capture_pending.as_ref().is_some_and(|c| c.id == id) {
                    self.stop_capture();
                }
                ui::previews::clear(id);
            }
        }
        // NavigationCompleted normally queues this pair synchronously. Complete
        // already clears loading, so publish one snapshot and reconcile the
        // controllers once. Canceled loads can send a standalone loading edge.
        let event = if let Loading(id, false) = event {
            QUEUE.with(|queue| {
                let mut queue = queue.borrow_mut();
                match queue.front() {
                    Some(Msg::Engine(k, Complete(tab, ok))) if *k == token && *tab == id => {
                        let complete = Complete(id, *ok);
                        queue.pop_front();
                        complete
                    }
                    _ => event,
                }
            })
        } else {
            event
        };
        let session = &mut self.state.session;
        match event {
            Ready(e) => {
                e.set_password_saving_preference(
                    !self.password_saving_revoked && self.profile.password_saving(),
                );
                e.set_general_autofill_preference(
                    !self.general_autofill_revoked && self.profile.general_autofill(),
                );
                self.env = Some(e);
                self.initializing = false;
            }
            Error(Some(id), text) => {
                if self.creating.finish(id, token) {
                    if let Some(t) = session.tab_mut(id) {
                        t.failed = true;
                        t.loading = false;
                        t.title = "Tab unavailable — press F5 to retry".into();
                    }
                    self.sync()?;
                    return Err(text);
                }
            }
            Error(None, text) => {
                self.profile_tool = None;
                self.initializing = false;
                self.engine_failed = true;
                return Err(text);
            }
            Created(id, view) => {
                if !self.creating.finish(id, token) || self.live.contains_key(&id) {
                    // View::drop closes the unused hidden controller. Do this
                    // before refilling the slot, without starting navigation.
                    drop(view);
                    return self.sync();
                }
                let Some(wid) = session.window_for_tab(id) else {
                    drop(view);
                    return self.sync();
                };
                let Some(t) = session.tab_mut(id) else {
                    drop(view);
                    return self.sync();
                };
                let hwnd = self.frames[&wid].hwnd;
                if !navigation::allowed(&t.url)
                    && !self
                        .signins
                        .get(&id)
                        .is_some_and(|pending| pending.popup.starts_checkout_blank(&t.url))
                {
                    t.failed = !t.url.is_empty();
                    t.loading = false;
                    drop(view);
                    return self.sync();
                }
                t.sleeping = false;
                t.discarded = false;
                engine::video_link::register(
                    &view,
                    !self.profile.private,
                    crate::reddit::classic_link,
                    move |command, stamp| {
                        queue(Msg::LinkMenu(id, token, stamp, command));
                    },
                );
                let origin = navigation::origin(&t.url);
                let should_mute = t.muted || self.state.settings.muted_sites.contains(&origin);
                let mut muted = false;
                let signin = self.signins.remove(&id);
                let restore_scroll = !self.profile.private && signin.is_none() && t.scroll > 0;
                let sign_in = signin
                    .as_ref()
                    .map(|p| (p.opener, p.generation, Instant::now()));
                let focus_after_restore =
                    self.frames[&wid].watch_restored_navigation(wid, id, &view);
                // Resolve appearance for the accepted controller before its first navigation.
                let _ = view.update_page_theme(page_theme::prefers_dark(&self.state.settings));
                let result = view
                    .update_preferences(&self.state.settings)
                    .map_err(|_| "Could not activate this tab’s content filters.")
                    .and_then(|_| {
                        view.set_parent_window(Parent(hwnd))
                            .map_err(|_| "Unable to attach this page to its window.")
                    })
                    .and_then(|_| {
                        view.prepare_player(&t.url)
                            .map_err(|_| "Could not prepare the local lightweight player.")?;
                        // Apply restored mute before the page can start playing.
                        // Synchronization retries if the controller rejects it here.
                        muted = should_mute && apply_view_mute(&view, true);
                        if let Some(p) = signin {
                            return p
                                .popup
                                .attach(&view, id, p.opener, page_events(token, id))
                                .map_err(|_| {
                                    "Could not connect the pop-up. Retry from the original site."
                                });
                        }
                        view.navigate_address(&t.url)
                            .map_err(|_| "Could not open this address.")
                    });
                if let Err(message) = result {
                    t.failed = true;
                    t.loading = false;
                    drop(view);
                    self.sync()?;
                    return Err(message.into());
                }
                self.live.insert(
                    id,
                    Live {
                        sign_in,
                        view,
                        parent: hwnd,
                        hidden: None,
                        suspended_at: None,
                        suspended_manually: false,
                        page_appearance: None,
                        navigation_count: 0,
                        inspecting: false,
                        generation: token,
                        epoch: token,
                        shown: false,
                        bounds: None,
                        origin,
                        low: false,
                        normal_restore_pending: false,
                        manual_low: false,
                        probe: None,
                        restore_scroll,
                        focus_after_restore,
                        zoom: 1.,
                        muted,
                    },
                );
                // Selection can precede asynchronous controller creation.
                // Enter the page now that its surface is shown, provided
                // focus is still available in this frame.
                self.sync()?;
                if self
                    .state
                    .session
                    .window(wid)
                    .is_some_and(|w| w.active == id)
                    && self.live.get(&id).is_some_and(|live| {
                        live.generation == token && live.shown && live.parent == hwnd
                    })
                    && self.frames[&wid].can_focus_new_content()
                {
                    self.focus_view(wid);
                }
                return Ok(());
            }
            Source { id, .. } | Title(id, _) => return self.page_metadata(token, id, event),
            Icon(id, bytes) => {
                ui::icons::set(id, bytes);
                if !self.profile.private && ui::icons::contains(id) {
                    let origin = self
                        .live
                        .get(&id)
                        .map(|live| live.origin.as_str())
                        .unwrap_or("");
                    if self.bookmark_bar.has_origin(origin) {
                        ui::icons::remember_bookmark(id, origin.to_owned());
                        for frame in self.frames.values() {
                            frame.redraw_bookmark_icons(origin);
                        }
                    }
                }
                if let Some(frame) = session.window_for_tab(id).and_then(|w| self.frames.get(&w)) {
                    frame.redraw_tab(id);
                }
                return Ok(());
            }
            Audio(id, a) => {
                let Some((wi, ti)) = self.page_location(id) else {
                    return Ok(());
                };
                let t = &mut self.state.session.windows[wi].tabs[ti];
                t.audio = a;
                let l = self.live.get_mut(&id).unwrap();
                if a || !t.sleeping {
                    l.cancel_sleep(t);
                }
                return self.sync_page_chrome(wi, ti);
            }
            CaptureRequested(id) => {
                let Some((wi, ti)) = self.page_location(id) else {
                    return Ok(());
                };
                let live = self.live.get_mut(&id).unwrap();
                if !live.view.capture_blocks_reclaim() {
                    return Ok(());
                }
                let tab = &mut self.state.session.windows[wi].tabs[ti];
                live.cancel_sleep(tab);
                return self.sync_page_chrome(wi, ti);
            }
            Loading(id, on) => {
                let t = session.tab_mut(id).unwrap();
                t.loading = on;
                if on {
                    t.failed = false;
                    let l = self.live.get_mut(&id).unwrap();
                    self.serial += 1;
                    l.epoch = self.serial;
                    l.navigation_count = l.navigation_count.saturating_add(1);
                    l.cancel_sleep(t);
                    l.zoom = 0.;
                }
            }
            Complete(id, ok) => {
                let t = session.tab_mut(id).unwrap();
                t.loading = false;
                t.failed = !ok;
                let l = self.live.get_mut(&id).unwrap();
                let restore = std::mem::take(&mut l.restore_scroll) && l.navigation_count == 1;
                if ok {
                    if restore && l.view.document_stamp_for_source(&t.url).is_some() {
                        engine::media::restore_scroll(&l.view.core, &t.url, t.scroll);
                    }
                    if !self.profile.private {
                        library::visit(&mut self.state, id);
                        for frame in self.frames.values() {
                            frame.invalidate_side_panel(model::SidePanelSection::History);
                        }
                    }
                    self.check_page_translation_offer(id);
                }
                self.dirty = true;
            }
            Notice(id, notice) => {
                self.site_notice(id, notice);
                return Ok(());
            }
            NotificationPermission(id, request) => {
                self.notification_permission(id, request);
                return Ok(());
            }
            BackgroundLink(id, url, stamp) => {
                if self.closing.is_none()
                    && stamp.is_current()
                    && self.live.get(&id).is_some_and(|live| live.shown)
                {
                    if let Some(wid) = session.window_for_tab(id) {
                        let child = session.new_tab(wid, url, false);
                        self.eager.push_back(child);
                        self.dirty = true;
                    }
                }
            }
            PopupClosed(id, opener) => {
                if let Some(wid) = session.window_for_tab(id) {
                    let original = self.live.get(&id).and_then(|l| l.sign_in).is_some_and(
                        |(source, generation, _)| {
                            source == opener
                                && self
                                    .live
                                    .get(&source)
                                    .is_some_and(|l| l.generation == generation)
                        },
                    );
                    if original
                        && session.window(wid).is_some_and(|w| w.active == id)
                        && session.window_for_tab(opener) == Some(wid)
                    {
                        session.select(opener);
                    }
                    return self.request_close(wid, Operation::Tab(id));
                }
            }
            Popup(id, url, popup) => {
                if navigation::allowed(&url)
                    || popup
                        .as_ref()
                        .is_some_and(|popup| popup.starts_checkout_blank(&url))
                {
                    if let Some(wid) = session.window_for_tab(id) {
                        let child = session.new_tab(wid, url, !self.auto_float.presenting(id));
                        if let Some(popup) = popup {
                            if let Some(tab) = session.tab(child) {
                                self.signins.insert(
                                    child,
                                    PendingSignIn {
                                        opener: id,
                                        generation: token,
                                        url: tab.url.clone(),
                                        popup,
                                    },
                                );
                                self.eager.push_back(child);
                            }
                        }
                        self.dirty = true;
                    }
                }
            }
            MediaKey(id) => {
                if let Some(wid) = session.window_for_tab(id) {
                    self.media_key_from_pane(wid, id);
                }
                return Ok(());
            }
            Action(id, a) => {
                if let Some(wid) = session.window_for_tab(id) {
                    let w = session.window(wid).unwrap();
                    if w.active != id && w.split != Some(id) {
                        return Ok(());
                    }
                    if w.active != id {
                        session.select(id);
                        self.sync()?;
                    }
                    return self.action(wid, a, Some(id), None);
                }
                return Ok(());
            }
            Failed(id) => {
                self.live.remove(&id);
                if let Some(t) = session.tab_mut(id) {
                    t.failed = true;
                    t.loading = false;
                    t.audio = false;
                    t.title = "This tab stopped responding. Press F5 to restore.".into();
                }
            }
            Fullscreen(id, on) => {
                let Some(wid) = session.window_for_tab(id) else {
                    return Ok(());
                };
                let Some(frame) = self.frames.get_mut(&wid) else {
                    return Ok(());
                };
                if !on {
                    frame.page_fullscreen_changed(id, false);
                } else {
                    let Some(window) = session.window(wid) else {
                        return Ok(());
                    };
                    let secondary = !frame.fullscreen
                        && window.split == Some(id)
                        && window
                            .tabs
                            .iter()
                            .any(|tab| tab.id == id && tab.workspace == window.workspace);
                    let Some(live) = self
                        .live
                        .get(&id)
                        .filter(|live| live.shown && live.parent == frame.hwnd)
                    else {
                        return Ok(());
                    };
                    if unsafe { IsIconic(frame.hwnd) } == 0
                        && (window.active == id || secondary)
                        && live.view.has_fullscreen_element()
                    {
                        let windowed_sites = &self.state.settings.windowed_fullscreen_sites;
                        if !windowed_sites.is_empty()
                            && live
                                .view
                                .committed_document_source()
                                .is_some_and(|(source, _)| {
                                    windowed_sites.contains(&navigation::origin(&source))
                                })
                        {
                            // WebView2 has already accepted HTML fullscreen. Keep its
                            // element within the page viewport and leave chrome visible.
                            return Ok(());
                        }
                        frame.page_fullscreen_changed(id, true);
                        if secondary && frame.fullscreen {
                            // The full-window viewport follows the selected pane.
                            // Selecting the secondary keeps the other tab in the split.
                            session.select(id);
                        }
                    }
                }
            }
            DownloadStarted(id) => {
                if !engine::downloads::active(id) {
                    return Ok(());
                }
                let Some((wi, ti)) = self.page_location(id) else {
                    return Ok(());
                };
                let tab = &mut self.state.session.windows[wi].tabs[ti];
                let live = self.live.get_mut(&id).unwrap();
                if tab.sleeping || live.probe.is_some() || live.low {
                    live.cancel_sleep(tab);
                    return self.sync_page_chrome(wi, ti);
                }
                return Ok(());
            }
            DownloadWarning(id, warning) => {
                self.download_warning(id, warning);
                return Ok(());
            }
            NavigationBlocked(id, reason) => {
                self.navigation_block(id, reason);
                return Ok(());
            }
            ExternalAppRequested(id, request) => {
                self.confirm_external_app(id, request);
                return Ok(());
            }
            Status(id, text) => {
                let Some((wi, ti)) = self.page_location(id) else {
                    return Ok(());
                };
                let t = &mut self.state.session.windows[wi].tabs[ti];
                if !t.title.is_empty() || text.is_empty() {
                    return Ok(());
                }
                t.title = text;
                return self.sync_page_chrome(wi, ti);
            }
        }
        self.sync()
    }
    pub(super) fn handle(&mut self, msg: Msg) -> Result<(), String> {
        match msg {
            Msg::SystemResumed(at) => {
                self.last_system_resume = Some(at);
                return Ok(());
            }
            Msg::Thumbnail(id, epoch, capture, bytes) => {
                if !self
                    .capture_pending
                    .as_ref()
                    .is_some_and(|c| c.key == capture && c.id == id)
                {
                    return Ok(());
                }
                let restore = self
                    .capture_pending
                    .as_mut()
                    .and_then(|capture| capture.restore.take());
                self.stop_capture();
                if let Some(bytes) = bytes.filter(|_| {
                    !self.profile.private
                        && self.state.settings.tab_previews
                        && ui::previews::can_capture()
                        && restore.as_ref().is_none_or(|(url, stamp)| {
                            stamp.is_current()
                                && self
                                    .state
                                    .session
                                    .tab(id)
                                    .is_some_and(|tab| tab.url == url.as_ref())
                        })
                        && self
                            .live
                            .get(&id)
                            .is_some_and(|l| l.epoch == epoch && !l.shown)
                }) {
                    ui::previews::set(id, bytes, restore.map(|(url, _)| url));
                }
                return Ok(());
            }
            Msg::AutoFloat(check, playing) => return self.finish_auto_float(check, playing),
            Msg::PageTranslation(probe, language) => {
                return self.finish_page_translation(probe, language);
            }
            Msg::NoticeDismiss(serial) => {
                self.dismiss_notice(serial);
                return Ok(());
            }
            Msg::NoticePermissionChecked(serial, allowed) => {
                return self.notice_permission_checked(serial, allowed);
            }
            Msg::NoticeDone(serial, clicked) => {
                self.finish_notice(serial, clicked);
                return Ok(());
            }
            Msg::ResetKeys => {
                self.modifiers = [false; 3];
                self.popup.hide();
                return Ok(());
            }
            Msg::Exec(f) => {
                f();
                return Ok(());
            }
            Msg::Welcome(wid) => {
                if let Some(frame) = self.frames.get(&wid) {
                    self.import(wid, frame.hwnd, true)?;
                }
            }
            Msg::Engine(token, e) => return self.engine(token, e),
            Msg::Go(wid, url) => return self.go(wid, &url),
            Msg::SiteHistory(wid, origin) => {
                if let Some(frame) = self.frames.get(&wid).filter(|_| !self.profile.private) {
                    self.dirty = true;
                    let hwnd = frame.hwnd;
                    if library::history(hwnd, &mut self.state, wid, Some(&origin)).is_some() {
                        unsafe { SetForegroundWindow(hwnd) };
                    }
                }
            }
            Msg::CopyCleanAddress(wid, url) => {
                if self
                    .frames
                    .get(&wid)
                    .is_some_and(|frame| !platform::copy(frame.hwnd, &url))
                {
                    return Err("The clipboard is unavailable.".into());
                }
                return Ok(());
            }
            Msg::LinkMenu(id, generation, stamp, command) => {
                // Dispatch outside the COM callback. The tab can navigate or
                // be replaced while Chromium's menu or our prompt is open.
                let session = &self.state.session;
                let Some(wid) = session.window_for_tab(id) else {
                    return Ok(());
                };
                let (Some(frame), Some(window)) = (self.frames.get(&wid), session.window(wid))
                else {
                    return Ok(());
                };
                let valid = || {
                    self.closing.is_none()
                        && stamp.is_current()
                        && self.live.get(&id).is_some_and(|live| {
                            live.shown && live.generation == generation && live.parent == frame.hwnd
                        })
                };
                if !valid() {
                    return Ok(());
                }
                let secondary = !frame.fullscreen
                    && window.split == Some(id)
                    && window
                        .tabs
                        .iter()
                        .any(|tab| tab.id == id && tab.workspace == window.workspace);
                let visible_tab = window.active == id || secondary;
                match command {
                    engine::video_link::Command::CopyClean(url)
                    | engine::video_link::Command::CopyImageUrl(url)
                    | engine::video_link::Command::CopyHighlight(url) => {
                        if visible_tab && !platform::copy(frame.hwnd, &url) {
                            return Err("The clipboard is unavailable.".into());
                        }
                    }
                    engine::video_link::Command::EstimatedDislikes(video) => {
                        if visible_tab {
                            crate::dislikes::open(
                                frame.hwnd,
                                wid,
                                id,
                                video,
                                &frame.dislike_cache,
                                &stamp.document,
                            );
                        }
                    }
                    engine::video_link::Command::OpenVideo(website) => {
                        if !self.profile.private && window.active == id {
                            let request = webrust2_routes::offer_video(frame.hwnd, &website)?;
                            if let Some(request) = request.filter(|_| valid()) {
                                return request.open_window();
                            }
                        }
                    }
                    engine::video_link::Command::OpenClassicReddit(url) => {
                        if visible_tab {
                            return self.handle(Msg::DroppedLink(wid, url));
                        }
                    }
                    engine::video_link::Command::ReverseImageSearch(url) => {
                        if visible_tab {
                            let Some(image) = engine::image_search::PublicImage::parse(&url) else {
                                return Ok(());
                            };
                            let prompt = format!(
                                "Send this image URL to TinEye (tineye.com) and open the results in a new tab?\n\n{}",
                                image.as_str()
                            );
                            if dialog::confirm(frame.hwnd, "Search image with TinEye", &prompt)
                                && valid()
                            {
                                return self
                                    .handle(Msg::DroppedLink(wid, image.tineye_destination()));
                            }
                        }
                    }
                    engine::video_link::Command::SearchSelection(text) => {
                        if visible_tab {
                            let url =
                                navigation::search_selection(&text, &self.state.settings.search)?;
                            return self.handle(Msg::DroppedLink(wid, url));
                        }
                    }
                }
                return Ok(());
            }
            Msg::SearchDroppedText(wid, text) => {
                if self.closing.is_some() || self.state.session.window(wid).is_none() {
                    return Ok(());
                }
                let Ok(url) = navigation::search_selection(&text, &self.state.settings.search)
                else {
                    return Ok(());
                };
                return self.handle(Msg::DroppedLink(wid, url));
            }
            Msg::DroppedLink(wid, url) => {
                if self.state.session.window(wid).is_none()
                    || !navigation::web_url(&url).is_some_and(|u| {
                        u.scheme() == "https" && u.username().is_empty() && u.password().is_none()
                    })
                {
                    return Ok(());
                }
                self.popup.hide();
                self.state.session.new_tab(wid, url, true);
                self.engine_failed = false;
                self.dirty = true;
                self.sync()?;
                self.focus_view(wid);
                return Ok(());
            }
            Msg::SidePanel(wid, command) => return self.side_panel_command(wid, command),
            Msg::BookmarkDroppedLink(wid, url) => {
                if self.profile.private
                    || self.closing.is_some()
                    || self.state.session.window(wid).is_none()
                {
                    return Ok(());
                }
                let Some(frame) = self.frames.get(&wid) else {
                    return Ok(());
                };
                self.popup.hide();
                if library::bookmark_dropped_link(frame.hwnd, &mut self.state, &url) {
                    self.dirty = true;
                    self.refresh_bookmark_bar();
                    self.sync()?;
                }
                return Ok(());
            }
            Msg::BookmarkBarMove(wid, source, destination) => {
                if !self.profile.private
                    && self.closing.is_none()
                    && self.frames.contains_key(&wid)
                    && crate::bookmark_bar_order::apply(&mut self.state, source, destination)
                {
                    self.dirty = true;
                    self.refresh_bookmark_bar();
                    return self.sync();
                }
                return Ok(());
            }
            Msg::RefreshAppearance(wid) => {
                if let Some(frame) = self.frames.get(&wid) {
                    frame.refresh_system_appearance();
                    self.popup.refresh_theme();
                    self.refresh_system_page_theme();
                }
                return Ok(());
            }
            Msg::Resize(wid) => {
                if self.resize_automatic_float(wid) {
                    return Ok(());
                }
                let Some(frame) = self.frames.get(&wid) else {
                    return Ok(());
                };
                let (moved, relayout) = frame.take_resize();
                self.popup.hide();
                self.dirty = true;
                if let Some(w) = self.state.session.window(wid).filter(|_| moved) {
                    for id in [Some(w.active), w.split].into_iter().flatten() {
                        if let Some(v) = self
                            .live
                            .get(&id)
                            .filter(|v| v.shown && v.parent == frame.hwnd)
                        {
                            unsafe {
                                let _ = v.view.controller.NotifyParentWindowPositionChanged();
                            }
                        }
                    }
                }
                if !relayout {
                    return Ok(());
                }
            }
            Msg::RestorePreview(wid) => {
                if !self.frames.contains_key(&wid) {
                    return Ok(());
                }
            }
            Msg::Close(wid) => {
                if self.return_auto_float(wid)? {
                    return Ok(());
                }
                return self.request_close(wid, Operation::Window);
            }
            Msg::UnloadChecked(check, risk, scroll) => {
                return self.finish_unload(*check, risk, scroll)
            }
            Msg::Checked(token, id, risk, scroll) => return self.checked(token, id, risk, scroll),
            Msg::NavigationHistory(wid, back) => self.request_navigation_history(wid, back),
            Msg::NavigationHistoryReady(reply) => self.show_navigation_history(reply),
            Msg::Act(wid, a) => return self.action(wid, a, None, None),
            Msg::SelectTabs(wid, tab, gesture) => {
                if let (Some(frame), Some(window)) =
                    (self.frames.get(&wid), self.state.session.window(wid))
                {
                    self.popup.hide();
                    frame.select_tabs(window, tab, gesture);
                }
            }
            Msg::EditSites(wid) => {
                if let Some(frame) = self.frames.get(&wid) {
                    if let Some(sites) =
                        wizard::setup::choose_sites(frame.hwnd, &self.state.settings)
                    {
                        self.state.settings.home_sites = sites;
                        self.dirty = true;
                        self.sync()?;
                    }
                }
            }
            Msg::ToggleAds(wid) => {
                if let Some(frame) = self.frames.get(&wid) {
                    let mut next = self.state.settings.clone();
                    next.block_ads = !next.block_ads;
                    self.apply_preferences(wid, frame.hwnd, next, None);
                }
            }
            Msg::ExtensionSettings(wid) => {
                if self.profile.private {
                    return Ok(());
                }
                self.modifiers = [false; 3];
                return self.open_settings(wid, settings::StartAt::Extensions);
            }
            Msg::SettingsApply(origin, id, proposed, follow) => {
                let Some(tab) = self.settings_tabs.get(&id) else {
                    return Ok(());
                };
                let Some(wid) = self.state.session.window_for_tab(id) else {
                    return Ok(());
                };
                if (origin != wid && tab.wid != wid)
                    || self
                        .state
                        .session
                        .tab(id)
                        .is_none_or(|t| t.url != model::SETTINGS_URL)
                {
                    return Ok(());
                }
                let Some(frame) = self.frames.get(&wid) else {
                    return Ok(());
                };
                if let Some(next) = tab.panel.merge(&self.state.settings, &proposed) {
                    self.apply_preferences(wid, frame.hwnd, next, follow);
                }
            }
            Msg::TabWheel(wid, steps) => {
                let destination = self.state.session.window(wid).and_then(|window| {
                    window
                        .cycle_destination(steps)
                        .filter(|&tab| tab != window.active)
                });
                if let Some(tab) = destination {
                    return self.action(wid, Action::Select(tab), None, None);
                }
                return Ok(());
            }
            Msg::TabVolume(wid, id, source, percent) => {
                self.adjust_tab_volume(wid, id, &source, percent);
                return Ok(());
            }
            Msg::AccessibilitySelect(wid, tab) => return self.select_accessible_tab(wid, tab),
            Msg::MediaControlsReady(result) => return self.finish_media_controls(result),
            Msg::ExtensionPages(id, pages) => {
                if !self.profile.private && self.extensions {
                    let settings = &mut self.state.settings;
                    if let Some(pages) = pages {
                        settings.extension_pages.insert(id, pages.paths());
                    } else {
                        settings.extension_pages.remove(&id);
                        settings.extension_pins.retain(|pin| pin != &id);
                    }
                    let inventory = settings.toolbar_extensions.clone();
                    let relayout = extension_ui::pins::update_visible(settings, &inventory);
                    self.dirty = true;
                    if relayout {
                        return self.sync();
                    }
                }
                return Ok(());
            }
            Msg::ExtensionPin(id, name) => {
                if !self.profile.private && self.extensions {
                    extension_ui::pins::set(&mut self.state.settings, id, name);
                    self.dirty = true;
                    return self.sync();
                }
                return Ok(());
            }
            Msg::ExtensionPinInventory(inventory) => {
                if !self.profile.private
                    && self.extensions
                    && extension_ui::pins::update_visible(&mut self.state.settings, &inventory)
                {
                    return self.sync();
                }
                return Ok(());
            }
            Msg::TransportSnapshot(cookie, snapshot) => {
                self.accept_transport_snapshot(cookie, snapshot);
                return Ok(());
            }
            Msg::TransportButton(wid, cookie, command) => {
                self.transport_button(wid, cookie, command);
                return Ok(());
            }
            Msg::MediaKeyReady(request) => {
                self.media_key_ready(request);
                return Ok(());
            }
            Msg::MediaKey(wid, command) => {
                self.media_key(wid, command);
                return Ok(());
            }
            Msg::At(wid, a, x, y) => return self.action(wid, a, None, Some((x, y))),
            Msg::SplitDrop {
                wid,
                dragged,
                active,
                on_left,
            } => {
                // Input was captured against a snapshot. Never rearrange a
                // different window or newly active tab after a queued change.
                if self.frames.get(&wid).is_none_or(|frame| frame.fullscreen)
                    || !self
                        .state
                        .session
                        .window(wid)
                        .is_some_and(|window| window.active == active)
                    || !self.state.session.split_drop(wid, dragged, on_left)
                {
                    return Ok(());
                }
                self.dirty = true;
            }
            Msg::PeekGroup(wid, id, gid) => {
                if let (Some(frame), Some(window)) =
                    (self.frames.get(&wid), self.state.session.window_mut(wid))
                {
                    frame.peek_group(window, &self.state.settings, id, gid);
                }
                return Ok(());
            }
            Msg::SnapDrag(wid, action, to, index, group, x, y, grip) => {
                let Some(src) = self.frames.get(&wid) else {
                    return Ok(());
                };
                if !src.owns_drag(action) || wid == to {
                    return Ok(());
                }
                let Some(dest) = self.frames.get(&to).filter(|f| !f.fullscreen) else {
                    return Ok(());
                };
                let Some(old) = dest.drag_layout() else {
                    return Ok(());
                };
                let Some(w) = self.state.session.window(wid) else {
                    return Ok(());
                };
                let Some(slot) = w.tabs.iter().position(|t| match action {
                    Action::Select(id) => t.id == id,
                    Action::ToggleGroup(gid) => t.group == Some(gid) && t.workspace == w.workspace,
                    _ => false,
                }) else {
                    return Ok(());
                };
                let fallback = frame::DragOrigin {
                    receiver: None,
                    solo: match action {
                        Action::ToggleGroup(gid) => w.tabs.iter().all(|t| t.group == Some(gid)),
                        _ => w.tabs.len() == 1,
                    },
                    bounds: src.bounds().or(w.bounds),
                    window: wid,
                    index: slot,
                    active: w.active,
                    group: w.tabs[slot].group,
                    split: w.split,
                    pair: w.streaming_pair,
                };
                // A rejected group transfer must leave the original capture and drag intact.
                let payload = match action {
                    Action::ToggleGroup(gid) => {
                        let receiver = self.state.session.window(to).map(|w| (to, w.active));
                        if !self.state.session.transfer_dragged_group(
                            wid,
                            gid,
                            to,
                            index,
                            src.receiver_selection(wid),
                        ) {
                            return Ok(());
                        }
                        let mut origin = src.take_drag_origin().unwrap_or(fallback);
                        origin.receiver = receiver;
                        frame::Payload::Group(gid, origin)
                    }
                    Action::Select(id) => {
                        // Keep a collapsed label under the cursor during handoff. Selecting
                        // a member now would expand it before the hover delay.
                        let (index, group) = self
                            .state
                            .session
                            .window(to)
                            .and_then(|target| {
                                let gid = group?;
                                if !target.groups.iter().any(|g| g.id == gid && g.collapsed) {
                                    return None;
                                }
                                let last = target.tabs.iter().rposition(|t| {
                                    t.group == group
                                        && t.workspace == target.workspace
                                        && t.pinned == w.tabs[slot].pinned
                                })?;
                                Some((last + 1, None))
                            })
                            .unwrap_or((index, group));
                        let mut origin = src.take_drag_origin().unwrap_or(fallback);
                        origin.leave_receiver(&mut self.state.session, wid, id);
                        origin.receiver = self.state.session.window(to).map(|w| (to, w.active));
                        self.state.session.place_dragged_tab(id, to, index, group);
                        frame::Payload::Tab(id, origin)
                    }
                    _ => return Ok(()),
                };
                // SetCapture synchronously cancels the previous frame's press.
                dest.capture_drag();
                self.dirty = true;
                self.sync()?;
                if let Some(frame) = self.frames.get(&to) {
                    unsafe {
                        SetForegroundWindow(frame.hwnd);
                    }
                    frame.snap_drag(payload, grip, (x, y), old, group);
                }
                return Ok(());
            }
            Msg::ReturnTab(wid, id, mut origin, split_side) => {
                let s = &mut self.state.session;
                if s.window_for_tab(id) != Some(wid) {
                    return Ok(());
                }
                origin.leave_receiver(s, wid, id);
                if origin.solo && s.window(origin.window).is_none() {
                    let Some(restored) = s.detach(id) else {
                        return Ok(());
                    };
                    origin.window = restored;
                    if let Some(w) = s.window_mut(restored) {
                        w.bounds = origin.bounds;
                    }
                }
                if s.window(origin.window).is_none() {
                    return Ok(());
                }
                s.move_tab(id, origin.window, origin.index);
                if let Some(w) = s.window_mut(origin.window) {
                    let group = origin
                        .group
                        .filter(|g| w.groups.iter().any(|item| item.id == *g));
                    if let Some(t) = w.tabs.iter_mut().find(|t| t.id == id) {
                        t.group = group;
                    }
                    let present = |id| {
                        w.tabs
                            .iter()
                            .any(|t| t.id == id && t.workspace == w.workspace)
                    };
                    if present(origin.active) {
                        w.active = origin.active;
                    }
                    w.split = origin.split.filter(|&v| v != w.active && present(v));
                    w.streaming_pair = origin.pair.filter(|pair| pair.iter().copied().all(present));
                }
                if let Some(on_left) = split_side {
                    s.split_drop(origin.window, id, on_left);
                }
                self.dirty = true;
                self.sync()?;
                if let Some(frame) = self.frames.get(&origin.window) {
                    unsafe {
                        SetForegroundWindow(frame.hwnd);
                    }
                }
                self.focus_view(origin.window);
                return Ok(());
            }
            Msg::TearOff(wid, id, x, y, live, grip) => {
                let Some(src) = self.frames.get(&wid).filter(|f| !f.fullscreen) else {
                    return Ok(());
                };
                let action = Action::Select(id);
                if live && !src.owns_drag(action) {
                    return Ok(());
                }
                let Some(w) = self.state.session.window(wid) else {
                    return Ok(());
                };
                let Some(index) = w.tabs.iter().position(|t| t.id == id) else {
                    return Ok(());
                };
                let mut origin = src.take_drag_origin().unwrap_or_else(|| frame::DragOrigin {
                    receiver: None,
                    solo: w.tabs.len() == 1,
                    bounds: src.bounds().or(w.bounds),
                    window: wid,
                    index,
                    active: w.active,
                    group: w.tabs[index].group,
                    split: w.split,
                    pair: w.streaming_pair,
                });
                let dest = if w.tabs.len() == 1 {
                    if !live {
                        if let Some(bounds) =
                            src.tear_off_bounds((x, y), action, grip, w, &self.state.settings)
                        {
                            src.move_to_drop(bounds);
                            self.dirty = true;
                        }
                    }
                    wid
                } else {
                    origin.leave_receiver(&mut self.state.session, wid, id);
                    if let Some(t) = self.state.session.tab_mut(id) {
                        t.group = None;
                    }
                    let Some(dest) = self.state.session.detach(id) else {
                        return Ok(());
                    };
                    if let Some(w) = self.state.session.window_mut(dest) {
                        w.bounds =
                            src.tear_off_bounds((x, y), action, grip, w, &self.state.settings);
                    }
                    self.dirty = true;
                    self.sync()?;
                    dest
                };
                if let Some(frame) = self.frames.get(&dest) {
                    unsafe {
                        SetForegroundWindow(frame.hwnd);
                    }
                    if live {
                        frame.begin_live_drag(frame::Payload::Tab(id, origin), grip, x, y);
                    } else if self.state.session.tab(id).is_some_and(|t| t.url.is_empty()) {
                        frame.focus_address();
                    } else {
                        self.focus_view(dest);
                    }
                }
                return Ok(());
            }
            Msg::GroupDrop(wid, id, target) => {
                let session = &mut self.state.session;
                let Some(window) = session.window(wid) else {
                    return Ok(());
                };
                let member = |key| {
                    window
                        .tabs
                        .iter()
                        .find(|t| t.id == key && !t.pinned && t.workspace == window.workspace)
                };
                let (Some(tab), Some(other)) = (member(id), member(target)) else {
                    return Ok(());
                };
                if id == target || (tab.group.is_some() && tab.group == other.group) {
                    return Ok(());
                }
                let existing = other.group;
                let (anchor, joining) = if existing.is_none()
                    && tab.group.is_none()
                    && window
                        .tabs
                        .iter()
                        .find(|t| t.id == id || t.id == target)
                        .is_some_and(|t| t.id == id)
                {
                    (id, target)
                } else {
                    (target, id)
                };
                let name = String::new();
                let Some(group) = existing
                    .or_else(|| session.create_group(anchor, name, model::AUTO_GROUP_COLOR.into()))
                else {
                    return Ok(());
                };
                session.set_group(joining, Some(group));
                session.suggest_group_name(wid, group);
                session.select(id);
                self.dirty = true;
                self.sync()?;
                if existing.is_none() {
                    queue(Msg::Act(wid, Action::EditGroup(group)));
                }
            }
            Msg::CancelGroup(wid, gid, origin) => {
                let session = &mut self.state.session;
                let to = if wid == origin.window {
                    // The group snapped back to its starting window at a different slot.
                    let Some(w) = session.window(wid) else {
                        return Ok(());
                    };
                    let mut others = w
                        .tabs
                        .iter()
                        .filter(|t| t.group != Some(gid))
                        .enumerate()
                        .filter(|(_, t)| t.workspace == w.workspace);
                    let mut anchor = None;
                    for (index, tab) in &mut others {
                        let after = index < origin.index;
                        anchor = Some((
                            tab.group
                                .map_or(Action::Select(tab.id), Action::ToggleGroup),
                            after,
                        ));
                        if !after {
                            break;
                        }
                    }
                    if let Some((anchor, after)) = anchor {
                        session.reorder_group(wid, gid, anchor, after);
                    }
                    wid
                } else if let Some(target) = session.window(origin.window) {
                    let at = origin.index.min(target.tabs.len());
                    let restore = origin.receiver.filter(|r| r.0 == wid).map(|r| r.1);
                    if !session.transfer_dragged_group(wid, gid, origin.window, at, restore) {
                        return Ok(());
                    }
                    origin.window
                } else if origin.solo {
                    let restore = origin.receiver.filter(|r| r.0 == wid).map(|r| r.1);
                    let Some(restored) = session.detach_dragged_group(wid, gid, restore) else {
                        return Ok(());
                    };
                    if let Some(w) = session.window_mut(restored) {
                        w.bounds = origin.bounds;
                    }
                    restored
                } else {
                    return Ok(());
                };
                if let Some(w) = session.window_mut(to) {
                    let present = |id| {
                        w.tabs
                            .iter()
                            .any(|t| t.id == id && t.workspace == w.workspace)
                    };
                    if present(origin.active) {
                        w.active = origin.active;
                    }
                    w.split = origin.split.filter(|&v| v != w.active && present(v));
                    w.streaming_pair = origin.pair.filter(|pair| pair.iter().copied().all(present));
                }
                self.dirty = true;
                self.sync()?;
                if let Some(frame) = self.frames.get(&to) {
                    unsafe {
                        SetForegroundWindow(frame.hwnd);
                    }
                }
                return Ok(());
            }
            Msg::TearGroup(wid, gid, x, y, live, grip) => {
                let Some(src) = self.frames.get(&wid).filter(|f| !f.fullscreen) else {
                    return Ok(());
                };
                let action = Action::ToggleGroup(gid);
                if live && !src.owns_drag(action) {
                    return Ok(());
                }
                let Some(window) = self.state.session.window(wid) else {
                    return Ok(());
                };
                let Some(index) = window
                    .tabs
                    .iter()
                    .position(|t| t.group == Some(gid) && t.workspace == window.workspace)
                else {
                    return Ok(());
                };
                let origin = src.take_drag_origin().unwrap_or_else(|| frame::DragOrigin {
                    receiver: None,
                    solo: window.tabs.iter().all(|t| t.group == Some(gid)),
                    bounds: src.bounds().or(window.bounds),
                    window: wid,
                    index,
                    active: window.active,
                    group: Some(gid),
                    split: window.split,
                    pair: window.streaming_pair,
                });
                let dest = if window.tabs.iter().all(|t| t.group == Some(gid)) {
                    if !live {
                        if let Some(bounds) =
                            src.tear_off_bounds((x, y), action, grip, window, &self.state.settings)
                        {
                            src.move_to_drop(bounds);
                            self.dirty = true;
                        }
                    }
                    wid
                } else {
                    let restore = origin.receiver.filter(|r| r.0 == wid).map(|r| r.1);
                    let Some(dest) = self.state.session.detach_dragged_group(wid, gid, restore)
                    else {
                        return Ok(());
                    };
                    if let Some(w) = self.state.session.window_mut(dest) {
                        w.bounds =
                            src.tear_off_bounds((x, y), action, grip, w, &self.state.settings);
                    }
                    self.dirty = true;
                    self.sync()?;
                    dest
                };
                if let Some(frame) = self.frames.get(&dest) {
                    unsafe {
                        SetForegroundWindow(frame.hwnd);
                    }
                    if live {
                        frame.begin_live_drag(frame::Payload::Group(gid, origin), grip, x, y);
                    } else {
                        self.focus_view(dest);
                    }
                }
                return Ok(());
            }
            Msg::TransferGroup(wid, gid, to, index) => {
                if !self.frames.contains_key(&wid)
                    || !self.frames.contains_key(&to)
                    || !self.state.session.transfer_group(wid, gid, to, index)
                {
                    return Ok(());
                }
                self.dirty = true;
                self.sync()?;
                if let Some(frame) = self.frames.get(&to) {
                    unsafe {
                        SetForegroundWindow(frame.hwnd);
                    }
                }
                self.focus_view(to);
                return Ok(());
            }
            Msg::MoveGroup(wid, gid, anchor, after) => {
                self.dirty |= self.state.session.reorder_group(wid, gid, anchor, after);
            }
            Msg::Drag(wid, id, to, index, group) => {
                if self.state.session.window_for_tab(id) != Some(wid)
                    || !self.frames.contains_key(&to)
                {
                    return Ok(());
                }
                self.state.session.place_dragged_tab(id, to, index, group);
                self.dirty = true;
                if wid != to {
                    self.sync()?;
                    if let Some(frame) = self.frames.get(&to) {
                        unsafe {
                            SetForegroundWindow(frame.hwnd);
                        }
                    }
                    self.focus_view(to);
                    return Ok(());
                }
            }
            Msg::Edit(wid) => {
                if let Some(f) = self.frames.get(&wid) {
                    if unsafe { GetFocus() } == f.edit {
                        if f.address_is_composing() {
                            self.popup.hide();
                            return Ok(());
                        }
                        let value = f.text();
                        if value.trim().is_empty() {
                            self.popup.hide()
                        } else {
                            self.popup.show(
                                f.hwnd,
                                f.edit,
                                wid,
                                crate::site_search::rows(&value, &self.state, f.search_site()),
                            );
                            let settings = &self.state.settings;
                            if settings.live_predictions && !self.profile.private {
                                if let Some(site) = f.search_site().or_else(|| {
                                    settings
                                        .search
                                        .eq_ignore_ascii_case("Google")
                                        .then_some(crate::site_search::Site::Google)
                                }) {
                                    self.popup.request(site, &value);
                                }
                            }
                        }
                    }
                }
                return Ok(());
            }
            Msg::Blur(wid) => {
                self.popup.hide();
                self.modifiers = [false; 3];
                if !self.frames.contains_key(&wid) {
                    return Ok(());
                }
            }
            Msg::ProbeReady(id, token) => {
                self.probe_ready(id, token);
                return Ok(());
            }
            Msg::Probe(id, token, snap, manual) => {
                self.probed(id, token, snap, manual);
                self.pump_reclaim();
                return Ok(());
            }
            Msg::Slept(id, token, ok) => {
                self.slept(id, token, ok);
                self.pump_reclaim();
            }
            Msg::ScreenShare(origin, blocked) => {
                if origin.is_empty() || navigation::origin(&origin) != origin {
                    return Ok(());
                }
                let s = &mut self.state.settings;
                if blocked {
                    s.blocked_screen_share.insert(origin);
                } else {
                    s.blocked_screen_share.remove(&origin);
                }
                self.dirty = true;
                let mut missed = false;
                for l in self.live.values() {
                    missed |= l.view.update_preferences(s).is_err()
                        || !l.view.screen_share_control_available();
                }
                if missed {
                    return Err("Some tabs could not apply the screen sharing policy. Close them and reopen them before continuing.".into());
                }
            }
            Msg::SetSiteEngine(id, url, choice) => self.apply_site_engine(id, &url, choice)?,
            Msg::SetCompatibilityMode {
                tab,
                origin,
                enabled,
                document,
            } => self.apply_site_compatibility(tab, &origin, enabled, &document)?,
            Msg::SetSiteSetting {
                tab,
                origin,
                setting,
                document,
            } => self.apply_site_setting(tab, &origin, setting, &document)?,
            Msg::Cleared(wid, ok) => {
                // A bookmark could have been deleted while WebView2 was clearing data.
                self.bookmark_undo.clear();
                if !ok {
                    return Err("WebView2 could not clear all selected data.".into());
                }
                engine::downloads::clear_recent_files();
                if let Some(store) = &self.store {
                    store.clear_download_sources()?;
                }
                self.state.history = Vec::new();
                self.state.session.closed.clear();
                self.state.session.closed_windows.clear();
                self.dirty = true;
                self.save()?;
                if let Some(s) = &self.store {
                    s.clear_backups()?;
                }
                if let Some(f) = self.frames.get(&wid) {
                    dialog::info(f.hwnd,"Privacy","History, cached files, site data and session backups were cleared. Open tabs and bookmarks remain.");
                }
            }
            Msg::SavedPasswordsCleared(wid, ok) => {
                if let Some(frame) = self.frames.get(&wid) {
                    site_ui::report_saved_password_cleanup(frame.hwnd, ok);
                }
            }
            Msg::SavedAutofillCleared(wid, ok) => {
                if let Some(frame) = self.frames.get(&wid) {
                    site_ui::report_saved_autofill_cleanup(frame.hwnd, ok);
                }
            }
        }
        self.sync()
    }
}

#[cfg(test)]
mod feed_tests {
    use super::{compact_feed_tail, has_serialized_origin, Event, Msg, VecDeque};

    #[test]
    fn feed_cursor_fast_path_requires_the_exact_validated_authority() {
        let origin = "https://feed.test:8443";
        let long_cursor = format!("{origin}/posts?cursor={}#post", "a%2Fb".repeat(8192));
        for address in [
            long_cursor.as_str(),
            "https://feed.test:8443//other.test/path",
            "https://feed.test:8443/%2E%2E/item",
        ] {
            assert!(has_serialized_origin(address, origin));
            let parsed = model::navigation::web_url(address).unwrap();
            assert_eq!(&parsed[..url::Position::BeforePath], origin);
        }
        for address in [
            "https://feed.test:8443.other.test/posts",
            "https://feed.test:8443@other.test/posts",
            "https://feed.test:84430/posts",
            "https://feed.test:8443?cursor=1",
            "https://feed.test:8443/with space",
            "https://feed.test:8443/path\\separator",
            "https://feed.test:8443/posts\nnext",
            "https://feed.test:8443/posts\u{202e}",
        ] {
            assert!(!has_serialized_origin(address, origin), "{address:?}");
        }
        assert!(!has_serialized_origin("/posts", ""));
    }

    fn source(token: u64, url: &str, new_document: bool) -> Msg {
        Msg::Engine(
            token,
            Event::Source {
                id: 1,
                url: url.into(),
                new_document,
            },
        )
    }

    #[test]
    fn backlogged_feed_keeps_a_return_hop_and_the_latest_title() {
        let mut messages = VecDeque::new();
        for n in 0..101 {
            let url = if n % 2 == 0 {
                "https://feed.test/a"
            } else {
                "https://feed.test/b"
            };
            messages.push_back(source(7, url, false));
            compact_feed_tail(&mut messages, 7, 1);
        }
        messages.push_back(source(7, "https://feed.test/a", false));
        messages.push_back(Msg::Engine(7, Event::Title(1, "Latest".into())));
        compact_feed_tail(&mut messages, 7, 1);
        assert_eq!(messages.len(), 3);
        assert!(matches!(
            &messages[0], Msg::Engine(_, Event::Source { url, .. }) if url.ends_with("/b")
        ));
        assert!(matches!(
            &messages[1], Msg::Engine(_, Event::Source { url, .. }) if url.ends_with("/a")
        ));
        assert!(matches!(&messages[2], Msg::Engine(_, Event::Title(1, _))));
    }

    #[test]
    fn interleaved_title_survives_return_navigation_without_duplicate_urls() {
        let mut messages = VecDeque::from([
            source(7, "https://feed.test/a", false),
            source(7, "https://feed.test/b", false),
            Msg::Engine(7, Event::Title(1, "Feed".into())),
            source(7, "https://feed.test/a", false),
        ]);
        compact_feed_tail(&mut messages, 7, 1);
        assert_eq!(messages.len(), 3);
        assert!(matches!(
            &messages[0], Msg::Engine(_, Event::Source { url, .. }) if url.ends_with("/b")
        ));
        assert!(matches!(
            &messages[1], Msg::Engine(7, Event::Title(1, text)) if text == "Feed"
        ));
        assert!(matches!(
            &messages[2], Msg::Engine(_, Event::Source { url, .. }) if url.ends_with("/a")
        ));
    }

    #[test]
    fn duplicate_source_across_a_title_keeps_the_latest_event_order() {
        let mut messages = VecDeque::from([
            source(7, "https://feed.test/a", false),
            Msg::Engine(7, Event::Title(1, "Current".into())),
            source(7, "https://feed.test/a", false),
        ]);
        compact_feed_tail(&mut messages, 7, 1);
        assert_eq!(messages.len(), 2);
        assert!(matches!(&messages[0], Msg::Engine(7, Event::Title(1, _))));
        assert!(matches!(&messages[1], Msg::Engine(7, Event::Source { .. })));
    }

    #[test]
    fn feed_compaction_respects_navigation_and_controller_boundaries() {
        for middle in [
            source(7, "https://feed.test/b", true),
            source(8, "https://feed.test/b", false),
            source(7, "https://feed.test.evil/b", false),
            source(7, "https://feed.test@other.test/b", false),
            Msg::Engine(8, Event::Title(1, "Other controller".into())),
            Msg::Engine(7, Event::Title(2, "Other tab".into())),
            Msg::Engine(7, Event::Loading(1, true)),
        ] {
            let mut messages = VecDeque::from([
                source(7, "https://feed.test/a", false),
                middle,
                source(7, "https://feed.test/a", false),
            ]);
            compact_feed_tail(&mut messages, 7, 1);
            assert_eq!(messages.len(), 3);
        }
    }
}

#[cfg(test)]
mod creation_tests {
    use super::{Creation, Creations, Demand};
    use model::lifecycle::Pressure;

    fn pending() -> Creations {
        Creations(vec![Creation {
            id: 7,
            token: 11,
            demand: Demand::Visible,
        }])
    }

    #[test]
    fn password_saving_revocation_retires_pending_views_and_preserves_explicit_loads() {
        let mut creations = pending();
        creations.0.push(Creation {
            id: 8,
            token: 12,
            demand: Demand::Explicit,
        });
        let mut eager = std::collections::VecDeque::from([9]);

        creations.requeue_after_revocation(&mut eager);

        assert_eq!(eager, [9, 8]);
        assert!(creations.reserved(7));
        assert!(creations.reserved(8));
        assert_eq!(creations.reconcile(7, true, false), Some(false));
        assert_eq!(creations.reconcile(8, false, true), Some(false));
        assert!(!creations.finish(7, 11));
        assert!(!creations.finish(8, 12));
        assert!(!creations.reserved(7));
        assert!(!creations.reserved(8));
    }

    #[test]
    fn quick_return_adopts_the_same_request_but_hidden_completion_is_discarded() {
        let mut q = pending();
        assert_eq!(q.reconcile(7, false, false), Some(false));
        assert!(!q.contains_key(&7));
        assert!(q.reserved(7));
        assert_eq!(q.capacity(Pressure::Normal), 2);
        assert_eq!(q.reconcile(7, true, false), Some(true));
        assert!(!q.finish(7, 10));
        assert!(q.finish(7, 11));
        assert!(!q.reserved(7));

        let mut q = pending();
        assert_eq!(q.reconcile(7, false, false), Some(false));
        assert!(!q.finish(7, 11));
        assert!(!q.reserved(7));
    }

    #[test]
    fn explicit_reload_survives_hiding_but_cannot_adopt_a_retired_request() {
        let mut q = pending();
        assert_eq!(q.reconcile(7, true, true), Some(true));
        assert_eq!(q.reconcile(7, false, false), Some(true));
        assert_eq!(q.capacity(Pressure::Critical), 1);
        q.clear();
        assert_eq!(q.reconcile(7, true, true), Some(false));
        assert!(q.reserved(7));
        assert!(!q.finish(7, 11));
        assert!(!q.reserved(7));
    }
}
