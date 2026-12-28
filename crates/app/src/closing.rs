//! A WebView2 controller close does not run beforeunload. Inspect affected web
//! documents asynchronously and give the user a chance to keep possible edits.
use super::*;
#[derive(Clone, Copy)]
pub(super) enum Operation {
    Tab(u64),
    Neighbors(u64, bool),
    Window,
    Exit,
    Home(u64),
    Rollback,
}
pub(crate) enum DownloadDecision {
    Stay,
    CheckAgain,
    Close,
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
    fn affected(&self, wid: u64, op: Operation) -> Vec<(u64, Option<u64>)> {
        let mut keys = Vec::new();
        let mut add = |id| keys.push((id, self.live.get(&id).map(|l| l.epoch)));
        let s = &self.state.session;
        match op {
            Operation::Exit | Operation::Rollback => {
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
                if s.window_for_tab(id) == Some(wid) {
                    add(id)
                }
            }
            Operation::Neighbors(id, right) => {
                if let Some(w) = s.window(wid) {
                    if let Some((index, tab)) = w.tabs.iter().enumerate().find(|(_, t)| t.id == id)
                    {
                        for (i, t) in w.tabs.iter().enumerate() {
                            if (!right || i > index)
                                && t.id != id
                                && !t.pinned
                                && t.workspace == tab.workspace
                            {
                                add(t.id)
                            }
                        }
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
        let targets = self.affected(wid, op);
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
        let current = self.affected(wid, p.op);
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
        let affected: Vec<_> = current.into_iter().map(|(id, _)| id).collect();
        for id in &affected {
            if let Some(live) = self.live.get(id) {
                engine::downloads::refresh(&live.view.core);
            }
        }
        if affected.iter().any(|&id| engine::downloads::active(id)) {
            match self.review_closing_downloads(wid, hwnd, &affected)? {
                DownloadDecision::Stay => return Ok(()),
                DownloadDecision::CheckAgain => {
                    // The modal transfer UI can outlive an entire page load.
                    // Never reuse a pre-wait edit veto or extend it to new tabs.
                    if self.affected(wid, p.op) != p.targets {
                        return Ok(());
                    }
                    return self.request_close(wid, p.op);
                }
                DownloadDecision::Close => {}
            }
        }
        match p.op {
            Operation::Exit => {
                self.apply_exit_scrolls(&p);
                return self.exit_checked(hwnd);
            }
            Operation::Window => {
                if self.frames.len() == 1 {
                    self.apply_exit_scrolls(&p);
                    return self.exit_checked(hwnd);
                }
                if let Some(w) = self.state.session.window_mut(wid) {
                    w.bounds = f.bounds().or(w.bounds);
                }
                self.state.session.close_window(wid);
            }
            Operation::Home(id) => {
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
            Operation::Neighbors(..) => {
                for (id, _) in p.targets.into_iter().rev() {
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
                        self.exit_checked(hwnd)?;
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
                    for id in self.live.keys() {
                        ui::icons::clear(*id);
                        ui::previews::clear(*id);
                    }
                    self.live.clear();
                    self.creating.clear();
                    self.eager.clear();
                    self.state = next;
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
    fn exit_checked(&mut self, hwnd: HWND) -> Result<(), String> {
        self.dirty = true;
        let flush = self
            .save()
            .and_then(|_| self.store.as_ref().map_or(Ok(()), |s| s.flush()));
        if let Err(e) = flush {
            self.dirty = true;
            if !dialog::confirm(hwnd,"Could not save your session",&format!("{e}\n\nExit without saving the latest changes? Choose No to keep Astra open and retry.")){return Ok(())}
            self.store.take();
        }
        self.running = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
