use super::*;
use std::time::Instant;

pub(super) const TIMER: usize = 0x4174;
pub(super) const SHOW_ALL: u32 = WM_APP + 91;

pub fn search_tabs(owner: HWND, labels: &[String], keys: &[String]) -> Option<usize> {
    if labels.len() != keys.len() {
        return None;
    }
    show(owner, labels, keys)
}

fn show(owner: HWND, labels: &[String], keys: &[String]) -> Option<usize> {
    let icons = vec![ChoiceIcon::Page; labels.len()];
    let state = Picker {
        tabs: Some(Search {
            keys,
            show_all: Cell::new(false),
            height: Cell::new(0),
            flight: Cell::new(None),
        }),
        labels,
        description: "",
        initial_selection: None,
        activate_on_click: true,
        icons: &icons,
        search_keys: OnceCell::new(),
        hover: Cell::new(None),
        pressed: Cell::new(None),
    };
    let template = state.template("Search tabs");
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
    pub(super) show_all: Cell<bool>,
    height: Cell<i32>,
    flight: Cell<Option<(Instant, i32, i32)>>,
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
            wide("Search tabs").as_ptr() as LPARAM,
        );
        let list = item(dialog, RESULTS);
        SendMessageW(list, LB_SETITEMHEIGHT, 0, d(ROW_HEIGHT) as LPARAM);
        SetWindowTextW(item(dialog, STATUS), wide("No matching tabs").as_ptr());
        self.flight.set(None);
        KillTimer(dialog, TIMER);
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
        if self.flight.get().is_some_and(|(_, _, end)| end == target) {
            return;
        }
        let from = self.height.get();
        if from != target && crate::animations_enabled() && SetTimer(dialog, TIMER, 12, None) != 0 {
            self.flight.set(Some((Instant::now(), from, target)));
        } else {
            self.flight.set(None);
            KillTimer(dialog, TIMER);
            if from != target {
                self.height.set(target);
                m.resize(width, target);
            }
        }
    }
    pub(super) unsafe fn tick(&self, dialog: HWND) {
        let Some((start, from, to)) = self.flight.get() else {
            return;
        };
        let t = (start.elapsed().as_secs_f32() / 0.18).min(1.);
        let closing = flyout::closing(dialog);
        if t >= 1. || closing {
            KillTimer(dialog, TIMER);
            self.flight.set(None);
        }
        if closing {
            return;
        }
        let h = to + ((from - to) as f32 * (1. - t).powi(3)).round() as i32;
        if self.height.replace(h) != h {
            let m = Layout::new(dialog);
            m.resize(Self::width(&m), h);
        }
    }
}
