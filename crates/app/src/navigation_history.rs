use crate::{queue, App, Live, Msg};
use engine::navigation_history::{Entry, Watch};
use model::Action;
use std::{
    mem::size_of_val,
    ptr,
    time::{Duration, Instant},
};
use ui::menu::{history_menu, HistoryChoice, HistoryRow};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    System::{
        StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_IO},
        Threading::GetCurrentThreadId,
    },
    UI::Input::KeyboardAndMouse::GetActiveWindow,
    UI::WindowsAndMessaging::GetForegroundWindow,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Pending {
    sequence: u64,
    watch: Option<(Instant, Watch)>,
}

impl Pending {
    pub(super) fn retire_stale_watch(&mut self) {
        if self.watch.as_ref().is_some_and(|(started, watch)| {
            started.elapsed() >= REQUEST_TIMEOUT || !watch.current()
        }) {
            // WebView2 may leave a callback in flight after a document closes.
            // Release the COM handle and ignore any reply from that request.
            self.sequence = self.sequence.wrapping_add(1);
            self.watch = None;
        }
    }
}

#[derive(Clone, Copy)]
struct Request {
    sequence: u64,
    started: Instant,
    window: u64,
    hwnd: HWND,
    tab: u64,
    epoch: Option<u64>,
    back: bool,
    off_input_desktop: bool,
}

pub(super) struct Reply {
    request: Request,
    entries: Option<Vec<Entry>>,
}

impl Request {
    fn current(self, app: &App) -> bool {
        self.sequence == app.navigation_history.sequence
            && app.closing.is_none()
            && app.restart.is_none()
            && unsafe { GetActiveWindow() } == self.hwnd
            && (unsafe { GetForegroundWindow() } == self.hwnd
                || (self.off_input_desktop && on_non_input_desktop()))
            && app
                .frames
                .get(&self.window)
                .is_some_and(|frame| frame.hwnd == self.hwnd && !frame.fullscreen)
            && app
                .state
                .session
                .window(self.window)
                .is_some_and(|window| window.active == self.tab)
            && visible_live(app, self.tab, self.hwnd).map(|live| live.epoch) == self.epoch
    }
}

impl App {
    pub(super) fn request_navigation_history(&mut self, wid: u64, back: bool) {
        let Some(frame) = self.frames.get(&wid) else {
            return;
        };
        let Some(window) = self.state.session.window(wid) else {
            return;
        };
        let hwnd = frame.hwnd;
        let tab = window.active;
        let epoch = visible_live(self, tab, hwnd).map(|live| live.epoch);
        self.navigation_history.sequence = self.navigation_history.sequence.wrapping_add(1);
        self.navigation_history.watch = None;
        let request = Request {
            sequence: self.navigation_history.sequence,
            started: Instant::now(),
            window: wid,
            hwnd,
            tab,
            epoch,
            back,
            off_input_desktop: unsafe { GetForegroundWindow() } != hwnd && on_non_input_desktop(),
        };
        if !request.current(self) {
            return;
        }
        self.popup.hide();

        self.navigation_history.watch = visible_live(self, tab, hwnd)
            .and_then(|live| Watch::start(&live.view))
            .map(|watch| (request.started, watch));
        let complete =
            move |entries| queue(Msg::NavigationHistoryReady(Reply { request, entries }));
        if let Some((_, watch)) = &self.navigation_history.watch {
            if watch.read(back, complete).is_ok() {
                return;
            }
        }
        complete(epoch.is_none().then(Vec::new));
    }

    pub(super) fn show_navigation_history(&mut self, reply: Reply) {
        let Reply { request, entries } = reply;
        if request.sequence != self.navigation_history.sequence {
            return;
        }
        let watch = self.navigation_history.watch.take().map(|(_, watch)| watch);
        if request.started.elapsed() >= REQUEST_TIMEOUT
            || !request.current(self)
            || watch.as_ref().is_some_and(|watch| !watch.current())
        {
            return;
        }
        let button = if request.back {
            Action::Back
        } else {
            Action::Forward
        };
        let Some(anchor) = crate::frame::action_anchor(request.hwnd, button) else {
            return;
        };
        let point = POINT {
            x: anchor.left,
            y: anchor.bottom,
        };
        // Borrow only icons that already belong to a live page of the same
        // origin in this profile. Never fetch or retain a history favicon.
        let rows = entries.as_deref().map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    let matches = |id: u64, live: &Live| {
                        live.origin == entry.origin && ui::icons::contains(id)
                    };
                    let icon_tab = self
                        .live
                        .get(&request.tab)
                        .filter(|live| matches(request.tab, live))
                        .map(|_| request.tab)
                        .or_else(|| {
                            self.live
                                .iter()
                                .find_map(|(&id, live)| matches(id, live).then_some(id))
                        });
                    HistoryRow {
                        title: &entry.label,
                        icon_tab,
                    }
                })
                .collect::<Vec<_>>()
        });
        let Some(command) = self.frames[&request.window].track_chrome_menu(|| {
            history_menu(
                request.hwnd,
                point,
                rows.as_deref(),
                request.back,
                self.profile.private,
            )
        }) else {
            return;
        };
        if !request.current(self) {
            return;
        }
        match command {
            HistoryChoice::Manage => {
                if !self.profile.private {
                    queue(Msg::Act(request.window, Action::History));
                }
            }
            HistoryChoice::Visit(index) => {
                if let Some((watch, entry)) =
                    watch.zip(entries.as_ref().and_then(|list| list.get(index)))
                {
                    if watch.navigate(entry).is_ok() {
                        self.focus_view(request.window);
                    }
                }
            }
        }
    }
}

fn on_non_input_desktop() -> bool {
    // A window on a separate desktop may be active on its own thread even
    // though it cannot be the user's foreground window. Keep this exception
    // confined to requests that began there and are still there.
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        let mut receives_input = 0i32;
        !desktop.is_null()
            && GetUserObjectInformationW(
                desktop,
                UOI_IO,
                ptr::from_mut(&mut receives_input).cast(),
                size_of_val(&receives_input) as u32,
                ptr::null_mut(),
            ) != 0
            && receives_input == 0
    }
}

fn visible_live(app: &App, tab: u64, hwnd: HWND) -> Option<&Live> {
    app.live
        .get(&tab)
        .filter(|live| live.shown && live.parent == hwnd && live.suspended_at.is_none())
}
