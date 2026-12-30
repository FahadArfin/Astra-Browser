//! In-memory, noninteractive placeholder for a discarded tab's first reload.
use super::*;
use std::time::Duration;

const CLASS: PCWSTR = w!("AstraRestoringTab");
const TIMEOUT: Duration = Duration::from_millis(1500);

struct Scene {
    child: HWND,
    id: u64,
    url: Rc<String>,
    workspace: Box<str>,
    expires: Instant,
    visible: Rc<Cell<bool>>,
    first_source: Cell<bool>,
    bounds: Cell<RECT>,
}

impl Scene {
    fn valid(&self) -> bool {
        self.visible.get() && Instant::now() < self.expires
    }
}

#[derive(Default)]
pub(super) struct RestorePreview(RefCell<Option<Rc<Scene>>>);

pub(super) unsafe fn class() -> WNDCLASSEXW {
    WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: CLASS,
        ..Default::default()
    }
}

impl RestorePreview {
    fn scene(&self) -> Option<Rc<Scene>> {
        self.0.borrow().clone()
    }

    pub(super) fn showing(&self, id: u64) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|scene| scene.id == id && scene.valid())
    }

    pub(super) fn keeps_first_source(&self, id: u64, url: &str, new_document: bool) -> bool {
        self.0.borrow().as_ref().is_some_and(|scene| {
            scene.id == id
                && scene.valid()
                && scene.url.as_str() == url
                && new_document
                && !scene.first_source.replace(true)
        })
    }

    pub(super) fn clear(&self, id: Option<u64>) -> bool {
        let scene = self
            .0
            .borrow_mut()
            .take_if(|scene| id.is_none_or(|id| scene.id == id));
        let Some(scene) = scene else {
            return false;
        };
        scene.visible.set(false);
        ui::previews::clear(scene.id);
        unsafe { DestroyWindow(scene.child) };
        true
    }

    pub(super) fn retire_if_missing(&self) -> bool {
        self.scene().is_some_and(|scene| {
            !ui::previews::restore_available(scene.id, scene.url.as_str())
                && self.clear(Some(scene.id))
        })
    }

    pub(super) fn update(
        &self,
        owner: HWND,
        window: &Window,
        bounds: RECT,
        permitted: bool,
        start: bool,
    ) {
        let active = window.active_tab().filter(|tab| !tab.failed);
        let permitted = permitted && bounds.right > bounds.left && bounds.bottom > bounds.top;
        if let Some(scene) = self.scene() {
            if permitted
                && scene.valid()
                && scene.workspace.as_ref() == window.workspace
                && active.is_some_and(|tab| tab.id == scene.id && scene.url.as_str() == tab.url)
                && ui::previews::restore_available(scene.id, scene.url.as_str())
            {
                if !same_rect(scene.bounds.get(), bounds) {
                    scene.bounds.set(bounds);
                    if unsafe { place(scene.child, bounds) } {
                        return;
                    }
                } else {
                    return;
                }
            }
            self.clear(None);
        }
        if let Some(tab) = active.filter(|tab| {
            permitted && start && tab.discarded && ui::previews::restore_available(tab.id, &tab.url)
        }) {
            unsafe { self.start(owner, tab, bounds) };
        }
    }

    unsafe fn start(&self, owner: HWND, tab: &Tab, bounds: RECT) {
        let child = CreateWindowExW(
            WS_EX_NOACTIVATE,
            CLASS,
            w!("Cached preview. Restoring tab."),
            WS_CHILD | WS_DISABLED,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if child.is_null() {
            return;
        }
        if SetTimer(child, 1, TIMEOUT.as_millis() as u32, None) == 0 {
            DestroyWindow(child);
            return;
        }
        self.0.replace(Some(Rc::new(Scene {
            child,
            id: tab.id,
            url: Rc::new(tab.url.clone()),
            workspace: tab.workspace.as_str().into(),
            expires: Instant::now() + TIMEOUT,
            visible: Rc::new(Cell::new(true)),
            first_source: Cell::new(false),
            bounds: Cell::new(bounds),
        })));
        if place(child, bounds) {
            UpdateWindow(child);
        } else {
            self.clear(None);
        }
    }

    pub(super) fn watch(&self, window: u64, id: u64, view: &engine::View) -> bool {
        let Some(scene) = self.scene().filter(|scene| scene.id == id && scene.valid()) else {
            return false;
        };
        if view
            .watch_restored_navigation(
                Rc::downgrade(&scene.url),
                Rc::downgrade(&scene.visible),
                move || queue(Msg::RestorePreview(window)),
            )
            .is_err()
        {
            self.clear(Some(id));
            return false;
        }
        true
    }
}

unsafe fn place(hwnd: HWND, bounds: RECT) -> bool {
    SetWindowPos(
        hwnd,
        HWND_TOP,
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    ) != 0
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let owner = GetParent(hwnd);
    match msg {
        WM_NCHITTEST => return HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => return MA_NOACTIVATEANDEAT as LRESULT,
        WM_ERASEBKGND => return 1,
        WM_TIMER if wp == 1 => {
            if let Some(state) = host(owner) {
                let window = state.view.borrow().as_ref().map(|view| view.window.id);
                if let Some(scene) = state
                    .restore_preview
                    .scene()
                    .filter(|scene| scene.child == hwnd)
                {
                    state.restore_preview.clear(Some(scene.id));
                    if let Some(window) = window {
                        queue(Msg::RestorePreview(window));
                    }
                }
            }
            return 0;
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_null() {
                let mut client = RECT::default();
                GetClientRect(hwnd, &mut client);
                let theme = ui::theme::Theme::for_window(owner);
                SetDCBrushColor(dc, theme.surface);
                FillRect(dc, &client, GetStockObject(DC_BRUSH).cast());
                if let Some(scene) = host(owner)
                    .filter(|state| !state.private)
                    .and_then(|state| {
                        let view = state.view.borrow();
                        let view = view.as_ref()?;
                        state.restore_preview.scene().filter(|scene| {
                            view.settings.tab_previews
                                && !view.geometry.3
                                && scene.workspace.as_ref() == view.window.workspace
                                && view.window.active_tab().is_some_and(|tab| {
                                    tab.id == scene.id
                                        && tab.url == scene.url.as_str()
                                        && !tab.failed
                                })
                        })
                    })
                    .filter(|scene| scene.child == hwnd && scene.valid())
                {
                    let dpi = GetDpiForWindow(hwnd);
                    let mut label = RECT {
                        bottom: pixels(40, dpi).min(client.bottom),
                        ..client
                    };
                    let image = RECT {
                        top: label.bottom,
                        ..client
                    };
                    if ui::previews::draw_restore(dc, scene.id, scene.url.as_str(), image) {
                        SetTextColor(dc, theme.text);
                        SetBkMode(dc, TRANSPARENT as i32);
                        let font = GetStockObject(DEFAULT_GUI_FONT);
                        let old = SelectObject(dc, font);
                        DrawTextW(
                            dc,
                            w!("Cached preview · Restoring tab…"),
                            -1,
                            &mut label,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                        );
                        SelectObject(dc, old);
                    }
                }
            }
            EndPaint(hwnd, &paint);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
