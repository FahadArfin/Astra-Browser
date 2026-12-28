use crate::frame::{motion, popup_address_colors};
use std::{
    cell::RefCell,
    mem::{size_of, size_of_val},
    ptr::null_mut,
    rc::{Rc, Weak},
    sync::OnceLock,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{
                IsWinEventHookInstalled, NotifyWinEvent, HCF_HIGHCONTRASTON, HIGHCONTRASTW,
            },
            Controls::WM_MOUSELEAVE,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
            WindowsAndMessaging::*,
        },
    },
};

const ROW_HEIGHT: i32 = 48;
const INSET: i32 = 5;
const MAX_ROWS: usize = 8;

mod accessibility;

pub struct Suggestions {
    // The window procedure holds a pointer to this allocation until WM_NCDESTROY.
    popup: Rc<RefCell<Popup>>,
}

impl Default for Suggestions {
    fn default() -> Self {
        Self {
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
    pub fn set_theme(&mut self, settings: &model::Settings) {
        let (ink, surface) = ui::address_colors(settings);
        self.popup.borrow_mut().palette = Palette::new(ink, surface);
        self.invalidate();
    }

    pub fn show(&mut self, hwnd: HWND, edit: HWND, wid: u64, mut items: Vec<(String, String)>) {
        if items.is_empty() {
            self.hide();
            return;
        }

        let Some(placement) = Placement::for_edit(edit, items.len().min(MAX_ROWS)) else {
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
        let changed = {
            let mut popup = self.popup.borrow_mut();
            let changed = popup.edit != edit || popup.items != items;
            if changed {
                popup.clear();
                popup.items = items;
                popup.wid = wid;
                popup.edit = edit;
            }
            popup.dpi = placement.dpi;
            popup.width = placement.width;
            changed
        };
        unsafe {
            let was_visible = IsWindowVisible(window) != 0;
            if !was_visible {
                motion::apply_popup_preference(window);
            }
            if SetWindowPos(
                window,
                HWND_TOP,
                placement.x,
                placement.y,
                placement.width,
                placement.height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            ) == 0
            {
                self.hide();
                return;
            }
            if !was_visible {
                notify(window, EVENT_OBJECT_SHOW, 0);
            } else if changed {
                notify(window, EVENT_OBJECT_REORDER, 0);
            }
        }
        self.invalidate();
    }

    pub fn hide(&mut self) {
        hide(&self.popup);
    }

    pub fn is_visible(&self) -> bool {
        !self.popup.borrow().items.is_empty()
    }

    pub fn step(&mut self, forward: bool) {
        let row = {
            let popup = self.popup.borrow();
            let count = popup.items.len();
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
        let (_, url) = popup.items.get(popup.selected?)?;
        Some(url.clone())
    }

    fn invalidate(&self) {
        let window = self.popup.borrow().window;
        if !window.is_null() {
            unsafe { InvalidateRect(window, std::ptr::null(), 0) };
        }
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

            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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
            );
            if !window.is_null() {
                let corners = DWMWCP_ROUNDSMALL;
                DwmSetWindowAttribute(
                    window,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    std::ptr::from_ref(&corners).cast(),
                    size_of_val(&corners) as u32,
                );
            }
            window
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
    items: Vec<(String, String)>,
    selected: Option<usize>,
    hovered: Option<usize>,
    pressed: Option<usize>,
    dpi: u32,
    width: i32,
    palette: Palette,
}

impl Popup {
    fn clear(&mut self) {
        self.items.clear();
        self.wid = 0;
        self.edit = null_mut();
        self.selected = None;
        self.hovered = None;
        self.pressed = None;
    }

    fn hit(&self, position: LPARAM) -> Option<usize> {
        let x = position as i16 as i32;
        let y = (position >> 16) as i16 as i32;
        self.hit_point(x, y)
    }

    fn hit_point(&self, x: i32, y: i32) -> Option<usize> {
        let inset = px(INSET, self.dpi);
        if self.items.is_empty() || x < inset || x >= self.width - inset || y < inset {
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
        let previous = popup.selected.replace(row);
        let hovered = popup.hovered.take();
        let changed = previous != Some(row);
        if changed {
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
    let (window, had_items) = {
        let mut popup = data.borrow_mut();
        let had_items = !popup.items.is_empty();
        popup.clear();
        (popup.window, had_items)
    };
    if !window.is_null() {
        unsafe { ShowWindow(window, SW_HIDE) };
        if had_items {
            notify(window, EVENT_OBJECT_HIDE, 0);
        }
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
        let Some((_, url)) = popup.items.get(row) else {
            return false;
        };
        (popup.wid, url.clone())
    };
    hide(data);
    crate::queue(crate::Msg::Go(wid, url));
    true
}

struct Placement {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    dpi: u32,
    rows: usize,
}

impl Placement {
    fn for_edit(edit: HWND, rows: usize) -> Option<Self> {
        let mut anchor = RECT::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let dpi = unsafe {
            if GetWindowRect(edit, &mut anchor) == 0
                || anchor.right <= anchor.left
                || GetMonitorInfoW(
                    MonitorFromWindow(edit, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                ) == 0
            {
                return None;
            }
            GetDpiForWindow(edit).max(96)
        };
        let work = monitor.rcWork;
        let width = (anchor.right - anchor.left)
            .clamp(px(230, dpi), px(800, dpi))
            .min(work.right - work.left);
        let gap = px(11, dpi);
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
        Some(Self {
            x: anchor.left.clamp(work.left, work.right - width),
            y: if use_above { above - height } else { below },
            width,
            height,
            dpi,
            rows,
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
        WM_ERASEBKGND => 1,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            let owner = data.borrow().owner;
            if let Some((ink, surface)) = popup_address_colors(owner) {
                data.borrow_mut().palette = Palette::new(ink, surface);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            motion::apply_popup_preference(hwnd);
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_PRINTCLIENT if wparam != 0 => {
            let mut bounds = RECT::default();
            if GetClientRect(hwnd, &mut bounds) != 0 {
                draw(wparam as HDC, bounds, &data.borrow());
            }
            0
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_null() {
                let mut bounds = RECT::default();
                GetClientRect(hwnd, &mut bounds);
                draw(dc, bounds, &data.borrow());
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
            popup.pressed = popup.hit(lparam);
            0
        }
        WM_LBUTTONUP => {
            let row = {
                let mut popup = data.borrow_mut();
                popup
                    .pressed
                    .take()
                    .filter(|&row| popup.hit(lparam) == Some(row))
            };
            if let Some(row) = row {
                activate(data, row);
            }
            0
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            {
                let mut popup = data.borrow_mut();
                popup.window = null_mut();
                popup.owner = null_mut();
                popup.clear();
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

struct Palette {
    ink: COLORREF,
    surface: COLORREF,
    secondary: COLORREF,
    border: COLORREF,
    hover: COLORREF,
    selection: COLORREF,
    selection_ink: COLORREF,
}

impl Default for Palette {
    fn default() -> Self {
        Self::new(0x36241b, 0xffffff)
    }
}

impl Palette {
    fn new(ink: COLORREF, surface: COLORREF) -> Self {
        unsafe {
            let mut contrast = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            if SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                std::ptr::from_mut(&mut contrast).cast(),
                0,
            ) != 0
                && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
            {
                return Self {
                    ink: GetSysColor(COLOR_WINDOWTEXT),
                    surface: GetSysColor(COLOR_WINDOW),
                    secondary: GetSysColor(COLOR_WINDOWTEXT),
                    border: GetSysColor(COLOR_WINDOWTEXT),
                    hover: GetSysColor(COLOR_HIGHLIGHT),
                    selection: GetSysColor(COLOR_HIGHLIGHT),
                    selection_ink: GetSysColor(COLOR_HIGHLIGHTTEXT),
                };
            }
        }
        Self {
            ink,
            surface,
            secondary: mix(ink, surface, 25),
            border: mix(ink, surface, 76),
            hover: mix(ink, surface, 93),
            selection: mix(ink, surface, 84),
            selection_ink: ink,
        }
    }
}

unsafe fn draw(dc: HDC, mut bounds: RECT, popup: &Popup) {
    let colors = &popup.palette;
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, colors.border);
    FillRect(dc, &bounds, brush);
    bounds.left += 1;
    bounds.top += 1;
    bounds.right -= 1;
    bounds.bottom -= 1;
    SetDCBrushColor(dc, colors.surface);
    FillRect(dc, &bounds, brush);

    let d = |value| px(value, popup.dpi);
    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let old_brush = SelectObject(dc, brush);
    let title_font = font(d(14), FW_SEMIBOLD);
    let detail_font = font(d(12), FW_NORMAL);
    let fallback = GetStockObject(DEFAULT_GUI_FONT);
    let title = if title_font.is_null() {
        fallback
    } else {
        title_font
    };
    let detail = if detail_font.is_null() {
        fallback
    } else {
        detail_font
    };
    let old_font = SelectObject(dc, title);
    SetBkMode(dc, TRANSPARENT as i32);
    let mut utf16 = [0; 4096];
    for (row, (label, url)) in popup.items.iter().enumerate() {
        let row_bounds = popup.row_bounds(row);
        if RectVisible(dc, &row_bounds) == 0 {
            continue;
        }
        let top = row_bounds.top;
        let selected = popup.selected == Some(row);
        let hovered = popup.hovered == Some(row);
        if selected || hovered {
            SetDCBrushColor(
                dc,
                if selected {
                    colors.selection
                } else {
                    colors.hover
                },
            );
            RoundRect(
                dc,
                row_bounds.left,
                top,
                row_bounds.right,
                row_bounds.bottom,
                d(11),
                d(11),
            );
        }
        let active = selected || hovered;
        SelectObject(dc, title);
        SetTextColor(
            dc,
            if active {
                colors.selection_ink
            } else {
                colors.ink
            },
        );
        draw_line(
            dc,
            label,
            &mut utf16,
            d(15),
            top + d(5),
            popup.width - d(15),
            top + d(25),
        );
        SelectObject(dc, detail);
        SetTextColor(
            dc,
            if active {
                colors.selection_ink
            } else {
                colors.secondary
            },
        );
        draw_line(
            dc,
            row_detail(label, url),
            &mut utf16,
            d(15),
            top + d(25),
            popup.width - d(15),
            top + d(43),
        );
    }
    SelectObject(dc, old_font);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    if !title_font.is_null() {
        DeleteObject(title_font);
    }
    if !detail_font.is_null() {
        DeleteObject(detail_font);
    }
}

fn row_detail<'a>(label: &str, url: &'a str) -> &'a str {
    if label.starts_with("Search ") || label.starts_with("Recent search · ") {
        if let Some((_, address)) = url.split_once("://") {
            return address.split(['/', '?', '#']).next().unwrap_or(address);
        }
    }
    url
}

unsafe fn draw_line(
    dc: HDC,
    value: &str,
    text: &mut [u16],
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) {
    let mut len = 0;
    for (unit, slot) in value.encode_utf16().zip(text.iter_mut()) {
        *slot = unit;
        len += 1;
    }
    if len != 0 && (0xd800..=0xdbff).contains(&text[len - 1]) {
        len -= 1;
    }
    let mut line = RECT {
        left,
        top,
        right,
        bottom,
    };
    DrawTextW(
        dc,
        text.as_ptr(),
        len as i32,
        &mut line,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

unsafe fn font(height: i32, weight: FONT_WEIGHT) -> HFONT {
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_NATURAL_QUALITY,
        DEFAULT_PITCH as u32,
        w!("Segoe UI"),
    )
}

fn px(value: i32, dpi: u32) -> i32 {
    (value * dpi.max(96) as i32 + 48) / 96
}

fn mix(ink: COLORREF, surface: COLORREF, percent: u32) -> COLORREF {
    let channel = |shift: u32| {
        let from = (ink >> shift) & 255;
        let to = (surface >> shift) & 255;
        ((from * (100 - percent) + to * percent) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

#[cfg(test)]
mod tests {
    use super::{row_detail, Popup};

    #[test]
    fn row_damage_matches_pointer_hit_bounds_at_scaled_dpi() {
        let popup = Popup {
            dpi: 144,
            width: 400,
            items: vec![(String::new(), String::new()); 2],
            ..Popup::default()
        };
        let first = popup.row_bounds(0);
        let second = popup.row_bounds(1);
        assert_eq!(first.top, 8);
        assert_eq!(first.bottom, 80);
        assert_eq!(second.top, first.bottom);
        assert_eq!(popup.hit_point(first.left - 1, first.top), None);
        assert_eq!(popup.hit_point(first.right, first.top), None);
        assert_eq!(popup.hit_point(first.left, first.top), Some(0));
        assert_eq!(popup.hit_point(first.right - 1, first.bottom - 1), Some(0));
        assert_eq!(popup.hit_point(second.left, second.top), Some(1));
        assert_eq!(popup.hit_point(second.left, second.bottom), None);
    }

    #[test]
    fn search_rows_show_the_provider_and_other_rows_show_the_address() {
        let url = "https://www.bing.com/search?q=history+query";
        assert_eq!(
            row_detail("Search Bing · history query", url),
            "www.bing.com"
        );
        assert_eq!(
            row_detail("Recent search · history query", url),
            "www.bing.com"
        );
        assert_eq!(row_detail("Bookmark · Search page", url), url);
    }
}
