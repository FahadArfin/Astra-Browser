//! One demand-driven animation wakeup per frame HWND.

use super::{drag_motion, group_motion, motion, transitions};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr::{null, null_mut},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONEAREST},
    Storage::FileSystem::SYNCHRONIZE,
    System::Threading::{
        CancelWaitableTimer, CloseThreadpoolWait, CreateThreadpoolWait, CreateWaitableTimerExW,
        SetThreadpoolWait, SetWaitableTimer, WaitForSingleObject, WaitForThreadpoolWaitCallbacks,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, PTP_CALLBACK_INSTANCE, PTP_WAIT, TIMER_MODIFY_STATE,
    },
    UI::WindowsAndMessaging::{
        IsIconic, KillTimer, PostMessageW, SendNotifyMessageW, SetTimer, WM_APP,
    },
};

pub(super) const MESSAGE: u32 = WM_APP + 76;
pub(super) const FALLBACK_TIMER: usize = 0xA53C;
const SOURCES: [usize; 4] = [
    transitions::TIMER,
    group_motion::GAP_TIMER,
    group_motion::TIMER,
    drag_motion::TIMER,
];
static NEXT_COOKIE: AtomicUsize = AtomicUsize::new(1);

fn source_bit(source: usize) -> Option<u8> {
    SOURCES.iter().position(|&id| id == source).map(|i| 1 << i)
}

fn interval(hz: u32) -> Duration {
    Duration::from_nanos(1_000_000_000_u64.div_ceil(u64::from(hz)))
}

fn next_deadline(previous: Option<Instant>, now: Instant, interval: Duration) -> Instant {
    // Keep phase across short scheduling delays. Leave time for input and
    // paint when the UI thread has fallen behind.
    previous
        .map(|last| last + interval)
        .filter(|&next| next >= now + interval / 2)
        .unwrap_or(now + interval)
}

fn cookie() -> usize {
    loop {
        let id = NEXT_COOKIE.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

struct Wake {
    hwnd: HWND,
    cookie: AtomicUsize,
}

unsafe extern "system" fn wake(
    _: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _: PTP_WAIT,
    _: u32,
) {
    // NativeWait drains callbacks before freeing the context. The worker
    // never touches the frame state and both message calls are asynchronous
    // across threads.
    let wake = &*context.cast::<Wake>();
    let id = wake.cookie.load(Ordering::Acquire);
    if PostMessageW(wake.hwnd, MESSAGE, id, 0) == 0 {
        SendNotifyMessageW(wake.hwnd, MESSAGE, id, 0);
    }
}

struct NativeWait {
    timer: HANDLE,
    wait: PTP_WAIT,
    wake: *mut Wake,
}

impl NativeWait {
    fn new(hwnd: HWND) -> Option<Self> {
        let timer = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                SYNCHRONIZE | TIMER_MODIFY_STATE,
            )
        };
        if timer.is_null() {
            return None;
        }
        let data = Box::into_raw(Box::new(Wake {
            hwnd,
            cookie: AtomicUsize::new(0),
        }));
        let wait = unsafe { CreateThreadpoolWait(Some(wake), data.cast(), null()) };
        if wait == 0 {
            unsafe {
                drop(Box::from_raw(data));
                CloseHandle(timer);
            }
            return None;
        }
        Some(Self {
            timer,
            wait,
            wake: data,
        })
    }

    fn arm(&self, delay: Duration, id: usize) -> bool {
        // Win32 uses negative 100 ns units for relative deadlines.
        let due = -(delay.as_nanos().div_ceil(100).max(1) as i64);
        unsafe {
            (*self.wake).cookie.store(id, Ordering::Release);
            if SetWaitableTimer(self.timer, &due, 0, None, null(), 0) == 0 {
                return false;
            }
            SetThreadpoolWait(self.wait, self.timer, null());
        }
        true
    }

    fn cancel(&self) {
        unsafe {
            SetThreadpoolWait(self.wait, null_mut(), null());
            CancelWaitableTimer(self.timer);
            WaitForThreadpoolWaitCallbacks(self.wait, 1);
            // Cancellation preserves a signaled state. Consume it before
            // this auto-reset timer is used again.
            WaitForSingleObject(self.timer, 0);
        }
    }
}

impl Drop for NativeWait {
    fn drop(&mut self) {
        self.cancel();
        unsafe {
            CloseThreadpoolWait(self.wait);
            CloseHandle(self.timer);
            drop(Box::from_raw(self.wake));
        }
    }
}

#[derive(Default)]
pub(super) struct Clock {
    active: Cell<u8>,
    dispatching: Cell<bool>,
    closed: Cell<bool>,
    cadence: Cell<Option<(HMONITOR, Duration)>>,
    deadline: Cell<Option<Instant>>,
    cookie: Cell<usize>,
    native: RefCell<Option<NativeWait>>,
    native_failed: Cell<bool>,
    fallback: Cell<HWND>,
}

impl Clock {
    pub(super) fn start(&self, hwnd: HWND, source: usize) -> bool {
        let Some(bit) = source_bit(source).filter(|_| !self.closed.get() && !hwnd.is_null()) else {
            return false;
        };
        // Model updates can arrive after WM_SIZE has cleared the frame's transitions.
        if unsafe { IsIconic(hwnd) } != 0 {
            return false;
        }
        let previous = self.active.get();
        self.active.set(previous | bit);
        if previous != 0 || self.dispatching.get() || self.arm(hwnd) {
            return true;
        }
        self.active.set(0);
        false
    }

    pub(super) fn stop(&self, hwnd: HWND, source: usize) {
        if let Some(bit) = source_bit(source) {
            let active = self.active.get();
            let remaining = active & !bit;
            self.active.set(remaining);
            if active != 0 && remaining == 0 {
                self.deadline.set(None);
                let id = self.cookie.replace(0);
                if let Some(native) = self.native.borrow().as_ref().filter(|_| id != 0) {
                    native.cancel();
                }
                if self.fallback.get() == hwnd {
                    self.stop_fallback();
                }
            }
        }
    }

    pub(super) fn display_changed(&self) {
        self.cadence.set(None);
        self.deadline.set(None);
    }

    pub(super) fn shutdown(&self) {
        self.closed.set(true);
        self.active.set(0);
        self.cookie.set(0);
        self.stop_fallback();
        self.native.borrow_mut().take();
    }

    pub(super) fn tick(&self, hwnd: HWND, id: usize, run: impl FnMut(usize)) -> bool {
        if id == 0 || self.cookie.get() != id {
            return true;
        }
        self.cookie.set(0);
        self.dispatch(hwnd, run)
    }

    pub(super) fn fallback_tick(&self, hwnd: HWND, run: impl FnMut(usize)) -> bool {
        if self.fallback.get() != hwnd {
            return true;
        }
        self.stop_fallback();
        self.dispatch(hwnd, run)
    }

    fn dispatch(&self, hwnd: HWND, mut run: impl FnMut(usize)) -> bool {
        let active = self.active.get();
        self.dispatching.set(true);
        for (i, source) in SOURCES.into_iter().enumerate() {
            if active & self.active.get() & (1 << i) != 0 {
                run(source);
            }
        }
        self.dispatching.set(false);
        if self.active.get() == 0 || self.arm(hwnd) {
            return true;
        }
        self.active.set(0);
        self.deadline.set(None);
        false
    }

    fn stop_fallback(&self) {
        let hwnd = self.fallback.replace(null_mut());
        if !hwnd.is_null() {
            unsafe { KillTimer(hwnd, FALLBACK_TIMER) };
        }
    }

    fn monitor_interval(&self, hwnd: HWND) -> Duration {
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if let Some((cached, cadence)) = self.cadence.get() {
            if monitor == cached {
                return cadence;
            }
        }
        let cadence = interval(motion::display_frequency(monitor).unwrap_or(60));
        self.cadence.set(Some((monitor, cadence)));
        self.deadline.set(None);
        cadence
    }

    fn arm(&self, hwnd: HWND) -> bool {
        let cadence = self.monitor_interval(hwnd);
        let now = Instant::now();
        let deadline = next_deadline(self.deadline.get(), now, cadence);
        let delay = deadline - now;
        if !self.native_failed.get() {
            let mut native = self.native.borrow_mut();
            if native.is_none() {
                *native = NativeWait::new(hwnd);
            }
            let id = cookie();
            if native.as_ref().is_some_and(|wait| wait.arm(delay, id)) {
                self.cookie.set(id);
                self.deadline.set(Some(deadline));
                return true;
            }
            native.take();
            self.native_failed.set(true);
        }
        let ms = delay.as_nanos().div_ceil(1_000_000) as u32;
        if unsafe { SetTimer(hwnd, FALLBACK_TIMER, ms, None) } == 0 {
            return false;
        }
        self.fallback.set(hwnd);
        self.deadline.set(Some(deadline));
        true
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use windows_sys::{
        core::w,
        Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE, WM_TIMER,
            WS_MINIMIZE, WS_OVERLAPPEDWINDOW,
        },
    };

    struct MessageWindow(HWND);

    impl MessageWindow {
        fn new() -> Self {
            Self::create(0, HWND_MESSAGE)
        }

        fn create(style: u32, parent: HWND) -> Self {
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    w!("STATIC"),
                    w!(""),
                    style,
                    0,
                    0,
                    0,
                    0,
                    parent,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!hwnd.is_null());
            Self(hwnd)
        }

        fn next(&self, message: u32, timeout: Duration) -> Option<usize> {
            let deadline = Instant::now() + timeout;
            let mut pending = MSG::default();
            loop {
                if unsafe { PeekMessageW(&mut pending, self.0, message, message, PM_REMOVE) } != 0 {
                    return Some(pending.wParam);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Drop for MessageWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn minimized_frame_does_not_arm_animation_after_model_update() {
        let window = MessageWindow::create(WS_OVERLAPPEDWINDOW | WS_MINIMIZE, null_mut());
        let hwnd = window.0;
        assert_ne!(unsafe { IsIconic(hwnd) }, 0);
        let clock = Clock::default();

        assert!(!clock.start(hwnd, transitions::TIMER));
        assert!(!clock.start(hwnd, group_motion::TIMER));
        assert_eq!(clock.active.get(), 0);
        assert!(clock.native.borrow().is_none());
        assert!(clock.fallback.get().is_null());
    }

    #[test]
    fn high_refresh_intervals_preserve_phase_without_catch_up() {
        let previous = Instant::now();
        for (hz, nanos) in [(144, 6_944_445), (240, 4_166_667), (280, 3_571_429)] {
            let cadence = interval(hz);
            assert_eq!(cadence, Duration::from_nanos(nanos));
            let on_time = previous + Duration::from_millis(1);
            assert_eq!(
                next_deadline(Some(previous), on_time, cadence),
                previous + cadence
            );
            let late = previous + cadence;
            assert_eq!(next_deadline(Some(previous), late, cadence), late + cadence);
        }
    }

    #[test]
    fn native_wakeup_coalesces_sources_and_stops_when_idle() {
        let window = MessageWindow::new();
        let hwnd = window.0;
        let clock = Clock::default();
        let wait = Duration::from_secs(1);
        let settle = Duration::from_millis(40);
        assert!(clock.start(hwnd, transitions::TIMER));
        assert!(clock.start(hwnd, drag_motion::TIMER));
        assert!(
            !clock.native_failed.get(),
            "high-resolution timer unavailable"
        );

        let id = window.next(MESSAGE, wait).expect("first animation wakeup");
        assert_eq!(window.next(MESSAGE, settle), None);
        let mut emitted = Vec::new();
        assert!(clock.tick(hwnd, id, |source| {
            emitted.push(source);
            if source == transitions::TIMER {
                clock.stop(hwnd, source);
            }
        }));
        assert_eq!(emitted, [transitions::TIMER, drag_motion::TIMER]);

        let stale = window.next(MESSAGE, wait).expect("second animation wakeup");
        clock.stop(hwnd, drag_motion::TIMER);
        assert!(clock.start(hwnd, group_motion::TIMER));
        assert!(clock.tick(hwnd, stale, |_| panic!("stale animation wakeup")));
        let next = window
            .next(MESSAGE, wait)
            .expect("restarted animation wakeup");
        assert!(clock.tick(hwnd, next, |source| {
            assert_eq!(source, group_motion::TIMER);
            clock.stop(hwnd, source);
        }));
        assert_eq!(window.next(MESSAGE, settle), None);
        assert_eq!(window.next(WM_TIMER, settle), None);
    }

    #[test]
    fn fallback_timer_shares_one_wakeup_and_stops_when_idle() {
        let window = MessageWindow::new();
        let hwnd = window.0;
        let clock = Clock::default();
        clock.native_failed.set(true);
        assert!(clock.start(hwnd, transitions::TIMER));
        assert!(clock.start(hwnd, group_motion::GAP_TIMER));
        assert_eq!(
            window.next(WM_TIMER, Duration::from_secs(1)),
            Some(FALLBACK_TIMER)
        );
        let mut emitted = Vec::new();
        assert!(clock.fallback_tick(hwnd, |source| {
            emitted.push(source);
            clock.stop(hwnd, source);
        }));
        assert_eq!(emitted, [transitions::TIMER, group_motion::GAP_TIMER]);
        assert_eq!(window.next(WM_TIMER, Duration::from_millis(40)), None);
    }
}
