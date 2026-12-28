use crate::{queue, App, Live, Msg};
use engine::navigation_history::{Entry, Watch};
use model::Action;
use std::{mem::size_of_val, ptr, time::Instant};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    System::{
        StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_IO},
        Threading::GetCurrentThreadId,
    },
    UI::Input::KeyboardAndMouse::GetActiveWindow,
    UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetForegroundWindow, HMENU, MF_GRAYED,
        MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN,
    },
};

const MANAGE: u32 = 1;
const FIRST_ENTRY: u32 = 2;

#[derive(Default)]
pub(super) struct Pending {
    sequence: u64,
    watch: Option<Watch>,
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

        self.navigation_history.watch =
            visible_live(self, tab, hwnd).and_then(|live| Watch::start(&live.view));
        let complete =
            move |entries| queue(Msg::NavigationHistoryReady(Reply { request, entries }));
        if let Some(watch) = &self.navigation_history.watch {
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
        let watch = self.navigation_history.watch.take();
        if request.started.elapsed().as_secs() >= 2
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
        let Some(command) = self.frames[&request.window].track_chrome_menu(|| {
            navigation_menu(
                request.hwnd,
                point,
                entries.as_deref(),
                request.back,
                self.profile.private,
            )
        }) else {
            return;
        };
        if !request.current(self) {
            return;
        }
        if command == MANAGE {
            if !self.profile.private {
                queue(Msg::Act(request.window, Action::History));
            }
            return;
        }
        if let Some((watch, entry)) = watch.zip(
            command
                .checked_sub(FIRST_ENTRY)
                .and_then(|index| entries.as_ref()?.get(index as usize)),
        ) {
            if watch.navigate(entry).is_ok() {
                self.focus_view(request.window);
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

fn navigation_menu(
    hwnd: HWND,
    anchor: POINT,
    entries: Option<&[Entry]>,
    back: bool,
    private: bool,
) -> Option<u32> {
    let menu = Popup::new()?;
    let rows = entries.unwrap_or_default();
    if rows.is_empty() {
        let label = match entries {
            None => "Page history is unavailable",
            Some(_) if back => "No earlier pages",
            Some(_) => "No later pages",
        };
        menu.add(MF_GRAYED, 0, label)?;
    }
    for (index, entry) in rows.iter().enumerate() {
        // Treat page titles as literal labels in the native menu.
        menu.add(
            MF_STRING,
            FIRST_ENTRY + index as u32,
            &entry.label.replace('&', "&&"),
        )?;
    }
    if unsafe { AppendMenuW(menu.0, MF_SEPARATOR, 0, ptr::null()) } == 0 {
        return None;
    }
    menu.add(
        if private { MF_GRAYED } else { MF_STRING },
        MANAGE,
        "Manage history",
    )?;
    let selected = unsafe { ui::menu::track_popup(hwnd, menu.0, anchor, TPM_LEFTALIGN) };
    (selected != 0).then_some(selected)
}

struct Popup(HMENU);

impl Popup {
    fn new() -> Option<Self> {
        let handle = unsafe { CreatePopupMenu() };
        (!handle.is_null()).then(|| Self(handle))
    }

    fn add(&self, flags: u32, id: u32, label: &str) -> Option<()> {
        let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
        (unsafe { AppendMenuW(self.0, flags, id as usize, label.as_ptr()) } != 0).then_some(())
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}
