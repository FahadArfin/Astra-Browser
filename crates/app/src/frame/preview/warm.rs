//! Prepare one native card layout during a deliberate hover over a cached tab.
//! The cache worker has already decoded the thumbnail. Preparing the layout
//! neither copies nor pins its pixels, and it has no access to the page.
use super::*;

pub(in crate::frame) const TIMER: usize = 0xA571;
const DELAY_MS: u32 = 225;

#[derive(Default)]
pub(super) struct Warm {
    armed: Cell<Option<Instant>>,
    prepared: RefCell<Option<(u64, u32, Picture)>>,
}

impl Warm {
    pub(super) unsafe fn arm(&self, owner: HWND, id: u64) {
        let now = Instant::now();
        if ui::previews::can_warm(id) && SetTimer(owner, TIMER, DELAY_MS, None) != 0 {
            self.armed.set(Some(now));
        }
    }

    unsafe fn stop(&self, owner: HWND) {
        if self.armed.take().is_some() {
            KillTimer(owner, TIMER);
        }
    }

    pub(super) unsafe fn cancel(&self, owner: HWND) {
        self.stop(owner);
        self.prepared.take();
    }

    pub(super) unsafe fn prepare(
        &self,
        owner: HWND,
        preview: &Preview,
        state: &Host,
        view: &Snapshot,
    ) {
        let Some(armed) = self.armed.get() else {
            return;
        };
        // Killing a timer doesn't purge a queued message from a previous tab.
        if armed.elapsed() < Duration::from_millis(u64::from(DELAY_MS)) {
            return;
        }
        self.stop(owner);
        let Some(id) = preview
            .id
            .get()
            .filter(|&id| hover_target(owner, state, view, id))
        else {
            return;
        };
        let Some(t) = tab(view, id).filter(|t| can_draw_thumbnail(&view.window, t)) else {
            return;
        };
        if !ui::previews::can_warm(id) {
            return;
        }
        // The reveal checks the actual anchor monitor's DPI before using this.
        let dpi = view.geometry.2.clamp(96, 768);
        let memory = Memory::Waiting.label(t);
        if let Some(picture) = Picture::build(owner, state, t, dpi, memory, true) {
            self.prepared.replace(Some((id, dpi, picture)));
        }
    }

    pub(super) unsafe fn take(&self, owner: HWND, id: u64, dpi: u32) -> Option<Picture> {
        self.stop(owner);
        let (prepared_id, prepared_dpi, picture) = self.prepared.take()?;
        (prepared_id == id && prepared_dpi == dpi).then_some(picture)
    }
}
