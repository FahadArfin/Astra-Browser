//! Dock the verified Servo player's native window without waiting on it on the UI thread.

use std::{
    io,
    ptr::{null, null_mut},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{GetLastError, SetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM},
    System::{
        SystemServices::SS_BLACKRECT,
        Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId},
    },
    UI::{
        Input::KeyboardAndMouse::SetFocus,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const CLOSE_CONTAINER: u32 = WM_APP + 1;
const PLAYER_CLASS: &str = "Window Class";
const PLAYER_TITLE: &str = "WebRust2 • Experimental Servo";

pub(super) struct Dock {
    container: HWND,
    player: PlayerWindow,
    mailbox: Arc<Mailbox>,
}

impl Dock {
    // Some means the player HWND has been found. The caller can leave its
    // previous content on screen until ready() confirms the docking step.
    pub(super) fn attach(pid: u32, slot: u64, parent: HWND) -> Result<Option<Self>, String> {
        check_parent(parent)?;
        if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
            return Err("The Servo process ID is invalid.".into());
        }
        let Some(player) = PlayerWindow::find(pid, slot)? else {
            return Ok(None);
        };

        let container = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                null(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | SS_BLACKRECT,
                0,
                0,
                640,
                360,
                parent,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if container.is_null() {
            return Err(window_error("Could not create the Servo playback area"));
        }

        let mailbox = Arc::new(Mailbox::default());
        // The subclass holds its own reference until WM_NCDESTROY.
        let subclass_mailbox = Arc::into_raw(Arc::clone(&mailbox));
        if unsafe {
            SetWindowSubclass(
                container,
                Some(container_proc),
                1,
                subclass_mailbox as usize,
            )
        } == 0
        {
            unsafe {
                drop(Arc::from_raw(subclass_mailbox));
                DestroyWindow(container);
            }
            return Err("Could not initialize the Servo playback area.".into());
        }

        let native_window = container as usize;
        let worker_mailbox = Arc::clone(&mailbox);
        if let Err(error) = thread::Builder::new()
            .name("astra-servo-dock".into())
            .spawn(move || dock_worker(player, native_window as HWND, &worker_mailbox))
        {
            unsafe { DestroyWindow(container) };
            return Err(format!("Could not start the Servo window worker. {error}"));
        }

        Ok(Some(Self {
            container,
            player,
            mailbox,
        }))
    }

    pub(super) fn handle(&self) -> HWND {
        self.container
    }

    pub(super) fn ready(&self) -> bool {
        self.valid() && self.mailbox.state.lock().unwrap().ready
    }

    pub(super) fn valid(&self) -> bool {
        let state = self.mailbox.state.lock().unwrap();
        let (stopped, ready) = (state.stopped, state.ready);
        drop(state);
        !stopped
            && self.player.exists()
            && unsafe { IsWindow(self.container) != 0 }
            && (!ready || self.player.is_child_of(self.container))
    }

    pub(super) fn error(&self) -> Option<String> {
        self.mailbox.state.lock().unwrap().error.clone()
    }

    pub(super) fn reparent(&mut self, parent: HWND) -> Result<(), String> {
        if unsafe { GetAncestor(self.container, GA_PARENT) } == parent {
            return Ok(());
        }
        check_parent(parent)?;
        set_parent(self.container, parent)
    }

    pub(super) fn layout(&mut self, bounds: RECT, shown: bool) {
        let width = bounds.right.saturating_sub(bounds.left);
        let height = bounds.bottom.saturating_sub(bounds.top);
        let flags = SWP_NOACTIVATE | SWP_DEFERERASE;
        let flags = if shown && width > 0 && height > 0 && self.ready() {
            flags | SWP_SHOWWINDOW
        } else {
            flags | SWP_HIDEWINDOW | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE
        };
        let moved = unsafe {
            SetWindowPos(
                self.container,
                HWND_TOP,
                bounds.left,
                bounds.top,
                width,
                height,
                flags,
            )
        };
        if moved == 0 {
            let error = window_error("Could not position the Servo playback area");
            if self.valid() {
                self.mailbox.stop(Some(error));
            }
        }
    }

    pub(super) fn focus(&self) {
        if self.ready() {
            self.mailbox.update(|state| state.focus = true);
        }
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        // A shared host can still have other live tabs. Signal only this
        // window's docking worker while the UI tears down the tab.
        self.mailbox.stop(None);
    }
}

fn check_parent(parent: HWND) -> Result<(), String> {
    let thread = unsafe { GetWindowThreadProcessId(parent, null_mut()) };
    if thread == 0 || thread != unsafe { GetCurrentThreadId() } {
        return Err("The Servo playback area needs a live Astra window on the UI thread.".into());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct PlayerWindow {
    handle: usize,
    pid: u32,
    thread: u32,
}

impl PlayerWindow {
    fn find(pid: u32, slot: u64) -> Result<Option<Self>, String> {
        struct Search {
            pid: u32,
            title: String,
            found: Option<PlayerWindow>,
        }

        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
            let search = unsafe { &mut *(data as *mut Search) };
            let mut pid = 0;
            let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if thread == 0 || pid != search.pid || !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
                return 1;
            }

            // Match the expected winit class and exact slot caption to find
            // the requested tab, even while its startup window is hidden.
            let mut class = [0_u16; 32];
            let mut title = [0_u16; 128];
            let class_len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
            let title_len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
            if class[..class_len.max(0) as usize]
                .iter()
                .copied()
                .eq(PLAYER_CLASS.encode_utf16())
                && title[..title_len.max(0) as usize]
                    .iter()
                    .copied()
                    .eq(search.title.encode_utf16())
            {
                search.found = Some(PlayerWindow {
                    handle: hwnd as usize,
                    pid,
                    thread,
                });
                return 0;
            }
            1
        }

        let title = if slot == 0 {
            PLAYER_TITLE.to_owned()
        } else {
            format!("WebRust2 Tab {slot}")
        };
        let mut search = Search {
            pid,
            title,
            found: None,
        };
        unsafe { SetLastError(0) };
        if unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) } == 0
            && search.found.is_none()
            && unsafe { GetLastError() } != 0
        {
            return Err(window_error("Could not find the Servo player window"));
        }
        Ok(search.found)
    }

    fn hwnd(self) -> HWND {
        self.handle as HWND
    }

    fn exists(self) -> bool {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd(), &mut pid) };
        self.thread == thread && self.pid == pid
    }

    fn is_child_of(self, parent: HWND) -> bool {
        unsafe { GetAncestor(self.hwnd(), GA_PARENT) == parent }
    }
}

#[derive(Default)]
struct State {
    size: Option<(i32, i32)>,
    focus: bool,
    ready: bool,
    stopped: bool,
    error: Option<String>,
}

#[derive(Default)]
struct Mailbox {
    state: Mutex<State>,
    wake: Condvar,
}

impl Mailbox {
    fn update(&self, update: impl FnOnce(&mut State)) {
        update(&mut self.state.lock().unwrap());
        self.wake.notify_one();
    }

    fn stop(&self, error: Option<String>) {
        self.update(|state| {
            state.stopped = true;
            if state.error.is_none() {
                state.error = error;
            }
        });
    }
}

unsafe extern "system" fn container_proc(
    window: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            let mailbox = unsafe { &*(data as *const Mailbox) };
            // WM_SIZE packs 16-bit dimensions. Read the actual client area.
            let size = client_size(window);
            mailbox.update(|state| state.size = size);
        }
        CLOSE_CONTAINER if wp == data => {
            unsafe { DestroyWindow(window) };
            return 0;
        }
        WM_NCDESTROY => {
            let mailbox = unsafe { Arc::from_raw(data as *const Mailbox) };
            mailbox.stop(None);
            unsafe { RemoveWindowSubclass(window, Some(container_proc), id) };
        }
        _ => {}
    }
    unsafe { DefSubclassProc(window, msg, wp, lp) }
}

fn client_size(window: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    (unsafe { GetClientRect(window, &mut rect) } != 0 && rect.right > 0 && rect.bottom > 0)
        .then_some((rect.right, rect.bottom))
}

fn dock_worker(player: PlayerWindow, container: HWND, mailbox: &Mailbox) {
    let result = run_dock(player, container, mailbox);
    mailbox.stop(result.err());

    // The tab's host handle manages its lifetime. Detach only the window
    // that belongs to this container before Astra destroys the container.
    if player.exists() && player.is_child_of(container) {
        unsafe { ShowWindow(player.hwnd(), SW_HIDE) };
        if player.exists() && player.is_child_of(container) {
            unsafe { SetParent(player.hwnd(), null_mut()) };
        }
    }
    unsafe {
        PostMessageW(
            container,
            CLOSE_CONTAINER,
            mailbox as *const Mailbox as usize,
            0,
        )
    };
}

fn run_dock(player: PlayerWindow, container: HWND, mailbox: &Mailbox) -> Result<(), String> {
    let hwnd = player.hwnd();
    // Winit creates the HWND before Servo finishes initializing. Concurrent
    // launches can delay its first message pump. Check cancellation and HWND
    // ownership between bounded probes without stalling the Astra UI.
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if mailbox.state.lock().unwrap().stopped {
            return Ok(());
        }
        if !player.exists() {
            return Err("The Servo window closed during initialization.".into());
        }
        if unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                300,
                null_mut(),
            )
        } != 0
        {
            break;
        }
        if Instant::now() >= deadline {
            return Err("The Servo player window did not respond to the docking request.".into());
        }
        thread::sleep(Duration::from_millis(60));
    }
    if !player.exists() || mailbox.state.lock().unwrap().stopped {
        return Ok(());
    }

    update_style(hwnd, GWL_STYLE, |style| {
        (style
            & !(WS_POPUP
                | WS_CAPTION
                | WS_THICKFRAME
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_MAXIMIZEBOX))
            | WS_CHILD
            | WS_CLIPSIBLINGS
    })?;
    update_style(hwnd, GWL_EXSTYLE, |style| {
        style
            & !(WS_EX_APPWINDOW
                | WS_EX_TOPMOST
                | WS_EX_DLGMODALFRAME
                | WS_EX_CLIENTEDGE
                | WS_EX_STATICEDGE
                | WS_EX_WINDOWEDGE)
    })?;
    set_parent(hwnd, container)?;
    let size = client_size(container).ok_or("The Servo playback area closed during setup.")?;
    place_player(hwnd, size, SWP_FRAMECHANGED | SWP_SHOWWINDOW)?;
    mailbox.update(|state| state.ready = true);

    let mut last_size = size;
    loop {
        let mut state = mailbox
            .wake
            .wait_while(mailbox.state.lock().unwrap(), |state| {
                !state.stopped && state.size.is_none() && !state.focus
            })
            .unwrap();
        if state.stopped {
            return Ok(());
        }
        let size = state.size.take();
        let focus = std::mem::take(&mut state.focus);
        drop(state);
        if !player.exists() || !player.is_child_of(container) {
            return Err("The docked Servo player window closed.".into());
        }
        if let Some(size) = size.filter(|size| *size != last_size) {
            place_player(hwnd, size, 0)?;
            last_size = size;
        }
        if focus {
            focus_player(player, container);
        }
    }
}

fn update_style(
    window: HWND,
    index: WINDOW_LONG_PTR_INDEX,
    update: impl FnOnce(u32) -> u32,
) -> Result<(), String> {
    // Zero is also a valid style and SetWindowLong returns the prior value.
    unsafe { SetLastError(0) };
    let previous = unsafe { GetWindowLongW(window, index) };
    if previous == 0 && unsafe { GetLastError() } != 0 {
        return Err(window_error("Could not read the Servo window style"));
    }
    let next = update(previous as u32) as i32;
    unsafe { SetLastError(0) };
    if previous != next
        && unsafe { SetWindowLongW(window, index, next) } == 0
        && unsafe { GetLastError() } != 0
    {
        return Err(window_error("Could not remove the Servo window frame"));
    }
    Ok(())
}

fn set_parent(window: HWND, parent: HWND) -> Result<(), String> {
    unsafe { SetLastError(0) };
    if unsafe { SetParent(window, parent) }.is_null() && unsafe { GetLastError() } != 0 {
        return Err(window_error("Could not attach the Servo playback window"));
    }
    if unsafe { GetAncestor(window, GA_PARENT) } != parent {
        return Err("Windows did not attach the Servo playback window.".into());
    }
    Ok(())
}

fn place_player(
    window: HWND,
    (width, height): (i32, i32),
    flags: SET_WINDOW_POS_FLAGS,
) -> Result<(), String> {
    if unsafe {
        SetWindowPos(
            window,
            null_mut(),
            0,
            0,
            width,
            height,
            flags | SWP_NOACTIVATE | SWP_NOZORDER | SWP_DEFERERASE,
        )
    } == 0
    {
        return Err(window_error("Could not size the docked Servo player"));
    }
    Ok(())
}

fn focus_player(player: PlayerWindow, container: HWND) {
    unsafe {
        let root = GetAncestor(container, GA_ROOT);
        if root.is_null() || root != GetForegroundWindow() || IsWindowVisible(container) == 0 {
            return;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut info) == 0
            || !info.hwndCapture.is_null()
            || info.hwndFocus == player.hwnd()
        {
            return;
        }

        // Native mouse clicks go directly to Servo. This path handles only an
        // explicit focus request, without synthesizing mouse or key events.
        let worker = GetCurrentThreadId();
        if AttachThreadInput(worker, player.thread, 1) != 0 {
            SetFocus(player.hwnd());
            AttachThreadInput(worker, player.thread, 0);
        }
    }
}

fn window_error(operation: &str) -> String {
    format!("{operation}. {}", io::Error::last_os_error())
}
