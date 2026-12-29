//! Hover uses the native snapshot, the in-memory thumbnail cache and a
//! one-shot renderer working-set read for a live tab.
mod gpu;

use super::*;
use crate::metrics::attribution::{frame_id, preview_memory, PreviewMemory, PreviewReading};
use std::time::{Duration, Instant};

const PREVIEW_CLASS: PCWSTR = w!("AstraTabPreview");
pub(super) const HOVER_TIMER: usize = 0xA517;

pub(super) unsafe fn class() -> WNDCLASSEXW {
    WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DROPSHADOW,
        lpfnWndProc: Some(popup_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: PREVIEW_CLASS,
        ..Default::default()
    }
}

#[derive(Default)]
pub(super) struct Preview {
    id: Cell<Option<u64>>,
    popup: Cell<HWND>,
    image: RefCell<Option<Rc<Picture>>>,
    memory: RefCell<Memory>,
    hardware_submissions: Cell<u32>,
    hardware_fallbacks: Cell<u32>,
}

#[derive(Default)]
enum Memory {
    #[default]
    Waiting,
    Reading(Rc<PreviewReading>, Instant),
    Ready(PreviewMemory),
}

impl Memory {
    fn label(&self, t: &Tab) -> Option<String> {
        if !model::navigation::allowed(&t.url) {
            return None;
        }
        Some(match self {
            Self::Ready(PreviewMemory::WorkingSet(bytes)) => {
                format!("Renderer RAM · {:.1} MiB", *bytes as f64 / 1_048_576.0)
            }
            Self::Ready(PreviewMemory::Shared) => "Renderer RAM · Shared".into(),
            Self::Ready(PreviewMemory::Unavailable) => "Renderer RAM · Unavailable".into(),
            _ if t.discarded || t.loading || t.failed => "Renderer RAM · Unavailable".into(),
            _ => "Renderer RAM · Measuring…".into(),
        })
    }
}

fn tab_rect(view: &Snapshot, id: u64) -> Option<RECT> {
    view.layout.hits.iter().find_map(|&(r, action)| {
        (action == Action::Select(id)
            && in_tab_strip(
                &view.layout,
                POINT {
                    x: r.left,
                    y: r.top,
                },
            ))
        .then_some(r)
    })
}

fn tab(view: &Snapshot, id: u64) -> Option<&Tab> {
    view.window
        .tabs
        .iter()
        .find(|t| t.id == id && t.workspace == view.window.workspace)
}

impl Preview {
    pub(super) fn paint_summary(&self) -> String {
        format!(
            "Native tab preview    Direct2D hardware submissions {} · GDI fallbacks {}",
            self.hardware_submissions.get(),
            self.hardware_fallbacks.get()
        )
    }

    pub(super) unsafe fn arm(&self, owner: HWND, id: u64) {
        if SetTimer(owner, HOVER_TIMER, 450, None) != 0 {
            self.id.set(Some(id));
        }
    }

    pub(super) unsafe fn cancel(&self, owner: HWND) {
        if self.id.take().is_none() {
            return;
        }
        KillTimer(owner, HOVER_TIMER);
        let popup = self.popup.take();
        if !popup.is_null() {
            KillTimer(popup, 1);
            DestroyWindow(popup);
        }
        self.image.take();
        self.memory.take();
    }

    pub(super) unsafe fn reconcile(
        &self,
        owner: HWND,
        before: Option<&Snapshot>,
        after: &Snapshot,
    ) {
        let Some(id) = self.id.get() else { return };
        // A background audio or load event on a different tab shouldn't clear
        // the preview. A tab changing identity, location or origin must clear it.
        let bounds = |v: &Snapshot| tab_rect(v, id).map(|r| (r.left, r.top, r.right, r.bottom));
        if before.is_none_or(|v| {
            !after.settings.tab_previews
                || v.geometry != after.geometry
                || v.window.active != after.window.active
                || v.window.split != after.window.split
                || v.settings.theme != after.settings.theme
                || gpu::eligible(&v.settings, &v.window)
                    != gpu::eligible(&after.settings, &after.window)
                || bounds(v) != bounds(after)
                || tab(v, id) != tab(after, id)
        }) {
            self.cancel(owner);
        }
    }

    pub(super) unsafe fn show(&self, owner: HWND, state: &Host, view: &Snapshot) {
        KillTimer(owner, HOVER_TIMER);
        let Some(id) = self.id.get() else { return };
        if !self.popup.get().is_null() {
            return;
        }
        let mut pointer = POINT::default();
        if !view.settings.tab_previews
            || state.private
            || view.geometry.3
            || state.press.get().is_some()
            || state.hover.get() != Some(Action::Select(id))
            || GetActiveWindow() != owner
            || GetCursorPos(&mut pointer) == 0
            || WindowFromPoint(pointer) != owner
        {
            self.cancel(owner);
            return;
        }
        let mut client = pointer;
        if ScreenToClient(owner, &mut client) == 0
            || view.layout.hit(client.x, client.y) != Some(Action::Select(id))
            || !in_tab_strip(&view.layout, client)
        {
            self.cancel(owner);
            return;
        }
        self.present(owner, state, view, id);
    }

    // An explicit menu action is usable without a hover-capable pointer.
    // It can read a cached thumbnail, but it must never wake the hidden page.
    pub(super) unsafe fn request(&self, owner: HWND, state: &Host, view: &Snapshot, id: u64) {
        self.cancel(owner);
        if !view.settings.tab_previews
            || state.private
            || view.geometry.3
            || IsIconic(owner) != 0
            || view.window.active == id
            || view.window.split == Some(id)
        {
            return;
        }
        self.id.set(Some(id));
        self.present(owner, state, view, id);
    }

    // Reuse the shell tick for late results. Window messages and pointer
    // motion work from the existing card and never query WebView2.
    pub(super) unsafe fn refresh<'a>(
        &self,
        owner: HWND,
        state: &Host,
        env: Option<&ICoreWebView2Environment>,
        core: impl FnOnce(u64) -> Option<&'a ICoreWebView2>,
    ) {
        let Some(id) = self.id.get() else {
            return;
        };
        let popup = self.popup.get();
        let Some(image) = self.image.borrow().clone() else {
            return;
        };
        if popup.is_null() || state.private {
            return;
        }
        let view = state.view.borrow().clone();
        let Some(view) = view.filter(|v| v.settings.tab_previews) else {
            return;
        };
        let Some(t) = tab(&view, id) else { return };
        let previous = self.memory.take();
        let (memory, changed) = match previous {
            Memory::Waiting => {
                let request = env
                    .filter(|_| !t.discarded && !t.loading && !t.failed)
                    .filter(|_| model::navigation::allowed(&t.url))
                    .and_then(|env| preview_memory(env, frame_id(core(id)?)?));
                match request {
                    Some(reading) => (Memory::Reading(reading, Instant::now()), false),
                    None => (Memory::Ready(PreviewMemory::Unavailable), true),
                }
            }
            Memory::Reading(reading, at) => match reading.take() {
                Some(value) => (Memory::Ready(value), true),
                None if at.elapsed() > Duration::from_secs(4) => {
                    (Memory::Ready(PreviewMemory::Unavailable), true)
                }
                None => (Memory::Reading(reading, at), false),
            },
            ready => (ready, false),
        };
        // COM can re-enter the frame procedure and close the card.
        if self.popup.get() != popup || self.id.get() != Some(id) {
            return;
        }
        self.memory.replace(memory);
        let recent = ui::previews::recent(id);
        if changed || (image.thumbnail.is_none() && recent) {
            drop(image);
            self.present(owner, state, &view, id);
            return;
        }
        if let Some((_, bounds)) = image.thumbnail {
            // The cache briefly may be busy when the popup first paints.
            // Retry only the image area while the decoded capture is fresh.
            if !image.thumbnail_drawn.get() && recent {
                InvalidateRect(popup, &bounds, 0);
            }
        }
    }

    unsafe fn present(&self, owner: HWND, state: &Host, view: &Snapshot, id: u64) {
        let Some(mut anchor) = tab_rect(view, id) else {
            self.cancel(owner);
            return;
        };
        MapWindowPoints(owner, null_mut(), (&mut anchor as *mut RECT).cast(), 2);
        let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
        let (Some(info), Some(t)) = (monitor_info(monitor), tab(view, id)) else {
            self.cancel(owner);
            return;
        };
        let mut dpi = view.geometry.2;
        let mut dy = 0;
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
        let dpi = dpi.clamp(96, 768);
        let memory = self.memory.borrow().label(t);
        let Some(image) = Picture::build(owner, state, view, t, dpi, memory.clone()) else {
            self.cancel(owner);
            return;
        };
        let width = image.width + 2;
        let height = image.height + 2;
        let Some(point) = placement(
            info.rcWork,
            anchor,
            view.settings.vertical,
            width,
            height,
            pixels(5, dpi),
        ) else {
            self.cancel(owner);
            return;
        };
        let mut name = format!("{}\n{}", page_title(t), fullscreen_origin(Some(t)));
        if let Some(status) = ui::TabDormancy::of(t) {
            name.push('\n');
            name.push_str(status.description());
        }
        if let Some(memory) = memory {
            name.push('\n');
            name.push_str(&memory);
        }
        let name = wide(&name);
        let existing = self.popup.get();
        if !existing.is_null() {
            if self.id.get() == Some(id) {
                self.image.replace(Some(Rc::new(image)));
                SetWindowTextW(existing, name.as_ptr());
                SetWindowPos(
                    existing,
                    null_mut(),
                    point.x,
                    point.y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                InvalidateRect(existing, null(), 0);
            }
            return;
        }
        let popup = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            PREVIEW_CLASS,
            name.as_ptr(),
            WS_POPUP | WS_BORDER,
            point.x,
            point.y,
            width,
            height,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if popup.is_null() || self.id.get() != Some(id) {
            if !popup.is_null() {
                DestroyWindow(popup);
            }
            self.cancel(owner);
            return;
        }
        self.image.replace(Some(Rc::new(image)));
        self.popup.set(popup);
        if SetTimer(popup, 1, 6000, None) == 0 {
            self.cancel(owner);
            return;
        }
        motion::apply_popup_preference(popup);
        ShowWindow(popup, SW_SHOWNOACTIVATE);
        UpdateWindow(popup);
    }
}

fn placement(
    work: RECT,
    tab: RECT,
    vertical: bool,
    width: i32,
    height: i32,
    gap: i32,
) -> Option<POINT> {
    if width > work.right - work.left || height > work.bottom - work.top {
        return None;
    }
    let x = if !vertical {
        tab.left
    } else if tab.right + gap + width <= work.right {
        tab.right + gap
    } else {
        tab.left - gap - width
    };
    let y = if vertical {
        tab.top
    } else if tab.bottom + gap + height <= work.bottom {
        tab.bottom + gap
    } else {
        tab.top - gap - height
    };
    Some(POINT {
        x: x.clamp(work.left, work.right - width),
        y: y.clamp(work.top, work.bottom - height),
    })
}

struct Label {
    text: String,
    bounds: RECT,
    size: i32,
    weight: i32,
    is_origin: bool,
}

struct Picture {
    labels: Vec<Label>,
    thumbnail: Option<(u64, RECT)>,
    thumbnail_drawn: Cell<bool>,
    width: i32,
    height: i32,
    ink: u32,
    paper: u32,
    gpu: Option<gpu::Painter>,
}

impl Picture {
    unsafe fn build(
        owner: HWND,
        state: &Host,
        view: &Snapshot,
        t: &Tab,
        dpi: u32,
        memory: Option<String>,
    ) -> Option<Self> {
        if state.private {
            return None;
        }
        let title = page_title(t);
        let origin = fullscreen_origin(Some(t));
        let d = |n| pixels(n, dpi);
        let width = d(304);
        let lines = if t.url.is_empty() {
            Vec::new()
        } else {
            let dc = GetDC(owner);
            if dc.is_null() {
                return None;
            }
            let lines = origin_lines(dc, &origin, d(12), width - d(12) * 2);
            ReleaseDC(owner, dc);
            lines
        };
        let thumbnail = can_draw_thumbnail(&view.window, t) && ui::previews::request(t.id);
        let show_title = !title.is_empty() && (lines.is_empty() || title != origin);
        // ui::address_colors already substitutes the user's system colors
        // in high contrast. Use the full foreground for both labels.
        let mut picture = Self::layout(
            dpi,
            show_title.then_some(title),
            lines,
            ui::TabDormancy::of(t).map(|status| status.description()),
            memory,
            thumbnail.then_some(t.id),
            state.colors.get(),
        );
        if gpu::eligible(&view.settings, &view.window) && !ui::high_contrast() {
            picture.gpu = Some(gpu::Painter::default());
        }
        Some(picture)
    }

    fn layout(
        dpi: u32,
        title: Option<String>,
        lines: Vec<String>,
        status: Option<&str>,
        memory: Option<String>,
        thumbnail: Option<u64>,
        (ink, paper): (u32, u32),
    ) -> Self {
        let d = |n| pixels(n, dpi);
        let width = d(304);
        let mut labels = Vec::with_capacity(lines.len() + 3);
        let mut row = RECT {
            left: d(12),
            top: d(9),
            right: width - d(12),
            bottom: d(9),
        };
        let mut add_label = |text, height, size, weight, is_origin| {
            row.top = row.bottom;
            row.bottom += height;
            labels.push(Label {
                text,
                bounds: row,
                size,
                weight,
                is_origin,
            });
        };
        if let Some(title) = title {
            add_label(title, d(31) - d(9), d(14), 600, false);
        }
        for line in lines {
            add_label(line, d(18), d(12), 400, true);
        }
        if let Some(status) = status {
            add_label(status.into(), d(19), d(12), 600, false);
        }
        if let Some(memory) = memory {
            add_label(memory, d(19), d(12), 400, false);
        }
        let text_height = row.bottom + d(9);
        let thumbnail = thumbnail.map(|id| {
            (
                id,
                RECT {
                    left: row.left,
                    top: text_height,
                    right: row.right,
                    bottom: text_height + d(158),
                },
            )
        });
        Self {
            labels,
            thumbnail,
            thumbnail_drawn: Cell::new(false),
            width,
            height: thumbnail.map_or(text_height, |(_, r)| r.bottom + d(12)),
            ink,
            paper,
            gpu: None,
        }
    }

    fn bounds(&self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.width,
            bottom: self.height,
        }
    }

    unsafe fn paint(&self, dc: HDC, dirty: RECT) -> Option<bool> {
        // Paint directly to the popup's redirected window surface. Use the
        // paint clip to skip work for labels and thumbnails outside it.
        let saved = SaveDC(dc);
        if saved == 0 {
            return None;
        }
        if IntersectClipRect(dc, dirty.left, dirty.top, dirty.right, dirty.bottom) <= NULLREGION {
            RestoreDC(dc, saved);
            return None;
        }
        SetDCBrushColor(dc, self.paper);
        FillRect(dc, &dirty, GetStockObject(DC_BRUSH));
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, self.ink);
        for label in &self.labels {
            if RectVisible(dc, &label.bounds) != 0 {
                draw_line(dc, &label.text, label.bounds, label.size, label.weight);
            }
        }
        let drawn = self
            .thumbnail
            .filter(|(_, r)| RectVisible(dc, r) != 0)
            .map(|(id, r)| ui::previews::draw(dc, id, r));
        RestoreDC(dc, saved);
        drawn
    }
}

fn can_draw_thumbnail(window: &Window, tab: &Tab) -> bool {
    tab.id != window.active
        && Some(tab.id) != window.split
        && !tab.loading
        && !tab.failed
        && model::navigation::allowed(&tab.url)
}

unsafe fn font(height: i32, weight: i32) -> HFONT {
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.into(),
        0,
        0,
        ANTIALIASED_QUALITY.into(),
        DEFAULT_PITCH.into(),
        w!("Segoe UI"),
    )
}

// Never hide the rightmost domain labels or port behind a title ellipsis.
unsafe fn origin_lines(dc: HDC, origin: &str, height: i32, width: i32) -> Vec<String> {
    let font = font(height, 400);
    let old = SelectObject(dc, font);
    let text: Vec<_> = origin.encode_utf16().collect();
    let mut rest = &text[..];
    let mut lines = Vec::new();
    while !rest.is_empty() {
        let mut fits = 0;
        let mut ext = SIZE::default();
        GetTextExtentExPointW(
            dc,
            rest.as_ptr(),
            rest.len() as i32,
            width - 2,
            &mut fits,
            null_mut(),
            &mut ext,
        );
        if fits <= 0 {
            lines = vec!["Origin unavailable".into()];
            break;
        }
        let (part, tail) = rest.split_at((fits as usize).min(rest.len()));
        lines.push(String::from_utf16_lossy(part));
        rest = tail;
    }
    if !font.is_null() {
        SelectObject(dc, old);
        DeleteObject(font);
    }
    lines
}

unsafe fn draw_line(dc: HDC, text: &str, mut row: RECT, height: i32, weight: i32) {
    let font = font(height, weight);
    let old = SelectObject(dc, font);
    let line = wide(text);
    DrawTextW(
        dc,
        line.as_ptr(),
        -1,
        &mut row,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    if !font.is_null() {
        SelectObject(dc, old);
        DeleteObject(font);
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let owner = GetWindow(hwnd, GW_OWNER);
    let Some(state) = host(owner) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_NCHITTEST => return HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => return 1,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            motion::apply_popup_preference(hwnd);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_PRINTCLIENT if wp != 0 => {
            if let Some(image) = state.preview.image.borrow().clone() {
                let _ = image.paint(wp as HDC, image.bounds());
            }
            return 0;
        }
        WM_PAINT => {
            let image = state.preview.image.borrow().clone();
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut repaint = false;
            if let Some(image) = image {
                let dirty = ps.rcPaint;
                if !dc.is_null() && dirty.left < dirty.right && dirty.top < dirty.bottom {
                    let hardware = image.gpu.as_ref().filter(|_| !ui::high_contrast());
                    let drawn = match hardware.map(|painter| painter.paint(hwnd, &image)) {
                        Some(gpu::PaintResult::Submitted(thumbnail)) => {
                            let count = &state.preview.hardware_submissions;
                            count.set(count.get().saturating_add(1));
                            Some(thumbnail)
                        }
                        Some(gpu::PaintResult::Fallback { repaint: full }) => {
                            repaint = full;
                            let count = &state.preview.hardware_fallbacks;
                            count.set(count.get().saturating_add(1));
                            image.paint(dc, dirty)
                        }
                        Some(gpu::PaintResult::Gdi) | None => image.paint(dc, dirty),
                    };
                    if let Some(drawn) = drawn {
                        image.thumbnail_drawn.set(drawn);
                    }
                }
            }
            EndPaint(hwnd, &ps);
            if repaint && state.preview.popup.get() == hwnd {
                // A lost window surface can invalidate more than rcPaint.
                InvalidateRect(hwnd, null(), 0);
            }
        }
        WM_TIMER | WM_CLOSE if state.preview.popup.get() == hwnd => state.preview.cancel(owner),
        WM_NCDESTROY if state.preview.popup.get() == hwnd => {
            // An owner or the system can tear down an owned popup first.
            // Forget the raw handle before Windows can recycle it.
            state.preview.popup.set(null_mut());
            state.preview.cancel(owner);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laid_out_preview_preserves_text_and_thumbnail_dimensions() {
        for dpi in [96, 120, 144, 192, 768] {
            let d = |dip| pixels(dip, dpi);
            let make = |thumbnail| {
                Picture::layout(
                    dpi,
                    Some("Second tab".into()),
                    vec!["https://example.org".into(), ":8080".into()],
                    Some("Sleeping"),
                    Some("Renderer RAM · Shared".into()),
                    thumbnail,
                    (0, 0),
                )
            };
            let text_height = d(31) + 2 * d(18) + 2 * d(19) + d(9);
            let text_only = make(None);
            assert_eq!((text_only.width, text_only.height), (d(304), text_height));
            assert!(text_only.thumbnail.is_none());
            assert_eq!(text_only.labels.len(), 5);
            assert!(text_only.labels[1..3].iter().all(|label| label.is_origin));
            assert!(!text_only.labels[0].is_origin && !text_only.labels[3].is_origin);
            assert_eq!(text_only.labels[0].bounds.top, d(9));
            assert_eq!(text_only.labels[4].bounds.bottom, text_height - d(9));

            let origin_only = Picture::layout(
                dpi,
                None,
                vec!["https://example.org".into()],
                None,
                None,
                None,
                (0, 0),
            );
            assert_eq!(origin_only.height, 2 * d(9) + d(18));
            assert_eq!(origin_only.labels.len(), 1);

            let picture = make(Some(42));
            let (id, bounds) = picture.thumbnail.unwrap();
            assert_eq!(id, 42);
            assert_eq!((bounds.left, bounds.right), (d(12), d(304) - d(12)));
            assert_eq!(
                (bounds.top, bounds.bottom),
                (text_height, text_height + d(158))
            );
            assert_eq!(picture.height, text_height + d(158) + d(12));
        }
    }

    #[test]
    fn only_inactive_web_tabs_can_use_a_thumbnail_even_when_asleep() {
        let w = Window {
            active: 1,
            split: Some(2),
            ..Default::default()
        };
        let mut t = Tab {
            id: 3,
            url: "https://example.org/".into(),
            sleeping: true,
            ..Default::default()
        };
        assert!(can_draw_thumbnail(&w, &t));
        for id in [1, 2] {
            t.id = id;
            assert!(!can_draw_thumbnail(&w, &t));
        }
        t.id = 3;
        t.failed = true;
        assert!(!can_draw_thumbnail(&w, &t));
        t.failed = false;
        t.loading = true;
        assert!(!can_draw_thumbnail(&w, &t));
        t.loading = false;
        t.url.clear();
        assert!(!can_draw_thumbnail(&w, &t));
    }

    #[test]
    fn preview_fits_on_a_second_monitor_above_or_beside_the_tab() {
        let work = RECT {
            left: -1920,
            top: -120,
            right: 0,
            bottom: 920,
        };
        let tab = RECT {
            left: -150,
            top: 862,
            right: -4,
            bottom: 896,
        };
        let above = placement(work, tab, false, 306, 226, 5).unwrap();
        assert_eq!((above.x, above.y), (-306, 631));
        let beside = placement(work, tab, true, 306, 226, 5).unwrap();
        assert_eq!((beside.x, beside.y), (-461, 694));
        assert!(placement(work, tab, false, 2000, 100, 5).is_none());
    }
}
