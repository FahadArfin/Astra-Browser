use crate::frame::motion;
use std::{
    cell::RefCell,
    mem::{size_of, size_of_val},
    ptr::null_mut,
    rc::{Rc, Weak},
    sync::OnceLock,
};
use ui::theme::Theme;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{IsWinEventHookInstalled, NotifyWinEvent},
            Controls::WM_MOUSELEAVE,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
            WindowsAndMessaging::*,
        },
    },
};

const ROW_HEIGHT: i32 = 36;
const INSET: i32 = 4;
const TEXT_LEADING: i32 = 40;
const TEXT_TRAILING: i32 = 16;
const MAX_ROWS: usize = 8;

mod accessibility;
mod animation;
mod paint;
pub(crate) mod predict;

pub struct Suggestions {
    predictions: predict::Predictions,
    // The window procedure holds a pointer to this allocation until WM_NCDESTROY.
    popup: Rc<RefCell<Popup>>,
}

impl Default for Suggestions {
    fn default() -> Self {
        Self {
            predictions: Default::default(),
            popup: Rc::new_cyclic(|weak| {
                RefCell::new(Popup {
                    weak: weak.clone(),
                    ..Popup::default()
                })
            }),
        }
    }
}

impl Suggestions {
    pub fn request(&self, site: crate::site_search::Site, text: &str) {
        let popup = self.popup.borrow();
        if popup.active
            && popup
                .items
                .first()
                .is_some_and(|r| r.0.starts_with("Search "))
        {
            self.predictions.request(site, text);
        }
    }

    pub fn finish(
        &mut self,
        frames: &std::collections::HashMap<u64, crate::frame::Frame>,
        settings: &model::Settings,
    ) {
        let Some((site, query, rows)) = self.predictions.take() else {
            return;
        };
        let (edit, wid, mut items) = {
            let popup = self.popup.borrow();
            if !settings.live_predictions
                || !popup.active
                || popup.selected.is_some()
                || popup.pressed.is_some()
                || unsafe { GetFocus() } != popup.edit
            {
                return;
            }
            (popup.edit, popup.wid, popup.items.clone())
        };
        let Some(frame) = frames.get(&wid) else {
            return;
        };
        if frame.edit != edit
            || frame.address_is_composing()
            || frame.text() != query
            || frame
                .search_site()
                .unwrap_or(crate::site_search::Site::Google)
                != site
        {
            return;
        }
        for row in rows {
            if !items.iter().any(|r| r.1 == row.1) {
                items.push(row);
            }
        }
        self.show(frame.hwnd, edit, wid, items);
    }

    pub fn refresh_theme(&mut self) {
        refresh_theme(&self.popup);
    }

    pub fn show(&mut self, hwnd: HWND, edit: HWND, wid: u64, mut items: Vec<(String, String)>) {
        self.predictions.cancel();
        if items.is_empty() {
            self.hide();
            return;
        }

        let Some(placement) = Placement::for_edit(hwnd, edit, items.len().min(MAX_ROWS)) else {
            self.hide();
            return;
        };
        let (mut window, owner) = {
            let popup = self.popup.borrow();
            (popup.window, popup.owner)
        };
        if !window.is_null() && owner != hwnd {
            unsafe { DestroyWindow(window) };
            window = null_mut();
        }
        if window.is_null() {
            window = self.create(hwnd);
        }
        if window.is_null() {
            return;
        }

        items.truncate(placement.rows);
        let (opening, changed, layout_changed) = {
            let mut popup = self.popup.borrow_mut();
            let opening = !popup.active;
            let changed = popup.edit != edit || popup.items != items;
            if changed {
                popup.clear();
                popup.items = items;
                popup.wid = wid;
                popup.edit = edit;
            }
            let layout_changed = popup.dpi != placement.dpi
                || popup.width != placement.width
                || popup.rtl != placement.rtl;
            if popup.dpi != placement.dpi {
                popup.fonts = unsafe { paint::Fonts::for_dpi(placement.dpi) };
                popup.dpi = placement.dpi;
            }
            popup.width = placement.width;
            popup.rtl = placement.rtl;
            popup.placement = Some(placement);
            popup.active = true;
            (opening, changed, layout_changed)
        };
        unsafe {
            if opening {
                refresh_theme(&self.popup);
                motion::apply_popup_preference(window);
                animation::reveal(&self.popup);
            }
            let alpha = self.popup.borrow().animation.alpha();
            if !placement.position(window, alpha, true) {
                self.popup.borrow_mut().active = false;
                animation::settle(&self.popup);
                return;
            }
            if opening {
                notify(window, EVENT_OBJECT_SHOW, 0);
            } else if changed {
                notify(window, EVENT_OBJECT_REORDER, 0);
            }
            if changed || layout_changed {
                InvalidateRect(window, std::ptr::null(), 0);
            }
        }
    }

    pub fn hide(&mut self) {
        self.predictions.cancel();
        hide(&self.popup);
    }

    pub fn is_visible(&self) -> bool {
        self.popup.borrow().active
    }

    pub fn step(&mut self, forward: bool) {
        let row = {
            let popup = self.popup.borrow();
            let count = popup.item_count();
            if count == 0 {
                return;
            }
            match (popup.selected, forward) {
                (Some(row), true) => (row + 1) % count,
                (Some(row), false) => (row + count - 1) % count,
                (None, true) => 0,
                (None, false) => count - 1,
            }
        };
        select(&self.popup, row);
    }

    pub fn value(&self) -> Option<String> {
        let popup = self.popup.borrow();
        if !popup.active {
            return None;
        }
        let (_, url) = popup.items.get(popup.selected?)?;
        Some(url.clone())
    }

    fn create(&self, owner: HWND) -> HWND {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        let name = w!("Astra.NavigationSuggestions");
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            if !REGISTERED.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    style: CS_DROPSHADOW,
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    lpszClassName: name,
                    ..Default::default()
                }) != 0
            }) {
                return null_mut();
            }

            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOINHERITLAYOUT,
                name,
                w!("Address suggestions"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                owner,
                null_mut(),
                instance,
                Rc::as_ptr(&self.popup).cast(),
            )
        }
    }
}

impl Drop for Suggestions {
    fn drop(&mut self) {
        let window = self.popup.borrow().window;
        if !window.is_null() {
            unsafe { DestroyWindow(window) };
        }
    }
}

#[derive(Default)]
struct Popup {
    weak: Weak<RefCell<Popup>>,
    window: HWND,
    owner: HWND,
    edit: HWND,
    wid: u64,
    active: bool,
    items: Vec<(String, String)>,
    selected: Option<usize>,
    hovered: Option<usize>,
    pressed: Option<usize>,
    dpi: u32,
    width: i32,
    rtl: bool,
    theme: Option<Theme>,
    fonts: paint::Fonts,
    placement: Option<Placement>,
    animation: animation::Animation,
}

impl Popup {
    fn clear(&mut self) {
        self.items.clear();
        self.wid = 0;
        self.edit = null_mut();
        self.selected = None;
        self.hovered = None;
        self.pressed = None;
        self.animation.clear_selection();
    }

    fn item_count(&self) -> usize {
        if self.active {
            self.items.len()
        } else {
            0
        }
    }

    fn hit(&self, position: LPARAM) -> Option<usize> {
        let x = position as i16 as i32;
        let y = (position >> 16) as i16 as i32;
        self.hit_point(x, y)
    }

    fn hit_point(&self, x: i32, y: i32) -> Option<usize> {
        let inset = px(INSET, self.dpi);
        if !self.active || x < inset || x >= self.width - inset || y < inset {
            return None;
        }
        let row = ((y - inset) / px(ROW_HEIGHT, self.dpi)) as usize;
        (row < self.items.len()).then_some(row)
    }

    fn row_bounds(&self, row: usize) -> RECT {
        let inset = px(INSET, self.dpi);
        let height = px(ROW_HEIGHT, self.dpi);
        let top = inset + row as i32 * height;
        RECT {
            left: inset,
            top,
            right: self.width - inset,
            bottom: top + height,
        }
    }

    fn invalidate_row(&self, row: Option<usize>) {
        if let Some(row) = row.filter(|_| !self.window.is_null()) {
            unsafe { InvalidateRect(self.window, &self.row_bounds(row), 0) };
        }
    }
}

fn select(data: &RefCell<Popup>, row: usize) {
    let (window, changed) = {
        let mut popup = data.borrow_mut();
        if row >= popup.item_count() {
            return;
        }
        let previous = popup.selected.replace(row);
        let hovered = popup.hovered.take();
        let changed = previous != Some(row);
        if changed {
            let window = popup.window;
            popup.animation.selection_changed(window, previous);
            popup.invalidate_row(previous);
            popup.invalidate_row(Some(row));
        }
        if hovered != previous && hovered != Some(row) {
            popup.invalidate_row(hovered);
        }
        (popup.window, changed)
    };
    if changed {
        notify(window, EVENT_OBJECT_SELECTION, row as i32 + 1);
    }
}

fn hide(data: &RefCell<Popup>) {
    let window = {
        let mut popup = data.borrow_mut();
        if !popup.active {
            return;
        }
        popup.active = false;
        popup.window
    };
    if !window.is_null() {
        animation::dismiss(data);
        notify(window, EVENT_OBJECT_HIDE, 0);
    }
}

fn refresh_theme(data: &RefCell<Popup>) {
    let (window, owner) = {
        let popup = data.borrow();
        (popup.window, popup.owner)
    };
    if window.is_null() {
        return;
    }
    let theme = Theme::for_window(owner);
    data.borrow_mut().theme = Some(theme);
    let corners = if theme.high {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUNDSMALL
    };
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            std::ptr::from_ref(&corners).cast(),
            size_of_val(&corners) as u32,
        );
        InvalidateRect(window, std::ptr::null(), 0);
    }
}

fn notify(window: HWND, event: u32, child: i32) {
    unsafe {
        if IsWinEventHookInstalled(event) != 0 {
            NotifyWinEvent(event, window, OBJID_CLIENT, child);
        }
    }
}

fn activate(data: &RefCell<Popup>, row: usize) -> bool {
    let (wid, url) = {
        let popup = data.borrow();
        if !popup.active {
            return false;
        }
        let Some((_, url)) = popup.items.get(row) else {
            return false;
        };
        (popup.wid, url.clone())
    };
    hide(data);
    crate::queue(crate::Msg::Go(wid, url));
    true
}

#[derive(Clone, Copy)]
struct Placement {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    dpi: u32,
    rows: usize,
    rtl: bool,
    above: bool,
}

impl Placement {
    fn clipped_height(self, alpha: u8) -> i32 {
        self.height - (px(12, self.dpi) * i32::from(255 - alpha) + 127) / 255
    }

    unsafe fn position(self, window: HWND, alpha: u8, show: bool) -> bool {
        let height = self.clipped_height(alpha);
        let top = self.y + if self.above { self.height - height } else { 0 };
        let flags = if show { SWP_SHOWWINDOW } else { SWP_NOZORDER };
        SetWindowPos(
            window,
            HWND_TOP,
            self.x,
            top,
            self.width,
            height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | flags,
        ) != 0
    }

    fn for_edit(owner: HWND, edit: HWND, rows: usize) -> Option<Self> {
        let mut anchor = RECT::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (dpi, rtl) = unsafe {
            if GetWindowRect(edit, &mut anchor) == 0
                || anchor.right <= anchor.left
                || GetMonitorInfoW(
                    MonitorFromWindow(edit, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                ) == 0
            {
                return None;
            }
            let styles = GetWindowLongW(owner, GWL_EXSTYLE) | GetWindowLongW(edit, GWL_EXSTYLE);
            (
                GetDpiForWindow(edit).max(96),
                styles as u32 & WS_EX_LAYOUTRTL != 0,
            )
        };
        Self::in_work_area(anchor, monitor.rcWork, dpi, rows, rtl)
    }

    fn in_work_area(anchor: RECT, work: RECT, dpi: u32, rows: usize, rtl: bool) -> Option<Self> {
        let leading = px(TEXT_LEADING, dpi);
        let trailing = px(TEXT_TRAILING, dpi);
        let width = (anchor.right - anchor.left + leading + trailing)
            .clamp(px(240, dpi), px(800, dpi))
            .min(work.right - work.left);
        // The native edit is vertically inset inside the painted address field.
        let gap = px(12, dpi);
        let inset = px(INSET, dpi);
        let row_height = px(ROW_HEIGHT, dpi);
        let below = (anchor.bottom + gap).max(work.top);
        let above = (anchor.top - gap).min(work.bottom);
        let rows_below = ((work.bottom - below - 2 * inset).max(0) / row_height) as usize;
        let rows_above = ((above - work.top - 2 * inset).max(0) / row_height) as usize;
        let use_above = rows_below < rows && rows_above > rows_below;
        let rows = rows.min(if use_above { rows_above } else { rows_below });
        if width <= 0 || rows == 0 {
            return None;
        }
        let height = 2 * inset + row_height * rows as i32;
        let x = if rtl {
            anchor.right + leading - width
        } else {
            anchor.left - leading
        };
        Some(Self {
            x: x.clamp(work.left, work.right - width),
            y: if use_above { above - height } else { below },
            width,
            height,
            dpi,
            rows,
            rtl,
            above: use_above,
        })
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let data = &*create.lpCreateParams.cast::<RefCell<Popup>>();
        {
            let mut popup = data.borrow_mut();
            popup.window = hwnd;
            popup.owner = create.hwndParent;
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, std::ptr::from_ref(data) as isize);
        return 1;
    }

    let Some(data) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Popup>).as_ref()
    else {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    };
    match message {
        WM_GETOBJECT if lparam as i32 == OBJID_CLIENT => {
            let weak = data.borrow().weak.clone();
            accessibility::object(hwnd, wparam, weak)
                .unwrap_or_else(|| DefWindowProcW(hwnd, message, wparam, lparam))
        }
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST if !data.borrow().active => HTTRANSPARENT as LRESULT,
        WM_ERASEBKGND => 1,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            refresh_theme(data);
            motion::apply_popup_preference(hwnd);
            animation::refresh_preference(data);
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_TIMER if wparam == animation::TIMER => {
            animation::tick(data);
            0
        }
        WM_PRINTCLIENT if wparam != 0 => {
            let mut bounds = RECT::default();
            if GetClientRect(hwnd, &mut bounds) != 0 {
                paint::draw(wparam as HDC, bounds, &data.borrow());
            }
            0
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_null() {
                let mut bounds = RECT::default();
                GetClientRect(hwnd, &mut bounds);
                paint::draw(dc, bounds, &data.borrow());
            }
            EndPaint(hwnd, &paint);
            0
        }
        WM_MOUSEMOVE => {
            let track = {
                let mut popup = data.borrow_mut();
                let row = popup.hit(lparam);
                let old = std::mem::replace(&mut popup.hovered, row);
                if old != row {
                    popup.invalidate_row(old);
                    popup.invalidate_row(row);
                }
                old.is_none() && row.is_some()
            };
            if track {
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                });
            }
            0
        }
        WM_MOUSELEAVE => {
            let mut popup = data.borrow_mut();
            let hovered = popup.hovered.take();
            popup.pressed = None;
            popup.invalidate_row(hovered);
            0
        }
        WM_LBUTTONDOWN => {
            let mut popup = data.borrow_mut();
            let row = popup.hit(lparam);
            popup.pressed = row;
            popup.invalidate_row(row);
            0
        }
        WM_LBUTTONUP => {
            let row = {
                let mut popup = data.borrow_mut();
                let pressed = popup.pressed.take();
                popup.invalidate_row(pressed);
                pressed.filter(|&row| popup.hit(lparam) == Some(row))
            };
            if let Some(row) = row {
                activate(data, row);
            }
            0
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, animation::TIMER);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            {
                let mut popup = data.borrow_mut();
                popup.window = null_mut();
                popup.owner = null_mut();
                popup.theme = None;
                popup.active = false;
                popup.placement = None;
                popup.animation = animation::Animation::default();
                popup.clear();
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn px(value: i32, dpi: u32) -> i32 {
    (value * dpi.max(96) as i32 + 48) / 96
}

#[cfg(test)]
mod tests {
    use super::{px, Placement, Popup, TEXT_LEADING};
    use windows_sys::Win32::Foundation::RECT;

    #[test]
    fn row_damage_matches_pointer_hit_bounds_at_scaled_dpi() {
        let popup = Popup {
            dpi: 144,
            width: 400,
            active: true,
            items: vec![(String::new(), String::new()); 2],
            ..Popup::default()
        };
        let first = popup.row_bounds(0);
        let second = popup.row_bounds(1);
        assert_eq!(first.top, 6);
        assert_eq!(first.bottom, 60);
        assert_eq!(second.top, first.bottom);
        assert_eq!(popup.hit_point(first.left - 1, first.top), None);
        assert_eq!(popup.hit_point(first.right, first.top), None);
        assert_eq!(popup.hit_point(first.left, first.top), Some(0));
        assert_eq!(popup.hit_point(first.right - 1, first.bottom - 1), Some(0));
        assert_eq!(popup.hit_point(second.left, second.top), Some(1));
        assert_eq!(popup.hit_point(second.left, second.bottom), None);
    }

    #[test]
    fn popup_aligns_its_text_with_the_address_edit_on_either_side() {
        let dpi = 144;
        let leading = px(TEXT_LEADING, dpi);
        let anchor = RECT {
            left: -1100,
            top: 100,
            right: -400,
            bottom: 130,
        };
        let work = RECT {
            left: -1400,
            top: 0,
            right: 0,
            bottom: 900,
        };
        let ltr = Placement::in_work_area(anchor, work, dpi, 8, false).unwrap();
        let rtl = Placement::in_work_area(anchor, work, dpi, 8, true).unwrap();
        assert_eq!(ltr.x + leading, anchor.left);
        assert_eq!(rtl.x + rtl.width - leading, anchor.right);
        assert!(ltr.y > anchor.bottom);
        assert_eq!(ltr.rows, 8);
    }

    #[test]
    fn placement_limits_whole_rows_and_uses_available_space_above_the_edit() {
        let anchor = RECT {
            left: 310,
            top: 200,
            right: 370,
            bottom: 222,
        };
        let work = RECT {
            left: 0,
            top: 0,
            right: 380,
            bottom: 260,
        };
        let popup = Placement::in_work_area(anchor, work, 96, 8, false).unwrap();
        assert_eq!(popup.x + popup.width, work.right);
        assert_eq!(popup.y + popup.height, anchor.top - 12);
        assert_eq!(popup.rows, 5);
    }
}
