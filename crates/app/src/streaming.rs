//! Pair an existing player with a second real page without reloading either.
use model::{navigation, Session, Window};
use ui::dialog;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
    },
};

const NAME: &str = "Streaming";

// A watch page can replace its own URL with attribution parameters before
// the shell consumes SourceChanged. Never transfer a different site, video
// or ambiguous video ID even while the address update is queued.
fn same_player_source(expected: &str, actual: &str) -> bool {
    if expected == actual {
        return true;
    }
    let Some(model::player::Target::YouTube(id)) = model::player::from_site(expected) else {
        return false;
    };
    if model::player::from_site(actual) != Some(model::player::Target::YouTube(id)) {
        return false;
    }
    let (Some(a), Some(b)) = (navigation::web_url(expected), navigation::web_url(actual)) else {
        return false;
    };
    a.path() == "/watch" && b.path() == "/watch" && a.origin() == b.origin()
}

/// Find the same canonical player in this profile's session.
pub(super) fn existing_lightweight_tab(session: &Session, address: &str) -> Option<(u64, u64)> {
    session
        .windows
        .iter()
        .flat_map(|window| window.tabs.iter().map(move |tab| (window, tab)))
        .filter(|(_, tab)| tab.url == address && !tab.failed)
        .min_by_key(|(window, tab)| window.active != tab.id)
        .map(|(window, tab)| (window.id, tab.id))
}

impl crate::App {
    pub(super) fn focus_existing_lightweight_player(
        &mut self,
        address: &str,
    ) -> Result<bool, String> {
        let Some((wid, tab)) = existing_lightweight_tab(&self.state.session, address) else {
            return Ok(false);
        };
        if let Some(frame) = self.frames.get(&wid) {
            unsafe {
                if IsIconic(frame.hwnd) != 0 {
                    ShowWindow(frame.hwnd, SW_RESTORE);
                }
                if GetForegroundWindow() != frame.hwnd {
                    SetForegroundWindow(frame.hwnd);
                }
            }
        }
        self.action(wid, model::Action::Select(tab), None, None)?;
        Ok(true)
    }

    /// Release the old controller before recreating this tab. Navigating the
    /// existing controller can retain a frozen full page in back/forward cache.
    pub(super) fn toggle_player(&mut self, hwnd: HWND, id: u64, url: &str) -> Result<(), String> {
        if self.closing.is_some() {
            return Ok(());
        }
        let (next, prompt) = if let Some(target) = model::player::local(url) {
            (target.website(), "Close the lightweight player and reopen this video on the full website? Playback may restart.")
        } else if let Some(target) = model::player::from_site(url) {
            let address = target.address();
            if self.focus_existing_lightweight_player(&address)? {
                return Ok(());
            }
            (address, "Close the full page and play this video in the provider’s embedded player? This clears this tab’s back history and unsaved changes. Playback may restart. Chat and recommendations stay on the full website.\n\nSome videos cannot be embedded. Press Ctrl+Shift+K again to return to the full site.")
        } else {
            dialog::info(
                hwnd,
                "Lightweight player",
                "Open a YouTube video, Twitch channel or Twitch video first.",
            );
            return Ok(());
        };
        // SourceChanged can reach WebView2 before its event reaches the shell.
        // Bind consent to this exact committed URL. Video sites can keep
        // fetching subresources long after the top-level document is usable.
        let player_document = |live: &crate::Live| {
            live.view
                .committed_document_source()
                .filter(|(source, _)| same_player_source(url, source))
                .or_else(|| {
                    // A same-document navigation may have no ContentLoading
                    // event. A settled, exact source still qualifies.
                    live.view
                        .document_stamp_for_source(url)
                        .map(|stamp| (url.to_owned(), stamp))
                })
        };
        let stamp = match self.live.get(&id) {
            Some(live) => Some(
                player_document(live)
                    .ok_or("Wait for navigation to finish before switching players.")?,
            ),
            None => None,
        };
        if !dialog::confirm(hwnd, "Lightweight player", prompt) {
            return Ok(());
        }
        let approved = stamp
            .as_ref()
            .map(|(source, _)| source.as_str())
            .unwrap_or(url);
        let shell_changed = self
            .state
            .session
            .tab(id)
            .is_none_or(|t| t.url != url && t.url != approved);
        let source_changed = match (stamp, self.live.get(&id)) {
            (Some((source, stamp)), Some(live)) => {
                player_document(live).is_none_or(|(now, _)| now != source) || !stamp.is_current()
            }
            (None, None) => false,
            _ => true,
        };
        if source_changed || self.closing.is_some() || shell_changed {
            return Err("The page changed while switching players. Try again.".into());
        }
        if engine::downloads::active(id) {
            return Err("Finish or cancel downloads in this tab before switching players.".into());
        }
        self.stop_capture();
        self.native_players.retain(|p| p.tab != id);
        self.live.remove(&id);
        ui::icons::clear(id);
        ui::previews::clear(id);
        if let Some(t) = self.state.session.tab_mut(id) {
            t.url = next;
            t.title.clear();
            t.scroll = 0;
            t.audio = false;
            t.failed = false;
            t.loading = true;
            t.sleeping = false;
            t.discarded = false;
        }
        self.dirty = true;
        self.engine_failed = false;
        self.sync()
    }
}
const PLAYERS: [(&str, &str); 3] = [
    ("YouTube", "https://www.youtube.com/"),
    ("Twitch", "https://www.twitch.tv/"),
    ("Kick", "https://kick.com/"),
];
const BROWSE: [(&str, &str); 4] = [
    ("Reddit", "https://www.reddit.com/"),
    ("X", "https://x.com/"),
    ("Discord", "https://discord.com/app"),
    ("GitHub", "https://github.com/"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Existing(u64),
    Start(&'static str),
}

impl Page {
    fn available_in(self, window: &Window) -> bool {
        match self {
            Self::Existing(id) => window
                .tabs
                .iter()
                .any(|tab| tab.id == id && navigation::allowed(&tab.url)),
            Self::Start(url) => navigation::allowed(url),
        }
    }
}

fn choose(
    hwnd: HWND,
    s: &Session,
    wid: u64,
    prompt: &str,
    choices: &[(&str, &'static str)],
    skip: Option<u64>,
) -> Option<(Page, Option<bool>)> {
    let w = s.window(wid)?;
    let mut tabs: Vec<_> = w
        .tabs
        .iter()
        .filter(|t| Some(t.id) != skip && navigation::allowed(&t.url))
        .collect();
    tabs.sort_by_key(|t| (t.id != w.active, !t.audio, t.workspace != NAME));
    let mut labels: Vec<_> = tabs
        .iter()
        .map(|t| {
            let action = if t.workspace == NAME {
                "Use tab"
            } else {
                "Move here"
            };
            let protection = if t.keep_awake {
                "   ·   Keep awake on"
            } else {
                ""
            };
            format!(
                "{action}   ·   {}   ·   {}{protection}",
                t.title,
                navigation::origin(&t.url)
            )
        })
        .collect();
    labels.extend(
        choices
            .iter()
            .map(|(name, _)| format!("Open {name} in a new tab")),
    );
    // Keep the normal two-step pairing flow. Selecting the optional action
    // first requests protection for this pane only, even for a new tab.
    let protect = labels.len();
    labels.push("Keep a tab awake during idle cleanup (uses more RAM)…".into());
    let mut index = dialog::pick(hwnd, prompt, &labels)?;
    let awake = if index == protect {
        index = dialog::pick(
            hwnd,
            "Keep tab awake for streams or embedded chat",
            &labels[..protect],
        )?;
        Some(true)
    } else {
        None
    };
    let page = match tabs.get(index) {
        Some(t) => Page::Existing(t.id),
        None => Page::Start(choices.get(index - tabs.len())?.1),
    };
    Some((page, awake))
}

fn place(s: &mut Session, wid: u64, page: Page) -> u64 {
    match page {
        Page::Start(url) => s.new_tab(wid, url.into(), false),
        Page::Existing(id) => {
            s.move_to_workspace(id, NAME.into());
            id
        }
    }
}

fn pair(s: &mut Session, wid: u64, player: Page, browser: Page, awake: [Option<bool>; 2]) {
    let Some(window) = s.window_mut(wid) else {
        return;
    };
    if player == browser || !player.available_in(window) || !browser.available_in(window) {
        return;
    }
    window.split = None;
    s.set_workspace(wid, NAME.into());
    let left = place(s, wid, player);
    let right = place(s, wid, browser);
    s.select(left);
    s.toggle_split(wid, right);
    if let Some(window) = s.window_mut(wid) {
        if window.active == left && window.split == Some(right) {
            window.streaming_pair = Some([left, right]);
            // Sync will show both panes and cancel pending suspension. Use the
            // existing tab flags so later cleanup and manual controls agree.
            for (id, setting) in [left, right].into_iter().zip(awake) {
                if let Some(enabled) = setting {
                    if let Some(tab) = window.tabs.iter_mut().find(|tab| tab.id == id) {
                        tab.keep_awake = enabled;
                    }
                }
            }
        }
    }
}

fn resume_pair(window: &Window) -> Option<[u64; 2]> {
    let mut tabs = window
        .tabs
        .iter()
        .filter(|tab| tab.workspace == NAME && navigation::allowed(&tab.url))
        .map(|tab| tab.id);
    // Selecting the companion swaps the active and split tabs. Resume the
    // explicitly chosen roles regardless of temporary changes to the split.
    if let Some([left, right]) = window.streaming_pair {
        return (left != right
            && tabs.clone().any(|id| id == left)
            && tabs.clone().any(|id| id == right))
        .then_some([left, right]);
    }
    // Older sessions can have a Streaming split without a saved pair.
    if window.workspace == NAME {
        if let Some(right) = window.split.filter(|&id| id != window.active) {
            let left = window.active;
            if tabs.clone().any(|id| id == left) && tabs.clone().any(|id| id == right) {
                return Some([left, right]);
            }
        }
    }
    let pair = [tabs.next()?, tabs.next()?];
    tabs.next().is_none().then_some(pair)
}

pub(super) fn open(hwnd: HWND, s: &mut Session, wid: u64) {
    let Some(w) = s.window(wid) else { return };
    if let Some([left, right]) = resume_pair(w) {
        let (Some(a), Some(b)) = (s.tab(left), s.tab(right)) else {
            return;
        };
        let toggle = |pane: &str, tab: &model::Tab| {
            let action = if tab.keep_awake {
                "turn off Keep awake"
            } else {
                "keep tab awake"
            };
            format!(
                "Resume and {action}   ·   {pane}   ·   {}",
                navigation::origin(&tab.url)
            )
        };
        let mut choices = vec![
            "Resume the streaming workspace".to_owned(),
            "Choose a different pair of tabs".to_owned(),
            toggle("Left", a),
            toggle("Right", b),
        ];
        if a.keep_awake == b.keep_awake {
            choices.push(if a.keep_awake {
                "Resume and turn off Keep awake for both tabs".into()
            } else {
                "Resume and keep both tabs awake during idle cleanup".into()
            });
        }
        let setting = match dialog::pick(hwnd, "Streaming workspace", &choices) {
            Some(0) => Some([None, None]),
            Some(1) => None,
            Some(2) => Some([Some(!a.keep_awake), None]),
            Some(3) => Some([None, Some(!b.keep_awake)]),
            Some(4) if a.keep_awake == b.keep_awake => Some([Some(!a.keep_awake); 2]),
            _ => return,
        };
        if let Some(awake) = setting {
            pair(s, wid, Page::Existing(left), Page::Existing(right), awake);
            return;
        }
    }
    let Some((player, left_awake)) = choose(
        hwnd,
        s,
        wid,
        "Choose a stream for the left pane",
        &PLAYERS,
        None,
    ) else {
        return;
    };
    let skip = match &player {
        Page::Existing(id) => Some(*id),
        _ => None,
    };
    let Some((companion, right_awake)) = choose(
        hwnd,
        s,
        wid,
        "Choose a page for the right pane",
        &BROWSE,
        skip,
    ) else {
        return;
    };
    pair(s, wid, player, companion, [left_awake, right_awake]);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_same_origin_same_video_watch_rewrites_can_be_considered_before_consent() {
        let watch = "https://www.youtube.com/watch?v=abcdefghijk";
        assert!(same_player_source(watch, &format!("{watch}&pp=foo")));
        for other in [
            "https://www.youtube.com/watch?v=another0001",
            "https://www.youtube.com/watch?v=abcdefghijk&v=abcdefghijk",
            "https://www.youtube.com/embed/abcdefghijk",
            "https://youtube.com/watch?v=abcdefghijk",
            "https://www.youtube.com.example/watch?v=abcdefghijk",
        ] {
            assert!(!same_player_source(watch, other));
        }
    }

    #[test]
    fn moves_the_existing_controller_ids_and_retains_other_workspaces() {
        let mut s = Session::default();
        let wid = s.new_window("https://example.org/".into());
        let a = s.new_tab(wid, "https://example.com/live".into(), true);
        let b = s.new_tab(wid, "https://example.com/browse".into(), true);
        s.tab_mut(a).unwrap().scroll = 180;
        s.tab_mut(b).unwrap().scroll = 725;
        pair(&mut s, wid, Page::Existing(a), Page::Existing(b), [None; 2]);
        let w = s.window(wid).unwrap();
        assert_eq!((w.active, w.split), (a, Some(b)));
        assert_eq!(w.visible().len(), 2);
        assert_eq!(w.tabs.len(), 3);
        assert_eq!(s.tab(a).unwrap().scroll, 180);
        assert_eq!(s.tab(b).unwrap().scroll, 725);
        s.set_workspace(wid, String::new());
        assert_eq!(s.window(wid).unwrap().visible().len(), 1);
    }
    #[test]
    fn new_player_and_social_page_use_a_shared_workspace() {
        let mut s = Session::default();
        let wid = s.new_window(String::new());
        pair(
            &mut s,
            wid,
            Page::Start(PLAYERS[1].1),
            Page::Start(BROWSE[0].1),
            [None; 2],
        );
        let w = s.window(wid).unwrap();
        assert_eq!(w.workspace, NAME);
        assert_eq!(w.active_tab().unwrap().url, PLAYERS[1].1);
        assert_eq!(s.tab(w.split.unwrap()).unwrap().url, BROWSE[0].1);
    }

    #[test]
    fn resume_preserves_selected_roles_after_live_split_changes() {
        let mut s = Session::default();
        let wid = s.new_window(String::new());
        s.set_workspace(wid, NAME.into());
        let other = s.new_tab(wid, "https://example.com/older".into(), false);
        let right = s.new_tab(wid, BROWSE[0].1.into(), false);
        let left = s.new_tab(wid, PLAYERS[0].1.into(), false);
        assert_eq!(resume_pair(s.window(wid).unwrap()), None);

        pair(
            &mut s,
            wid,
            Page::Existing(left),
            Page::Existing(right),
            [None; 2],
        );
        assert_eq!(resume_pair(s.window(wid).unwrap()), Some([left, right]));
        s.select(right);
        let swapped = s.window(wid).unwrap();
        assert_eq!((swapped.active, swapped.split), (right, Some(left)));
        assert_eq!(resume_pair(swapped), Some([left, right]));
        s.select(other);
        let browsing = s.window(wid).unwrap();
        assert_eq!((browsing.active, browsing.split), (other, Some(left)));
        assert_eq!(resume_pair(browsing), Some([left, right]));

        s.set_workspace(wid, String::new());
        assert_eq!(resume_pair(s.window(wid).unwrap()), Some([left, right]));
        s.move_to_workspace(left, String::new());
        assert_eq!(resume_pair(s.window(wid).unwrap()), None);
    }

    #[test]
    fn resume_uses_the_live_split_in_a_legacy_session_with_extra_tabs() {
        let mut s = Session::default();
        let wid = s.new_window(String::new());
        s.set_workspace(wid, NAME.into());
        s.new_tab(wid, "https://example.com/older".into(), false);
        let left = s.new_tab(wid, PLAYERS[0].1.into(), false);
        let right = s.new_tab(wid, BROWSE[0].1.into(), false);
        s.select(left);
        s.toggle_split(wid, right);
        assert_eq!(resume_pair(s.window(wid).unwrap()), Some([left, right]));
    }

    #[test]
    fn resume_ignores_blank_tabs_and_reuses_both_original_pages() {
        let mut s = Session::default();
        let wid = s.new_window(String::new());
        s.set_workspace(wid, NAME.into());
        let left = s.new_tab(wid, PLAYERS[1].1.into(), false);
        s.new_tab(wid, String::new(), false);
        let right = s.new_tab(wid, BROWSE[2].1.into(), false);
        s.set_workspace(wid, String::new());

        assert_eq!(resume_pair(s.window(wid).unwrap()), Some([left, right]));
        pair(
            &mut s,
            wid,
            Page::Existing(left),
            Page::Existing(right),
            [None; 2],
        );
        let window = s.window(wid).unwrap();
        assert_eq!((window.active, window.split), (left, Some(right)));
        assert_eq!(window.tabs.len(), 4);
    }

    #[test]
    fn invalid_or_duplicate_pair_leaves_the_existing_layout_intact() {
        let mut s = Session::default();
        let wid = s.new_window(PLAYERS[0].1.into());
        let left = s.window(wid).unwrap().active;
        let right = s.new_tab(wid, BROWSE[1].1.into(), false);
        pair(
            &mut s,
            wid,
            Page::Existing(left),
            Page::Existing(right),
            [None; 2],
        );
        let other = s.new_window(PLAYERS[2].1.into());
        let foreign = s.window(other).unwrap().active;
        let before = s.clone();

        pair(
            &mut s,
            wid,
            Page::Existing(left),
            Page::Existing(left),
            [Some(true); 2],
        );
        pair(
            &mut s,
            wid,
            Page::Existing(left),
            Page::Existing(foreign),
            [Some(true); 2],
        );
        assert_eq!(s, before);
    }

    #[test]
    fn protection_applies_to_selected_tabs_only_and_survives_workspace_changes() {
        use model::lifecycle::{decide, Pressure, Risk, State};
        use std::time::Duration;

        let mut s = Session::default();
        let wid = s.new_window("https://example.org/".into());
        let other = s.window(wid).unwrap().active;
        let chat = s.new_tab(wid, BROWSE[2].1.into(), false);
        s.tab_mut(chat).unwrap().keep_awake = true;
        pair(
            &mut s,
            wid,
            Page::Start(PLAYERS[1].1),
            Page::Existing(chat),
            [Some(true), None],
        );
        let stream = s.window(wid).unwrap().active;
        s.set_workspace(wid, String::new());
        assert!(!s.tab(other).unwrap().keep_awake);
        for id in [stream, chat] {
            let tab = s.tab(id).unwrap();
            assert!(tab.keep_awake);
            assert_eq!(
                decide(
                    tab,
                    &model::Settings::default(),
                    Some(Duration::from_secs(86400)),
                    Some(Risk::Clear),
                    Pressure::Critical,
                ),
                State::ActiveBackground,
            );
        }
        pair(
            &mut s,
            wid,
            Page::Existing(stream),
            Page::Existing(chat),
            [Some(false), None],
        );
        assert!(!s.tab(stream).unwrap().keep_awake);
        assert!(s.tab(chat).unwrap().keep_awake);
    }
}
