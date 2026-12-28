use super::*;
use engine::downloads;

const TITLE: &str = "Downloads";
const MAX_CHOICES: usize = 64;

impl App {
    pub(super) fn open_downloads(
        &self,
        window: &model::Window,
        hwnd: HWND,
        selected: u64,
    ) -> Result<(), String> {
        let tabs = window.tabs.iter();
        let selected_first = tabs.clone().find(|tab| tab.id == selected);
        let ordered = selected_first
            .into_iter()
            .chain(tabs.filter(|tab| tab.id != selected))
            .map(|tab| tab.id);
        self.open_downloads_for(window, hwnd, selected, ordered)
    }

    pub(crate) fn review_closing_downloads(
        &self,
        wid: u64,
        hwnd: HWND,
        affected: &[u64],
    ) -> Result<bool, String> {
        let options = [
            "Keep these pages open".to_owned(),
            "Review downloads".to_owned(),
            "Close anyway. Pending downloads may be lost.".to_owned(),
        ];
        match dialog::pick(hwnd, "Closing may interrupt downloads", &options) {
            Some(2) => return Ok(true),
            Some(1) => {
                if let Some(window) = self.state.session.window(wid) {
                    self.open_downloads_for(window, hwnd, window.active, affected.iter().copied())?;
                }
            }
            _ => {}
        }
        Ok(false)
    }

    fn open_downloads_for(
        &self,
        window: &model::Window,
        hwnd: HWND,
        selected: u64,
        tabs: impl Iterator<Item = u64> + Clone,
    ) -> Result<(), String> {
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
                break;
            }
            let mut labels = vec![
                "Open WebView2 downloads panel".to_owned(),
                "Refresh progress and available actions".to_owned(),
                "Cancel a download".to_owned(),
            ];
            labels.extend(choices.iter().map(|(_, choice)| choice.label()));
            let (index, cancel) = match dialog::pick(hwnd, TITLE, &labels) {
                None => return Ok(()),
                Some(0) => break,
                Some(1) => continue,
                Some(2) => {
                    let labels: Vec<_> = choices
                        .iter()
                        .map(|(_, choice)| choice.cancel_label())
                        .collect();
                    let Some(index) = dialog::pick(hwnd, "Cancel a download", &labels) else {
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
                .is_some_and(|message| !dialog::confirm(hwnd, "Resume download?", message))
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
            if let Err(message) = result {
                dialog::info(hwnd, TITLE, message);
                continue;
            }
            return Ok(());
        }

        let shown = window
            .tabs
            .iter()
            .filter_map(|tab| self.live.get(&tab.id))
            .find(|live| live.shown);
        let panel_view = self.live.get(&selected).filter(|live| live.shown).or(shown);
        if let Some(live) = panel_view {
            check(tools::downloads(&live.view.core))?;
        } else {
            dialog::info(
                hwnd,
                TITLE,
                "Open a web page to display the WebView2 downloads panel.",
            );
        }
        Ok(())
    }
}
