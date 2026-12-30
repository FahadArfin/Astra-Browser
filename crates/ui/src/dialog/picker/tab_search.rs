use super::*;
use crate::popup_motion::{ease, progress, DISMISS, REVEAL, TICK_MS};
use std::time::Instant;

pub(super) const TIMER: usize = 0x4174;
pub(super) const SHOW_ALL: u32 = WM_APP + 91;

pub fn search_tabs(owner: HWND, labels: &[String], keys: &[String]) -> Option<usize> {
    let icons = vec![ChoiceIcon::Page; labels.len()];
    show(owner, labels, keys, &icons, "Search tabs", false)
}

pub fn search_recently_closed(
    owner: HWND,
    labels: &[String],
    keys: &[String],
    icons: &[ChoiceIcon],
) -> Option<usize> {
    show(owner, labels, keys, icons, "Search recently closed", true)
}

fn show(
    owner: HWND,
    labels: &[String],
    keys: &[String],
    icons: &[ChoiceIcon],
    title: &str,
    show_initial_results: bool,
) -> Option<usize> {
    if labels.len() != keys.len() {
        return None;
    }
    let state = Picker {
        tabs: Some(Search {
            keys,
            title,
            show_initial_results,
            show_all: Cell::new(show_initial_results),
            height: Cell::new(0),
            flight: Cell::new(None),
        }),
        labels,
        description: "",
        initial_selection: None,
        activate_on_click: true,
        icons,
        search_keys: OnceCell::new(),
        hover: Cell::new(None),
        pressed: Cell::new(None),
    };
    let template = state.template(title);
    let result = unsafe {
        let anchor = flyout::take_anchor(owner)
            .map(|a| a.bounds)
            .unwrap_or_else(|| {
                // A keyboard invocation can arrive while the toolbar is hidden.
                let mut r = RECT::default();
                GetWindowRect(owner, &mut r);
                r.left = r.right - 32;
                r.right -= 16;
                r.bottom = r.top + 8;
                r
            });
        template.show_flyout(
            owner,
            anchor,
            Some(dialog_proc),
            (&raw const state) as LPARAM,
        )
    };
    (result > 0).then(|| (result - 1) as usize)
}
pub(super) struct Search<'a> {
    pub(super) keys: &'a [String],
    pub(super) title: &'a str,
    show_initial_results: bool,
    pub(super) show_all: Cell<bool>,
    height: Cell<i32>,
    flight: Cell<Option<HeightFlight>>,
}

#[derive(Clone, Copy)]
struct HeightFlight {
    start: Instant,
    from: i32,
    target: i32,
    width: i32,
}

pub(super) unsafe fn expand_empty(search: HWND, list: HWND) -> bool {
    SendMessageW(list, LB_GETCOUNT, 0, 0) == 0
        && control_text(search).trim().is_empty()
        && SendMessageW(GetParent(search), SHOW_ALL, 0, 0) != 0
}
// Use the same background as the header, including on theme changes.
unsafe extern "system" fn surface_edit(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    edit: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(surface_edit), id);
    }
    if msg == WM_CTLCOLOREDIT && lp as usize == edit && !Theme::for_window(hwnd).high {
        return DefSubclassProc(hwnd, WM_CTLCOLORSTATIC, wp, lp);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
impl Search<'_> {
    pub(super) fn reset_show_all(&self) {
        self.show_all.set(self.show_initial_results);
    }

    fn width(m: &Layout) -> i32 {
        m.width(320, 440, m.px(400))
    }
    pub(super) unsafe fn layout(&self, dialog: HWND) {
        let m = Layout::new(dialog);
        let top = m.content_top();
        let width = Self::width(&m);
        let d = |n| m.px(n);
        ShowWindow(item(dialog, flyout::HEADING), SW_HIDE);
        place(item(dialog, LABEL), d(11), (top - d(18)) / 2, d(18), d(18));
        let search = item(dialog, SEARCH);
        SetWindowSubclass(dialog, Some(surface_edit), 0, search as usize);
        place(search, d(31), (top - d(18)) / 2, width - d(77), d(20));
        edit_margin(search, d(8));
        SendMessageW(
            search,
            windows_sys::Win32::UI::Controls::EM_SETCUEBANNER,
            1,
            wide(self.title).as_ptr() as LPARAM,
        );
        let list = item(dialog, RESULTS);
        SendMessageW(list, LB_SETITEMHEIGHT, 0, d(ROW_HEIGHT) as LPARAM);
        let message = if self.show_initial_results {
            "No matching tabs, groups or windows"
        } else {
            "No matching tabs"
        };
        SetWindowTextW(item(dialog, STATUS), wide(message).as_ptr());
        self.stop(dialog);
        self.height.set(top + 1);
        m.resize(width, top + 1);
    }
    pub(super) unsafe fn results(&self, dialog: HWND, count: usize, collapsed: bool) {
        let m = Layout::new(dialog);
        let top = m.content_top();
        let width = Self::width(&m);
        let pad = m.px(6);
        let rows = (count.clamp(1, 7) as i32 * m.px(ROW_HEIGHT))
            .min((m.max_height() - top - 2 * pad).max(1));
        let list = item(dialog, RESULTS);
        let status = item(dialog, STATUS);
        place(list, pad, top + pad, width - 2 * pad, rows);
        place(status, m.px(18), top + m.px(13), width - m.px(36), m.px(22));
        ShowWindow(
            status,
            if !collapsed && count == 0 {
                SW_SHOWNA
            } else {
                SW_HIDE
            },
        );
        ShowWindow(list, if count > 0 { SW_SHOWNA } else { SW_HIDE });
        InvalidateRect(list, null(), 1);
        let target = if collapsed {
            top + 1
        } else {
            top + rows + 2 * pad
        };
        let flight = self.flight.get();
        if flight.is_some_and(|flight| flight.target == target) {
            return;
        }
        let from = self.height.get();
        if from != target
            && crate::animations_enabled()
            && (flight.is_some() || SetTimer(dialog, TIMER, TICK_MS, None) != 0)
        {
            self.flight.set(Some(HeightFlight {
                start: Instant::now(),
                from,
                target,
                width,
            }));
        } else {
            self.stop(dialog);
            if from != target {
                self.height.set(target);
                m.resize(width, target);
            }
        }
    }
    pub(super) unsafe fn tick(&self, dialog: HWND) {
        let Some(flight) = self.flight.get() else {
            return;
        };
        if flyout::closing(dialog) {
            self.stop(dialog);
            return;
        }
        let duration = if flight.target > flight.from {
            REVEAL
        } else {
            DISMISS
        };
        let t = progress(flight.start.elapsed(), duration);
        if t == 1.0 {
            self.stop(dialog);
        }
        let height = flight.from + ((flight.target - flight.from) as f32 * ease(t)).round() as i32;
        self.apply_height(dialog, height, flight.width);
    }

    pub(super) unsafe fn motion_preference_changed(&self, dialog: HWND) {
        if let Some(flight) = self.flight.get() {
            if !crate::animations_enabled() {
                self.stop(dialog);
                self.apply_height(dialog, flight.target, flight.width);
            }
        }
    }

    unsafe fn stop(&self, dialog: HWND) {
        if self.flight.take().is_some() {
            KillTimer(dialog, TIMER);
        }
    }

    unsafe fn apply_height(&self, dialog: HWND, height: i32, width: i32) {
        if self.height.replace(height) != height {
            Layout::new(dialog).resize(width, height);
        }
    }
}
