//! One optional desktop frame counter for the duration of a sizing drag.
use super::{Instant, SLOWEST};
use std::ptr::null_mut;
use windows::Win32::Graphics::DirectComposition::{
    COMPOSITION_FRAME_ID_COMPLETED, COMPOSITION_FRAME_ID_TYPE,
};
use windows_sys::{
    core::{s, w},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

type GetFrameId = unsafe extern "system" fn(COMPOSITION_FRAME_ID_TYPE, *mut u64) -> i32;

pub(super) struct Clock {
    _library: Library,
    get_id: GetFrameId,
}

impl Clock {
    pub(super) fn open() -> Option<Self> {
        // Older Windows versions do not export this entry point. Keep
        // the system module loaded for as long as its pointer is usable.
        let module =
            unsafe { LoadLibraryExW(w!("dcomp.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return None;
        }
        let library = Library(module);
        let proc = unsafe { GetProcAddress(module, s!("DCompositionGetFrameId")) }?;
        type Proc = unsafe extern "system" fn() -> isize;
        Some(Self {
            _library: library,
            get_id: unsafe { std::mem::transmute::<Proc, GetFrameId>(proc) },
        })
    }

    pub(super) fn completed(&self) -> Option<u64> {
        let mut id = 0;
        let status = unsafe { (self.get_id)(COMPOSITION_FRAME_ID_COMPLETED, &mut id) };
        (status == 0 && id != 0).then_some(id)
    }
}

// Large surfaces can already span the full deferral window. Read the frame
// counter only when a successful resize can be followed by an earlier update.
pub(super) fn observe_submission(
    resized: bool,
    started: Instant,
    next: Instant,
    read_completed: impl FnOnce() -> Option<u64>,
) -> Option<(u64, Instant)> {
    if !resized || next >= started + SLOWEST {
        return None;
    }
    read_completed().map(|id| (id, started))
}

// Never extend a deferral from the time of a subsequent mouse event.
// A stalled counter must not prevent a live resize from progressing.
pub(super) fn defer_until(
    previous: Option<(u64, Instant)>,
    completed: Option<u64>,
    now: Instant,
) -> Option<Instant> {
    let (id, submitted) = previous?;
    let deadline = submitted + SLOWEST;
    (completed == Some(id) && now < deadline).then_some(deadline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_successful_submissions_with_headroom_read_the_compositor() {
        let start = Instant::now();
        let early = start + Duration::from_millis(17);
        assert_eq!(
            observe_submission(false, start, early, || panic!("no resized surface")),
            None
        );
        assert_eq!(
            observe_submission(true, start, start + SLOWEST, || panic!("deadline reached")),
            None
        );
        let last = observe_submission(true, start, early, || Some(43));
        assert_eq!(last, Some((43, start)));
        assert_eq!(defer_until(last, Some(43), early), Some(start + SLOWEST));
        assert_eq!(defer_until(last, Some(44), early), None);
        assert_eq!(observe_submission(true, start, early, || None), None);
    }

    #[test]
    fn a_stalled_compositor_cannot_move_the_deadline() {
        let start = Instant::now();
        let last = Some((42, start));
        let deadline = start + SLOWEST;
        for ms in [17, 22, 32] {
            let now = start + Duration::from_millis(ms);
            assert_eq!(defer_until(last, Some(42), now), Some(deadline));
            assert_eq!(defer_until(last, Some(43), now), None);
            assert_eq!(defer_until(last, None, now), None);
        }
        assert_eq!(defer_until(last, Some(42), deadline), None);
        assert_eq!(defer_until(None, Some(42), start), None);
    }
}
