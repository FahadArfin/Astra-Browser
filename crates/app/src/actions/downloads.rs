use super::*;
use engine::downloads::{self, WaitDisposition};
use storage::DownloadSource;

mod recovery;
pub(crate) mod surface;
mod waiting;
use crate::closing::DownloadDecision;

const TITLE: &str = "Downloads";
const MAX_CHOICES: usize = 64;

impl App {
    pub(crate) fn open_downloads(
        &mut self,
        wid: u64,
        hwnd: HWND,
        selected: u64,
    ) -> Result<(), String> {
        if !self.profile.private {
            let files = downloads::recent_files();
            if !files.is_empty() {
                let outcome = crate::frame::with_action_flyout(hwnd, Action::Downloads, || {
                    surface::show(hwnd, false, false, false, &files)
                })?;
                match outcome {
                    surface::Outcome::Closed => return Ok(()),
                    surface::Outcome::Settings => {
                        return self.open_settings(wid, settings::StartAt::Downloads);
                    }
                    surface::Outcome::Review => {}
                }
            }
        }
        if crate::frame::with_action_flyout(hwnd, Action::Downloads, || {
            recovery::show(self, wid, hwnd)
        })? {
            return Ok(());
        }
        let Some(window) = self.state.session.window(wid) else {
            return Ok(());
        };
        let tabs = window.tabs.iter();
        let selected_first = tabs.clone().find(|tab| tab.id == selected);
        let ordered = selected_first
            .into_iter()
            .chain(tabs.filter(|tab| tab.id != selected))
            .map(|tab| tab.id);
        if self.open_downloads_for(window, hwnd, selected, ordered, true)? {
            self.open_settings(wid, settings::StartAt::Downloads)?;
        }
        Ok(())
    }

    pub(crate) fn review_closing_downloads(
        &self,
        wid: u64,
        hwnd: HWND,
        affected: &[u64],
        can_save_sources: bool,
    ) -> Result<DownloadDecision, String> {
        let mut options = vec![
            "Keep these pages open".to_owned(),
            "Review downloads".to_owned(),
        ];
        if self.download_wait_disposition(affected) == WaitDisposition::InProgress {
            options.push("Wait for downloads in progress, then review closing".to_owned());
        }
        let sources = if can_save_sources {
            recovery::pending(self, affected)
        } else {
            Vec::new()
        };
        let save_sources = (!sources.is_empty()).then_some(options.len());
        if save_sources.is_some() {
            options.push("Save download source pages and close".to_owned());
        }
        let close = options.len();
        options.push("Close anyway. Pending downloads may be lost.".to_owned());
        match dialog::pick(hwnd, "Closing may interrupt downloads", &options) {
            Some(index) if index == close => return Ok(DownloadDecision::Close),
            Some(index) if Some(index) == save_sources => {
                if recovery::confirm_save(hwnd, &sources) {
                    return Ok(DownloadDecision::SaveSources(
                        sources.into_iter().map(|source| source.reference).collect(),
                    ));
                }
            }
            Some(2) => {
                self.refresh_downloads(affected);
                match waiting::wait(
                    hwnd,
                    &|| self.download_wait_disposition(affected),
                    &|| self.refresh_downloads(affected),
                )? {
                    waiting::Outcome::Idle if !self.pending_downloads(affected) => {
                        if dialog::confirm(
                            hwnd,
                            "Continue closing?",
                            "These pages have no pending downloads. Continue closing?",
                        ) {
                            return Ok(DownloadDecision::CheckAgain);
                        }
                    }
                    waiting::Outcome::Idle | waiting::Outcome::Review => dialog::info(
                        hwnd,
                        TITLE,
                        "The pages are still open. Use Downloads to review any paused, interrupted, or unconfirmed transfers.",
                    ),
                    waiting::Outcome::Cancelled => {}
                }
            }
            Some(1) => {
                if let Some(window) = self.state.session.window(wid) {
                    self.open_downloads_for(
                        window,
                        hwnd,
                        window.active,
                        affected.iter().copied(),
                        false,
                    )?;
                    if !self.pending_downloads(affected)
                        && dialog::confirm(
                            hwnd,
                            "Continue closing?",
                            "The affected pages have no pending downloads. Close these pages?",
                        )
                    {
                        return Ok(DownloadDecision::CheckAgain);
                    }
                }
            }
            _ => {}
        }
        Ok(DownloadDecision::Stay)
    }

    pub(crate) fn retry_sources_are_current(&self, sources: &[DownloadSource]) -> bool {
        let ids: Vec<_> = sources.iter().map(|source| source.tab_id).collect();
        recovery::pending(self, &ids)
            .iter()
            .map(|source| source.reference)
            .eq(sources.iter().copied())
    }

    fn pending_downloads(&self, affected: &[u64]) -> bool {
        self.refresh_downloads(affected);
        affected.iter().copied().any(downloads::active)
    }

    fn refresh_downloads(&self, affected: &[u64]) {
        for id in affected.iter().copied().filter(|&id| downloads::active(id)) {
            if let Some(live) = self.live.get(&id) {
                downloads::refresh(&live.view.core);
            }
        }
    }

    fn download_wait_disposition(&self, affected: &[u64]) -> WaitDisposition {
        let mut combined = WaitDisposition::Idle;
        for id in affected.iter().copied().filter(|&id| downloads::active(id)) {
            let disposition = self.live.get(&id).map_or(WaitDisposition::Idle, |live| {
                downloads::wait_disposition(&live.view.core)
            });
            if disposition == WaitDisposition::InProgress {
                return disposition;
            }
            // A veto without a matching live observation is still unresolved.
            combined = WaitDisposition::Review;
        }
        combined
    }

    fn open_downloads_for(
        &self,
        window: &model::Window,
        hwnd: HWND,
        selected: u64,
        tabs: impl Iterator<Item = u64> + Clone,
        anchored: bool,
    ) -> Result<bool, String> {
        let mut applied_action = false;
        loop {
            let mut choices = Vec::new();
            for id in tabs.clone() {
                let remaining = MAX_CHOICES - choices.len();
                if remaining == 0 {
                    break;
                }
                let Some(live) = self.live.get(&id) else {
                    continue;
                };
                choices.extend(
                    downloads::controls(&live.view.core, remaining)
                        .into_iter()
                        .map(|choice| (id, choice)),
                );
            }
            if choices.is_empty() {
                if applied_action {
                    return Ok(false);
                }
                break;
            }
            let mut labels = vec![
                "Open WebView2 downloads and history".to_owned(),
                "Refresh progress and resume options".to_owned(),
                "Cancel a download".to_owned(),
            ];
            labels.extend(choices.iter().map(|(_, choice)| choice.label()));
            let show = || dialog::choose(hwnd, TITLE, &labels);
            let choice = if anchored {
                crate::frame::with_action_flyout(hwnd, Action::Downloads, show)
            } else {
                show()
            };
            let (index, cancel) = match choice {
                None => return Ok(false),
                Some(0) => break,
                Some(1) => continue,
                Some(2) => {
                    let labels: Vec<_> = choices
                        .iter()
                        .map(|(_, choice)| choice.cancel_label())
                        .collect();
                    let Some(index) = dialog::choose(hwnd, "Cancel a download", &labels) else {
                        continue;
                    };
                    (index, true)
                }
                Some(index) => (index - 3, false),
            };
            let Some((id, choice)) = choices.get(index) else {
                continue;
            };
            if cancel {
                if !dialog::confirm(hwnd, "Cancel download?", &choice.cancel_confirmation()) {
                    continue;
                }
            } else if choice
                .resume_confirmation()
                .is_some_and(|message| !dialog::confirm(hwnd, "Resume download?", &message))
            {
                continue;
            }
            let result = self
                .live
                .get(id)
                .ok_or("This download's tab has closed.")
                .and_then(|live| {
                    if cancel {
                        choice.cancel(&live.view.core)
                    } else {
                        choice.apply(&live.view.core)
                    }
                });
            match result {
                Ok(()) => applied_action = true,
                Err(message) => dialog::info(hwnd, TITLE, message),
            }
        }

        let panel_view = tabs
            .filter(|&id| downloads::active(id))
            .filter_map(|id| self.live.get(&id))
            .find(|live| live.shown)
            .or_else(|| self.live.get(&selected).filter(|live| live.shown))
            .or_else(|| {
                window
                    .tabs
                    .iter()
                    .filter_map(|tab| self.live.get(&tab.id))
                    .find(|live| live.shown)
            });
        if panel_view.is_some_and(|live| tools::downloads(&live.view.core).is_ok()) {
            return Ok(false);
        }
        let show = || {
            surface::show(
                hwnd,
                self.profile.private,
                window.tabs.iter().any(|tab| downloads::active(tab.id)),
                panel_view.is_some(),
                &[],
            )
        };
        let outcome = if anchored {
            crate::frame::with_action_flyout(hwnd, Action::Downloads, show)
        } else {
            show()
        }?;
        Ok(matches!(outcome, surface::Outcome::Settings))
    }
}
