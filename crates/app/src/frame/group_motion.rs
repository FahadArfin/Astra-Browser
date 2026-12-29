use super::{motion, InvalidateRect, KillTimer, Rc, RefCell, SetTimer, Snapshot, HWND, RECT};
use model::Window;
use std::time::Instant;

pub(super) const TIMER: usize = 0xa52c;
const SECONDS: f32 = 0.2;

struct Slide {
    old: Rc<ui::Layout>,
    window: Rc<Window>,
    gid: u64,
    closing: bool,
    start: Instant,
    from: f32,
}
impl Slide {
    fn progress(&self) -> f32 {
        let t = (self.start.elapsed().as_secs_f32() / SECONDS).min(1.0);
        self.from + (1.0 - self.from) * t * t * (3.0 - 2.0 * t)
    }
}

#[derive(Default)]
pub(super) struct GroupMotion {
    slide: RefCell<Option<Slide>>,
    drag: RefCell<Option<Rc<ui::Layout>>>,
}

fn repaint(hwnd: HWND, view: &Snapshot) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: view.geometry.0,
        bottom: view.layout.toolbar_bottom(),
    };
    if view.settings.vertical {
        r.right = view.layout.content.left;
        r.bottom = view.geometry.1;
    }
    unsafe {
        InvalidateRect(hwnd, &r, 0);
    }
}

impl GroupMotion {
    pub(super) fn change(&self, hwnd: HWND, prev: &Snapshot, next: &Snapshot) {
        let previous = self.slide.borrow_mut().take();
        if previous.is_some() {
            unsafe {
                KillTimer(hwnd, TIMER);
            }
        }
        if prev.geometry != next.geometry
            || next.geometry.3
            || prev.settings.vertical != next.settings.vertical
        {
            return;
        }
        let Some(group) = next.window.groups.iter().find(|g| {
            prev.window
                .groups
                .iter()
                .any(|old| old.id == g.id && old.collapsed != g.collapsed)
        }) else {
            return;
        };
        if !motion::animations_enabled() {
            return;
        }
        let from = previous
            .filter(|s| s.gid == group.id && s.closing != group.collapsed)
            .map_or(0., |s| 1. - s.progress());
        let mut window = next.window.clone();
        if group.collapsed {
            let combined = Rc::make_mut(&mut window);
            for tab in prev.window.group_tabs(group.id) {
                if !combined.tabs.iter().any(|t| t.id == tab.id) {
                    combined.tabs.push(tab.clone());
                }
            }
        }
        if unsafe { SetTimer(hwnd, TIMER, 12, None) } != 0 {
            *self.slide.borrow_mut() = Some(Slide {
                old: prev.layout.clone(),
                window,
                gid: group.id,
                closing: group.collapsed,
                start: Instant::now(),
                from,
            });
            repaint(hwnd, next);
        }
    }
    pub(super) fn tick(&self, hwnd: HWND, view: &Snapshot) {
        if self
            .slide
            .borrow()
            .as_ref()
            .is_none_or(|s| s.progress() >= 1.)
        {
            self.slide.borrow_mut().take();
            unsafe {
                KillTimer(hwnd, TIMER);
            }
        }
        repaint(hwnd, view);
    }
    pub(super) fn preview(&self, hwnd: HWND, view: &Snapshot, layout: Option<ui::Layout>) {
        self.drag.replace(layout.map(Rc::new));
        repaint(hwnd, view);
    }
    pub(super) fn clear_drag(&self, hwnd: HWND, view: &Snapshot) {
        if self.drag.borrow_mut().take().is_some() {
            repaint(hwnd, view);
        }
    }
    pub(super) fn frame(&self, view: &Snapshot) -> Option<(Rc<ui::Layout>, Rc<Window>)> {
        if let Some(layout) = self.drag.borrow().as_ref() {
            return Some((layout.clone(), view.window.clone()));
        }
        let slide = self.slide.borrow();
        let s = slide.as_ref()?;
        let layout = view
            .layout
            .group_slide(&s.old, &s.window, s.gid, s.closing, s.progress())?;
        Some((Rc::new(layout), s.window.clone()))
    }
}
