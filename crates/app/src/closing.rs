//! A WebView2 controller close does not run beforeunload. Inspect affected web
//! documents asynchronously and give the user a chance to keep possible edits.
use super::*;
use engine::downloads::CloseReview;
use storage::DownloadSource;
pub(super) enum Operation {
    Tab(u64),
    Neighbors(u64, bool),
    Duplicates(Vec<u64>),
    Window,
    Exit,
    RestartForUpdate,
    Home(u64),
    Rollback,
}
pub(crate) enum DownloadDecision {
    Stay,
    CheckAgain,
    Close,
    SaveSources(Vec<DownloadSource>),
}

fn downloads_allow_close(hwnd: HWND, reviewed: &CloseReview<'_>) -> bool {
    if reviewed.permits_close() {
        return true;
    }
    dialog::info(
        hwnd,
        "Download activity changed",
        "These pages are still open. Review Downloads before trying to close again.",
    );
    false
}

pub(super) struct Closing {
    wid: u64,
    op: Operation,
    token: u64,
    started: Instant,
    pending: HashSet<u64>,
    risk: bool,
    targets: Vec<(u64, Option<u64>)>,
    scrolls: HashMap<u64, i32>,
}
impl Closing {
    fn close_targets(&self, current: &[(u64, Option<u64>)]) -> Option<Vec<u64>> {
        let same_targets = current == self.targets.as_slice();
        let eligible = match self.op {
            Operation::Home(id) => same_targets && matches!(current, [(tab, _)] if *tab == id),
            Operation::Neighbors(..) | Operation::Duplicates(_) => same_targets,
            _ => true,
        };
        eligible.then(|| current.iter().map(|&(id, _)| id).collect())
    }

    fn receive(&mut self, token: u64, id: u64, risk: bool, scroll: Option<i32>) -> bool {
        if self.token != token || !self.pending.remove(&id) {
            return false;
        }
        self.risk |= risk;
        if let Some(scroll) = scroll.filter(|&offset| offset >= 0) {
            self.scrolls.insert(id, scroll);
        }
        self.pending.is_empty()
    }

    fn scroll_for(&self, id: u64, epoch: Option<u64>, live_epoch: Option<u64>) -> Option<i32> {
        if epoch? == live_epoch? {
            self.scrolls.get(&id).copied()
        } else {
            None
        }
    }
}
impl App {
    fn affected(&self, wid: u64, op: &Operation) -> Vec<(u64, Option<u64>)> {
        let mut keys = Vec::new();
        let mut add = |id| keys.push((id, self.live.get(&id).map(|l| l.epoch)));
        let s = &self.state.session;
        match op {
            Operation::Exit | Operation::RestartForUpdate | Operation::Rollback => {
                for w in &s.windows {
                    for t in &w.tabs {
                        add(t.id)
                    }
                }
            }
            Operation::Window => {
                if let Some(w) = s.window(wid) {
                    for t in &w.tabs {
                        add(t.id)
                    }
                }
            }
            Operation::Tab(id) | Operation::Home(id) => {
                if s.window_for_tab(*id) == Some(wid) {
                    add(*id)
                }
            }
            Operation::Neighbors(id, right) => {
                if let Some(w) = s.window(wid) {
                    if let Some((index, tab)) = w.tabs.iter().enumerate().find(|(_, t)| t.id == *id)
                    {
                        for (i, t) in w.tabs.iter().enumerate() {
                            if (!*right || i > index)
                                && t.id != *id
                                && !t.pinned
                                && t.workspace == tab.workspace
                            {
                                add(t.id)
                            }
                        }
                    }
                }
            }
            Operation::Duplicates(ids) => {
                for id in library::eligible_duplicate_closes(s, wid, ids) {
                    add(id);
                }
            }
        }
        keys
    }
    pub(super) fn request_close(&mut self, wid: u64, op: Operation) -> Result<(), String> {
        if self.closing.is_some() || !self.frames.contains_key(&wid) {
            return Ok(());
        }
        let targets = self.affected(wid, &op);
        self.serial += 1;
        let token = self.serial;
        let mut pending = HashSet::new();
        for (id, _) in &targets {
            let id = *id;
            if let Some(l) = self.live.get(&id) {
                if self.state.session.tab(id).is_some_and(|t| !t.sleeping) {
                    pending.insert(id);
                    engine::security::edits(&l.view.core, move |risk, scroll| {
                        queue(Msg::Checked(token, id, risk, scroll))
                    });
                }
            }
        }
        let checked = pending.is_empty();
        self.closing = Some(Closing {
            wid,
            op,
            token,
            started: Instant::now(),
            pending,
            risk: false,
            targets,
            scrolls: HashMap::new(),
        });
        if checked {
            self.finish_close()?
        }
        Ok(())
    }
    pub(super) fn checked(
        &mut self,
        token: u64,
        id: u64,
        risk: bool,
        scroll: Option<i32>,
    ) -> Result<(), String> {
        if self
            .closing
            .as_mut()
            .is_some_and(|p| p.receive(token, id, risk, scroll))
        {
            self.finish_close()?
        }
        Ok(())
    }
    pub(super) fn check_timeout(&mut self) -> Result<(), String> {
        if let Some(p) = self
            .closing
            .as_mut()
            .filter(|p| p.started.elapsed().as_secs() >= 3)
        {
            p.risk = true;
            self.finish_close()?;
        }
        Ok(())
    }
    fn finish_close(&mut self) -> Result<(), String> {
        let Some(p) = self.closing.take() else {
            return Ok(());
        };
        let wid = p.wid;
        let Some(f) = self.frames.get(&wid) else {
            return Ok(());
        };
        let hwnd = f.hwnd;
        let current = self.affected(wid, &p.op);
        // Home and Close Other/Right Tabs target the tabs selected when the
        // action began. An async edit check can outlast a move or pin change.
        let Some(affected) = p.close_targets(&current) else {
            dialog::info(
                hwnd,
                "Tabs changed",
                "The affected tabs changed. Try the action again.",
            );
            return Ok(());
        };
        let changed = current != p.targets;
        if (p.risk || changed)
            && !dialog::confirm(
                hwnd,
                "Close pages?",
                "A page may have unsaved changes or could not be checked. Close anyway?",
            )
        {
            return Ok(());
        }
        for id in &affected {
            if let Some(live) = self.live.get(id) {
                engine::downloads::refresh(&live.view.core);
            }
        }
        let reviewed = CloseReview::capture(&affected);
        let mut retry_sources = None;
        if reviewed.has_pending() {
            let closes_app = matches!(p.op, Operation::Exit | Operation::RestartForUpdate)
                || (matches!(p.op, Operation::Window) && self.frames.len() == 1);
            match self.review_closing_downloads(wid, hwnd, &affected, closes_app)? {
                DownloadDecision::Stay => return Ok(()),
                DownloadDecision::CheckAgain => {
                    // The modal transfer UI can outlive an entire page load.
                    // Never reuse a pre-wait edit veto or extend it to new tabs.
                    if self.affected(wid, &p.op) != p.targets {
                        return Ok(());
                    }
                    return self.request_close(wid, p.op);
                }
                DownloadDecision::Close => {}
                DownloadDecision::SaveSources(sources) => retry_sources = Some(sources),
            }
        }
        // The modal warning can deliver a new DownloadStarting event. The
        // Close anyway choice covers the activity present when it opened.
        if !downloads_allow_close(hwnd, &reviewed) {
            return Ok(());
        }
        // A modal prompt can change the set of pages selected for a bulk close.
        if self.affected(wid, &p.op) != current {
            return Ok(());
        }
        match p.op {
            Operation::Exit | Operation::RestartForUpdate => {
                let restart = if matches!(p.op, Operation::RestartForUpdate) {
                    let options = self
                        .restart_options
                        .as_ref()
                        .filter(|_| self.state.settings.restore)
                        .ok_or("Enable session restore to restart this profile.")?;
                    let environment = self
                        .env
                        .as_ref()
                        .ok_or("The WebView2 runtime is no longer active.")?;
                    Some(runtime_restart::Restart::prepare(
                        &self.profile,
                        environment,
                        options,
                    )?)
                } else {
                    None
                };
                // Preparing a restart queries WebView2 and can dispatch
                // callbacks before the store is closed for the restart.
                if restart.is_some() && !downloads_allow_close(hwnd, &reviewed) {
                    return Ok(());
                }
                self.apply_exit_scrolls(&p);
                self.exit_checked(hwnd, restart.is_some(), &reviewed, retry_sources)?;
                if !self.running {
                    self.restart = restart;
                }
                return Ok(());
            }
            Operation::Window => {
                if self.frames.len() == 1 {
                    self.apply_exit_scrolls(&p);
                    return self.exit_checked(hwnd, false, &reviewed, retry_sources);
                }
                if let Some(w) = self.state.session.window_mut(wid) {
                    w.bounds = f.bounds().or(w.bounds);
                }
                self.state.session.close_window(wid);
            }
            Operation::Home(id) => {
                if self.state.session.window_for_tab(id) != Some(wid) {
                    return Ok(());
                }
                if let Some(t) = self.state.session.tab_mut(id) {
                    t.url.clear();
                    t.sleeping = false;
                    t.discarded = false;
                    t.title.clear();
                    t.audio = false;
                    t.loading = false;
                    t.failed = false;
                    t.scroll = 0;
                }
                if let Some(w) = self.state.session.window_mut(wid) {
                    w.split = None
                }
            }
            Operation::Neighbors(..) | Operation::Duplicates(_) => {
                for &id in affected.iter().rev() {
                    if self.state.session.window_for_tab(id) == Some(wid) {
                        self.state.session.close_tab(id)
                    }
                }
            }
            Operation::Tab(id) => {
                if self.state.session.window_for_tab(id) == Some(wid) {
                    if self.state.session.windows.len() == 1
                        && self.state.session.windows[0].tabs.len() == 1
                    {
                        let previous = self.state.session.clone();
                        self.apply_exit_scrolls(&p);
                        self.state.session.close_tab(id);
                        self.exit_checked(hwnd, false, &reviewed, None)?;
                        if self.running {
                            self.state.session = previous;
                            self.dirty = true;
                        }
                        return Ok(());
                    }
                    self.state.session.close_tab(id);
                }
            }
            Operation::Rollback => {
                if let Some(store) = &self.store {
                    let mut next = store.rollback()?;
                    navigation::sanitize(&mut next);
                    ui::icons::clear_all();
                    for id in self.live.keys() {
                        ui::previews::clear(*id);
                    }
                    self.capture_pending = None;
                    self.live.clear();
                    self.creating.clear();
                    self.eager.clear();
                    self.state = next;
                }
            }
        }
        if !matches!(p.op, Operation::Rollback) {
            // Unloaded tabs keep their favicon until close or return to Home.
            for id in affected {
                ui::icons::clear(id);
            }
        }
        self.dirty = true;
        self.sync()?;
        if matches!(p.op, Operation::Home(_)) {
            if let Some(frame) = self.frames.get(&wid) {
                frame.focus_address();
            }
        }
        Ok(())
    }
    fn apply_exit_scrolls(&mut self, closing: &Closing) {
        for &(id, epoch) in &closing.targets {
            let live_epoch = self.live.get(&id).map(|live| live.epoch);
            let Some(scroll) = closing.scroll_for(id, epoch, live_epoch) else {
                continue;
            };
            if let Some(tab) = self.state.session.tab_mut(id).filter(|tab| {
                !tab.sleeping && !tab.loading && !tab.failed && navigation::allowed(&tab.url)
            }) {
                tab.scroll = scroll;
            }
        }
    }
    fn exit_checked(
        &mut self,
        hwnd: HWND,
        restarting: bool,
        reviewed: &CloseReview<'_>,
        retry_sources: Option<Vec<DownloadSource>>,
    ) -> Result<(), String> {
        let preserving_sources = retry_sources.is_some();
        if let Some(sources) = &retry_sources {
            if !self.retry_sources_are_current(sources) {
                dialog::info(
                    hwnd,
                    "Download activity changed",
                    "A saved source is no longer available for a pending download. Review Downloads before trying to close again.",
                );
                return Ok(());
            }
            if !downloads_allow_close(hwnd, reviewed) {
                return Ok(());
            }
        }
        self.dirty = true;
        let saved = self.save().and_then(|_| {
            let Some(store) = &self.store else {
                return if restarting || preserving_sources {
                    Err("The profile session store is unavailable.".into())
                } else {
                    Ok(())
                };
            };
            if let Some(sources) = retry_sources {
                store.flush()?;
                store.remember_download_sources(sources)?;
            }
            if restarting {
                store.close()
            } else if preserving_sources {
                Ok(())
            } else {
                store.flush()
            }
        });
        if let Err(e) = saved {
            self.dirty = true;
            if restarting {
                return Err(format!(
                    "Could not save and close this session before restarting.\n\n{e}"
                ));
            }
            if preserving_sources {
                return Err(format!(
                    "Could not keep the selected download sources.\n\n{e}"
                ));
            }
            if !dialog::confirm(
                hwnd,
                "Could not save your session",
                &format!("{e}\n\nExit without saving the latest changes? Choose No to keep Astra open and retry."),
            ) || !downloads_allow_close(hwnd, reviewed)
            {
                return Ok(());
            }
            self.store.take();
        } else if restarting {
            // The store has marked the session clean and released its lock.
            self.store.take();
        }
        self.running = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(op: Operation, targets: Vec<(u64, Option<u64>)>) -> Closing {
        Closing {
            wid: 1,
            op,
            token: 21,
            started: Instant::now(),
            pending: HashSet::new(),
            risk: false,
            targets,
            scrolls: HashMap::new(),
        }
    }

    #[test]
    fn close_right_targets_keep_the_download_review_and_teardown_in_scope() {
        let originally_right = [(2, Some(20)), (3, Some(30))];
        let closing = pending(Operation::Neighbors(1, true), originally_right.to_vec());
        assert_eq!(closing.close_targets(&originally_right), Some(vec![2, 3]));

        // Tab 2 was pinned while the edit check was outstanding.
        assert_eq!(closing.close_targets(&[(3, Some(30))]), None);
        // A fourth tab moved into scope after the action began.
        assert_eq!(
            closing.close_targets(&[(2, Some(20)), (3, Some(30)), (4, None)]),
            None
        );
    }

    #[test]
    fn home_stays_in_the_window_that_requested_it() {
        let closing = pending(Operation::Home(2), vec![(2, Some(20))]);
        assert_eq!(closing.close_targets(&[(2, Some(20))]), Some(vec![2]));
        // A tab in a different window no longer appears in the affected set.
        assert_eq!(closing.close_targets(&[]), None);
        // A request that originally had no in-window tab cannot reset one.
        assert_eq!(pending(Operation::Home(2), vec![]).close_targets(&[]), None);
    }

    #[test]
    fn whole_window_and_session_actions_can_review_the_current_scope() {
        for op in [
            Operation::Window,
            Operation::Exit,
            Operation::RestartForUpdate,
            Operation::Rollback,
        ] {
            let closing = pending(op, vec![(1, Some(10))]);
            assert_eq!(closing.close_targets(&[(2, Some(20))]), Some(vec![2]));
        }
    }

    #[test]
    fn exit_scroll_results_belong_to_the_pending_check_and_document() {
        let mut closing = Closing {
            wid: 1,
            op: Operation::Exit,
            token: 21,
            started: Instant::now(),
            pending: HashSet::from([5, 6]),
            risk: false,
            targets: vec![(5, Some(14)), (6, Some(20)), (7, None)],
            scrolls: HashMap::new(),
        };

        assert!(!closing.receive(20, 5, true, Some(800)));
        assert!(!closing.receive(21, 7, true, Some(800)));
        assert!(!closing.receive(21, 5, false, Some(0)));
        assert!(!closing.receive(21, 5, true, Some(800)));
        assert!(!closing.risk);
        assert!(closing.receive(21, 6, true, Some(-1)));
        assert!(closing.risk);

        assert_eq!(closing.scroll_for(5, Some(14), Some(14)), Some(0));
        assert_eq!(closing.scroll_for(5, Some(14), Some(15)), None);
        assert_eq!(closing.scroll_for(5, Some(14), None), None);
        assert_eq!(closing.scroll_for(6, Some(20), Some(20)), None);
        assert_eq!(closing.scroll_for(7, None, None), None);
    }
}
