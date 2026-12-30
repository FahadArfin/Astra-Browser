//! Review unsaved edits and pending transfers before releasing tabs and windows.
//! Capture scroll positions as a best effort when saving the session on exit.
use super::*;
use engine::{downloads::CloseReview, DocumentStamp};
use storage::DownloadSource;
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::{w, HSTRING};

const CHECK_TIMEOUT_MS: u32 = 180;
const CHECK_SCRIPT: &str = r#"
sampleScroll => {
    const marker = Symbol.for('astra.unsavedDraft');
    const frames = [window];
    let edited = false;
    // Check the current document and reachable same-origin frames.
    for (let index = 0; index < frames.length && !edited; index++) {
        try {
            const frame = frames[index];
            edited = frame.document[marker] === true;
            for (let child = 0; child < frame.length && frames.length < 128; child++) {
                frames.push(frame[child]);
            }
        } catch {
            // An inaccessible frame supplies no evidence of a draft.
        }
    }
    return {edited, scroll: sampleScroll()};
}
"#;
pub(super) enum Operation {
    Tab(u64),
    Neighbors(u64, bool),
    Duplicates(Vec<u64>),
    Selected(Vec<u64>),
    Group(u64),
    SaveGroupAndClose(u64),
    Window,
    Exit,
    RestartForUpdate,
    Home(u64),
    Rollback,
}

impl Operation {
    fn closes_app(&self, session: &model::Session, wid: u64, count: usize) -> bool {
        let [window] = session.windows.as_slice() else {
            return matches!(self, Self::Exit | Self::RestartForUpdate);
        };
        match self {
            Self::Exit | Self::RestartForUpdate => true,
            Self::Window => window.id == wid,
            Self::Tab(_) | Self::Group(_) | Self::SaveGroupAndClose(_) | Self::Selected(_) => {
                window.id == wid && count > 0 && window.tabs.len() == count
            }
            _ => false,
        }
    }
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

fn captured_state(body: &str) -> (bool, Option<i32>) {
    let Ok(response) = serde_json::from_str::<serde_json::Value>(body) else {
        return (false, None);
    };
    let state = &response["result"]["value"];
    let scroll = state["scroll"]
        .as_u64()
        .and_then(|offset| i32::try_from(offset).ok());
    (state["edited"].as_bool() == Some(true), scroll)
}

fn check_args(capture_scroll: bool) -> HSTRING {
    let sample = if capture_scroll {
        engine::media::SCROLL_SAMPLE
    } else {
        "() => null"
    };
    HSTRING::from(
        serde_json::json!({
            "expression": format!("({CHECK_SCRIPT})({sample})"),
            "userGesture": false,
            "returnByValue": true,
            "silent": true,
            "allowUnsafeEvalBlockedByCSP": false
        })
        .to_string(),
    )
}

unsafe extern "system" fn close_timeout(_: HWND, _: u32, timer: usize, _: u32) {
    // Model tab IDs are positive. Zero identifies the timer notification.
    queue(Msg::Checked(timer as u64, 0, false, None));
}

pub(super) struct Closing {
    wid: u64,
    op: Operation,
    token: u64,
    started: Instant,
    timer: usize,
    pending: HashSet<u64>,
    targets: Vec<(u64, Option<u64>)>,
    documents: HashMap<u64, DocumentStamp>,
    drafts: HashSet<u64>,
    scrolls: HashMap<u64, i32>,
}
impl Closing {
    fn stop_timer(&mut self) {
        if self.timer != 0 {
            unsafe { KillTimer(null_mut(), self.timer) };
            self.timer = 0;
        }
    }

    fn same_tabs(&self, current: &[(u64, Option<u64>)]) -> bool {
        current
            .iter()
            .map(|&(id, _)| id)
            .eq(self.targets.iter().map(|&(id, _)| id))
    }

    fn receive(&mut self, token: u64, id: u64, edited: bool, scroll: Option<i32>) -> bool {
        if self.token != token || !self.pending.remove(&id) {
            return false;
        }
        if let Some(scroll) = scroll.filter(|&offset| offset >= 0) {
            self.scrolls.insert(id, scroll);
        }
        if edited {
            self.drafts.insert(id);
        }
        self.pending.is_empty()
    }

    fn draft_count(&self, current: &[(u64, Option<u64>)]) -> usize {
        self.targets
            .iter()
            .zip(current)
            .filter(|&(original, live)| {
                original == live
                    && self.drafts.contains(&live.0)
                    && self
                        .documents
                        .get(&live.0)
                        .is_some_and(DocumentStamp::is_current)
            })
            .count()
    }

    fn scroll_for(&self, id: u64, epoch: Option<u64>, live_epoch: Option<u64>) -> Option<i32> {
        if epoch? == live_epoch? {
            self.scrolls.get(&id).copied()
        } else {
            None
        }
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        self.stop_timer();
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
            Operation::Selected(ids) => {
                for id in s.visible_selection(wid, ids) {
                    add(id);
                }
            }
            Operation::Group(gid) | Operation::SaveGroupAndClose(gid) => {
                if let Some(window) = s.window(wid) {
                    for id in window.group_tabs(*gid).map(|tab| tab.id) {
                        add(id);
                    }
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
        if targets.is_empty()
            && !matches!(
                op,
                Operation::Exit | Operation::RestartForUpdate | Operation::Rollback
            )
        {
            return Ok(());
        }
        let started = Instant::now();
        let captures_scroll = !self.profile.private
            && self.state.settings.restore
            && op.closes_app(&self.state.session, wid, targets.len());
        let probes: Vec<_> = targets
            .iter()
            .filter_map(|&(id, _)| {
                let tab = self.state.session.tab(id)?;
                let live = self.live.get(&id)?;
                if tab.sleeping || tab.failed {
                    return None;
                }
                let (source, document) = live.view.committed_document_source()?;
                navigation::allowed(&source).then_some((
                    id,
                    live,
                    document,
                    !tab.loading && tab.url == source,
                ))
            })
            .collect();
        let timer = if probes.is_empty() {
            0
        } else {
            unsafe { SetTimer(null_mut(), 0, CHECK_TIMEOUT_MS, Some(close_timeout)) }
        };
        let mut pending = HashSet::new();
        let mut documents = HashMap::new();
        self.serial += 1;
        let token = self.serial;
        if timer != 0 {
            let draft_args = check_args(false);
            let scroll_args = captures_scroll.then(|| check_args(true));
            for (id, live, document, loaded) in probes {
                let args = scroll_args
                    .as_ref()
                    .filter(|_| loaded)
                    .unwrap_or(&draft_args);
                let expected = document.clone();
                let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |status, body| {
                        let (edited, scroll) = if status.is_ok() && expected.is_current() {
                            captured_state(&body)
                        } else {
                            (false, None)
                        };
                        queue(Msg::Checked(token, id, edited, scroll));
                        Ok(())
                    },
                ));
                // Read the draft marker without activating the renderer.
                if unsafe {
                    live.view.core.CallDevToolsProtocolMethod(
                        w!("Runtime.evaluate"),
                        args,
                        &handler,
                    )
                }
                .is_ok()
                {
                    pending.insert(id);
                    documents.insert(id, document);
                }
            }
        }
        let checked = pending.is_empty();
        self.closing = Some(Closing {
            wid,
            op,
            token,
            started,
            timer,
            pending,
            targets,
            documents,
            drafts: HashSet::new(),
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
        edited: bool,
        scroll: Option<i32>,
    ) -> Result<(), String> {
        if id == 0 {
            if self
                .closing
                .as_ref()
                .is_some_and(|p| p.timer as u64 == token)
            {
                return self.check_timeout();
            }
            return Ok(());
        }
        if self
            .closing
            .as_mut()
            .is_some_and(|p| p.receive(token, id, edited, scroll))
        {
            self.finish_close()?
        }
        Ok(())
    }
    pub(super) fn check_timeout(&mut self) -> Result<(), String> {
        if self
            .closing
            .as_ref()
            .is_some_and(|p| p.started.elapsed().as_millis() >= u128::from(CHECK_TIMEOUT_MS))
        {
            self.finish_close()?;
        }
        Ok(())
    }
    fn finish_close(&mut self) -> Result<(), String> {
        let Some(mut p) = self.closing.take() else {
            return Ok(());
        };
        p.stop_timer();
        let wid = p.wid;
        let Some(f) = self.frames.get(&wid) else {
            return Ok(());
        };
        let hwnd = f.hwnd;
        let current = self.affected(wid, &p.op);
        // Close checks can overlap regular tab activity.
        if !p.same_tabs(&current) {
            return Ok(());
        }
        let affected: Vec<_> = current.iter().map(|&(id, _)| id).collect();
        let closes_app = p.op.closes_app(&self.state.session, wid, affected.len());
        let drafts = p.draft_count(&current);
        if drafts > 0 {
            let message = if drafts == 1 {
                "One page has unsaved form edits. Closing it may discard those edits.".to_owned()
            } else {
                format!(
                    "{drafts} pages have unsaved form edits. Closing them may discard those edits."
                )
            };
            if !dialog::confirm(hwnd, "Close pages?", &format!("{message}\n\nClose anyway?"))
                || p.draft_count(&current) != drafts
            {
                return Ok(());
            }
        }
        let can_save_sources = closes_app
            && matches!(
                p.op,
                Operation::Exit | Operation::RestartForUpdate | Operation::Window
            );
        let (reviewed, retry_sources) = loop {
            for id in affected.iter().filter(|&&id| engine::downloads::active(id)) {
                if let Some(live) = self.live.get(id) {
                    engine::downloads::refresh(&live.view.core);
                }
            }
            let reviewed = CloseReview::capture(&affected);
            if !reviewed.has_pending() {
                break (reviewed, None);
            }
            match self.review_closing_downloads(wid, hwnd, &affected, can_save_sources)? {
                DownloadDecision::Stay => return Ok(()),
                DownloadDecision::CheckAgain => {
                    // Waiting can outlast the original scope of the review.
                    if self.affected(wid, &p.op) != current
                        || closes_app != p.op.closes_app(&self.state.session, wid, affected.len())
                    {
                        return Ok(());
                    }
                }
                DownloadDecision::Close => break (reviewed, None),
                DownloadDecision::SaveSources(sources) => break (reviewed, Some(sources)),
            }
        };
        // The modal warning can deliver a new DownloadStarting event. The
        // Close anyway choice covers the activity present when it opened.
        if !downloads_allow_close(hwnd, &reviewed) {
            return Ok(());
        }
        // A modal prompt can change the set of pages selected for a bulk close.
        if self.affected(wid, &p.op) != current
            || closes_app != p.op.closes_app(&self.state.session, wid, affected.len())
        {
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
                if closes_app {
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
            Operation::Tab(_)
            | Operation::Group(_)
            | Operation::SaveGroupAndClose(_)
            | Operation::Neighbors(..)
            | Operation::Duplicates(_)
            | Operation::Selected(_) => {
                let previous = if closes_app {
                    self.apply_exit_scrolls(&p);
                    Some(self.state.session.clone())
                } else {
                    None
                };
                if let Operation::Group(group) | Operation::SaveGroupAndClose(group) = p.op {
                    if matches!(p.op, Operation::SaveGroupAndClose(_)) {
                        if self.profile.private {
                            return Ok(());
                        }
                        if !self.state.session.save_group(wid, group) {
                            tab_commands::saved_group_unavailable(hwnd);
                            return Ok(());
                        }
                    }
                    self.state.session.close_group(wid, group);
                } else if matches!(p.op, Operation::Selected(_)) {
                    if let Some(w) = self.state.session.window_mut(wid) {
                        if affected.len() == w.tabs.len() {
                            let bounds = self.frames.get(&wid).and_then(|frame| frame.bounds());
                            w.bounds = bounds.or(w.bounds);
                        }
                    }
                    self.state.session.close_tabs(wid, &affected);
                } else {
                    for &id in affected.iter().rev() {
                        if self.state.session.window_for_tab(id) == Some(wid) {
                            self.state.session.close_tab(id)
                        }
                    }
                }
                if let Some(previous) = previous {
                    let result = self.exit_checked(hwnd, false, &reviewed, None);
                    if self.running {
                        self.state.session = previous;
                        self.dirty = true;
                    }
                    return result;
                }
            }
            Operation::Rollback => {
                if let Some(store) = &self.store {
                    let mut next = store.rollback()?;
                    navigation::sanitize(&mut next);
                    ui::icons::clear_all();
                    for id in &affected {
                        ui::previews::clear(*id);
                    }
                    self.capture_pending = None;
                    self.live.clear();
                    self.creating.clear();
                    self.eager.clear();
                    self.state = next;
                    self.refresh_bookmark_bar();
                }
            }
        }
        if !matches!(p.op, Operation::Rollback) {
            // Unloaded tabs keep their favicon until close or return to Home.
            for id in affected {
                ui::icons::clear(id);
                if !self.live.contains_key(&id) {
                    // Sync clears previews with live controllers. A renderer
                    // failure may already have removed this tab's controller.
                    ui::previews::clear(id);
                }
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
            timer: 0,
            pending: HashSet::new(),
            targets,
            documents: HashMap::new(),
            drafts: HashSet::new(),
            scrolls: HashMap::new(),
        }
    }

    #[test]
    fn bulk_close_cannot_extend_to_new_targets() {
        let originally_right = [(2, Some(20)), (3, Some(30))];
        for op in [
            Operation::Neighbors(1, true),
            Operation::Group(5),
            Operation::Window,
        ] {
            let closing = pending(op, originally_right.to_vec());
            assert!(closing.same_tabs(&originally_right));
            assert!(closing.same_tabs(&[(2, Some(23)), (3, None)]));
            assert!(!closing.same_tabs(&[(3, Some(30))]));
            assert!(!closing.same_tabs(&[(2, Some(20)), (3, Some(30)), (4, None)]));
        }
    }

    #[test]
    fn exit_mode_tracks_which_window_and_tabs_will_close() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let first = session.window(wid).unwrap().active;
        let group = Operation::Group(10);
        assert!(Operation::Tab(first).closes_app(&session, wid, 1));
        assert!(Operation::Window.closes_app(&session, wid, 1));
        assert!(!Operation::Home(first).closes_app(&session, wid, 1));
        assert!(!group.closes_app(&session, wid, 0));

        session.new_tab(wid, String::new(), false);
        assert!(!Operation::Tab(first).closes_app(&session, wid, 1));
        assert!(!group.closes_app(&session, wid, 1));
        assert!(group.closes_app(&session, wid, 2));

        let other = session.new_window(String::new());
        assert!(!Operation::Window.closes_app(&session, wid, 2));
        assert!(!group.closes_app(&session, wid, 2));
        assert!(Operation::Exit.closes_app(&session, other, 3));
        assert!(Operation::RestartForUpdate.closes_app(&session, other, 3));
    }

    #[test]
    fn close_capture_requires_a_positive_edit_signal_and_nonnegative_offset() {
        assert_eq!(
            captured_state(r#"{"result":{"value":{"edited":true,"scroll":0}}}"#),
            (true, Some(0))
        );
        assert_eq!(
            captured_state(r#"{"result":{"value":{"edited":false,"scroll":975}}}"#),
            (false, Some(975))
        );
        assert_eq!(
            captured_state(r#"{"result":{"value":{"edited":true,"scroll":-1}}}"#),
            (true, None)
        );
        assert_eq!(
            captured_state(r#"{"result":{"value":{"edited":"true","scroll":12.5}}}"#),
            (false, None)
        );
        assert_eq!(
            captured_state(r#"{"result":{"value":{"scroll":2147483648}}}"#),
            (false, None)
        );
        assert_eq!(
            captured_state(r#"{"result":{"type":"object"}}"#),
            (false, None)
        );
        assert_eq!(captured_state("null"), (false, None));
    }

    #[test]
    fn exit_scroll_results_belong_to_the_pending_check_and_document() {
        let mut closing = pending(
            Operation::Exit,
            vec![(5, Some(14)), (6, Some(20)), (7, None)],
        );
        closing.pending = HashSet::from([5, 6]);

        assert!(!closing.receive(20, 5, true, Some(800)));
        assert!(!closing.receive(21, 7, true, Some(800)));
        assert!(!closing.receive(21, 5, false, Some(0)));
        assert!(!closing.receive(21, 5, true, Some(800)));
        assert!(closing.receive(21, 6, true, Some(-1)));

        assert_eq!(closing.drafts, HashSet::from([6]));
        assert_eq!(closing.scroll_for(5, Some(14), Some(14)), Some(0));
        assert_eq!(closing.scroll_for(5, Some(14), Some(15)), None);
        assert_eq!(closing.scroll_for(5, Some(14), None), None);
        assert_eq!(closing.scroll_for(6, Some(20), Some(20)), None);
        assert_eq!(closing.scroll_for(7, None, None), None);
    }
}
