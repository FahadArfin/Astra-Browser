//! Standalone WebRust2 hosts. Only validated URLs and host-selected player flags cross this boundary.
mod host;
mod policy;
#[cfg(test)]
mod tests;

use crate::{dialog, HWND};
use std::{
    ffi::{OsStr, OsString},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Engine {
    Mse,
    MseSandboxed,
    Gecko,
}

impl Engine {
    fn from_flag(flag: &OsStr) -> Option<Self> {
        match flag.to_str()? {
            "--webrust2-mse" => Some(Self::Mse),
            "--webrust2-mse-sandboxed" => Some(Self::MseSandboxed),
            "--webrust2-gecko" => Some(Self::Gecko),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Mse => "WebRust2 · Servo MSE",
            Self::MseSandboxed => "WebRust2 · Servo MSE in AppContainer",
            Self::Gecko => "WebRust2 · Firefox Gecko",
        }
    }

    fn guidance(self) -> &'static str {
        match self {
            Self::Mse => "Paste a public YouTube or Twitch link to play without loading a browser tab. Other public HTTPS pages open directly in Servo.",
            Self::MseSandboxed => "Use a public HTTPS page or a direct public YouTube video link.",
            Self::Gecko => "Use a direct YouTube video, Twitch channel or Twitch video URL without extra parameters.",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Request {
    engine: Engine,
    url: String,
}

// Menu, shortcut and link actions share one reservation for the lifetime of
// the selected engine and address. Direct CLI launches own independent sessions.
static OPEN_WINDOWS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

struct OpenWindow(Request);

impl OpenWindow {
    fn reserve(request: Request) -> Option<Self> {
        let mut windows = OPEN_WINDOWS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if windows.contains(&request) {
            return None;
        }
        windows.push(request.clone());
        Some(Self(request))
    }
}

impl Drop for OpenWindow {
    fn drop(&mut self) {
        let mut windows = OPEN_WINDOWS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        windows.retain(|request| request != &self.0);
    }
}

/// A duplicated handle identifies the exact verified host even if Windows
/// reuses its numeric process ID. It has no control over the player's job.
pub(super) struct PlayerWindow {
    playback_confirmed: bool,
    pid: u32,
    process: std::os::windows::io::OwnedHandle,
}

/// Owns either a private Servo process or one window in the shared X host.
pub(super) struct ServoChild {
    owner: host::TabOwner,
    window: std::sync::Arc<PlayerWindow>,
}

impl ServoChild {
    pub(super) fn pid(&self) -> u32 {
        self.window.pid
    }

    pub(super) fn running(&self) -> bool {
        self.window.running()
    }

    pub(super) fn slot(&self) -> u64 {
        match &self.owner {
            host::TabOwner::Isolated { .. } => 0,
            host::TabOwner::Shared(tab) => tab.slot(),
        }
    }
}

pub(super) fn tab_allowed(raw: &str) -> bool {
    policy::approved_tab_url(raw).is_some()
}

pub(super) fn launch_tab(raw: &str) -> Result<ServoChild, String> {
    let url = policy::approved_tab_url(raw).ok_or(
        "Use a public HTTPS address without sign-in information, a query or a fragment, or a direct public media link.",
    )?;
    host::launch_tab(&url)
}

impl PlayerWindow {
    pub(super) fn native(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsHandle;
        Some(Self {
            playback_confirmed: true,
            pid: child.id(),
            process: child.as_handle().try_clone_to_owned().ok()?,
        })
    }

    pub(super) fn running(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject,
        };
        // SAFETY: this process handle is owned and the query does not block.
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    pub(super) fn embedded(&self) -> bool {
        self.playback_confirmed
    }

    pub(super) fn ready_for_handoff(&self) -> bool {
        // mpv's inherited IPC reports playback-restart before we receive its
        // process handle. Servo has no such signal, so require foreground there.
        if self.playback_confirmed {
            return self.running();
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible,
        };
        // The pinned host uses these captions for its main window. F8 metrics
        // use the same prefix even before the first sample or without readings.
        const TITLE: &str = "WebRust2 • Experimental Servo";
        const USAGE_PREFIX: &str = "WebRust2 • Private RAM ";
        let mut owner = 0;
        let mut caption = [0_u16; 128];
        // SAFETY: the HWND is only queried, the caption buffer is writable,
        // and the process handle stays owned during the zero-timeout checks.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null()
                || IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || GetWindowThreadProcessId(hwnd, &mut owner) == 0
                || owner != self.pid
                || !self.running()
            {
                return false;
            }
            let len = GetWindowTextW(hwnd, caption.as_mut_ptr(), caption.len() as i32);
            if len == 0 {
                return false;
            }
            let caption = String::from_utf16_lossy(&caption[..len as usize]);
            (caption == TITLE || caption.starts_with(USAGE_PREFIX))
                && GetForegroundWindow() == hwnd
                && self.running()
        }
    }
}

impl Request {
    pub(super) fn new(engine: Engine, raw: &str) -> Result<Self, String> {
        let url = policy::approved_url(engine, raw).ok_or(engine.guidance())?;
        Ok(Self { engine, url })
    }

    fn run(&self) -> Result<(), String> {
        self.run_tracked(None, false)
    }

    fn run_tracked(
        &self,
        signal: Option<std::sync::mpsc::SyncSender<PlayerWindow>>,
        muted: bool,
    ) -> Result<(), String> {
        let child = host::launch(self.engine, &self.url, muted)?;
        if let Some(sender) = signal {
            if let Some(window) = child.window() {
                let _ = sender.try_send(window);
            }
        }
        let (status, cleanup) = child.wait();
        let execution = match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!(
                "{} exited unsuccessfully ({status}). Check the installed runtime.",
                self.engine.title()
            )),
            Err(error) => Err(format!(
                "Could not wait for {}. {error}",
                self.engine.title()
            )),
        };
        match (execution, cleanup) {
            (execution, Ok(())) => execution,
            (Ok(()), Err(cleanup)) => Err(cleanup.to_string()),
            (Err(execution), Err(cleanup)) => Err(format!("{execution}\n\n{cleanup}")),
        }
    }

    pub(super) fn open_window(self) -> Result<(), String> {
        self.open_tracked(None, false)
    }

    pub(super) fn open_tracked(
        self,
        signal: Option<std::sync::mpsc::SyncSender<PlayerWindow>>,
        muted: bool,
    ) -> Result<(), String> {
        let title = self.engine.title();
        let window = OpenWindow::reserve(self).ok_or_else(|| {
            format!("{title} already has a window opening or open for this link.")
        })?;
        // Keep hashing and waiting off the browser's UI thread.
        std::thread::Builder::new()
            .name(title.into())
            .spawn(move || {
                let result = window.0.run_tracked(signal, muted);
                if let Err(error) = result {
                    // Retain the reservation while this worker displays the failure.
                    dialog::info(std::ptr::null_mut(), title, &error);
                }
                drop(window);
            })
            .map(|_| ())
            .map_err(|e| format!("Could not start {title}. {e}"))
    }
}

const USAGE: &str = "Use --webrust2-mse URL, --webrust2-mse-sandboxed URL, or --webrust2-gecko URL with no other options.";

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Result<Request, String>> {
    let first = args.next()?;
    let Some(engine) = Engine::from_flag(&first) else {
        // Do not let a misplaced switch become a profile name or browser argument.
        return args
            .any(|arg| Engine::from_flag(&arg).is_some())
            .then(|| Err(USAGE.into()));
    };
    let address = args.next();
    let Some(raw) = address.as_deref().and_then(OsStr::to_str) else {
        return Some(Err(USAGE.into()));
    };
    if args.next().is_some() {
        return Some(Err(USAGE.into()));
    }
    Some(Request::new(engine, raw))
}

pub(super) fn direct() -> Option<Result<(), String>> {
    parse(std::env::args_os().skip(1)).map(|request| request?.run())
}

fn menu_address(engine: Engine, active: &str) -> String {
    // Suggest a clean public link even when the tab has a timestamp or share
    // parameters. Never copy a private redirect into the prompt.
    model::player::local(active)
        .or_else(|| {
            model::navigation::storable_url(active)?;
            model::player::from_site(active)
        })
        .map(|target| target.website())
        .or_else(|| policy::approved_url(engine, active))
        .unwrap_or_default()
}

pub(super) const VIDEO_LINK_GUIDANCE: &str =
    "Use a direct public YouTube or Twitch link without playlists, timestamps or private parameters.";

pub(super) fn offer_video(hwnd: HWND, website: &str) -> Result<Option<Request>, String> {
    let Some(canonical) = model::player::focused_website(website) else {
        return Ok(None);
    };
    let Some(input) = dialog::ask(
        hwnd,
        Engine::Mse.title(),
        "Open this public video in a separate Servo player without loading a full browser tab? This experimental player has no security sandbox. Avoid private links and sign-ins.",
        &canonical,
    ) else {
        return Ok(None);
    };
    let link = model::player::focused_address(&input).ok_or(VIDEO_LINK_GUIDANCE)?;
    Request::new(Engine::Mse, &link).map(Some)
}

pub(super) fn offer(hwnd: HWND, engine: Engine, active: &str) -> Result<Option<Request>, String> {
    let initial = menu_address(engine, active);
    let boundary = if engine == Engine::MseSandboxed {
        "This experimental window runs Servo in a disposable Windows AppContainer. It uses a separate profile and can reach the internet."
    } else {
        "This experimental window runs outside Astra’s profile and WebView2 sandbox."
    };
    let prompt = format!(
        "{}\n\n{boundary} Avoid sign-ins and private links. Playback may be unavailable.",
        engine.guidance()
    );
    dialog::ask(hwnd, engine.title(), &prompt, &initial)
        .map(|input| {
            let input = if engine == Engine::Mse {
                model::player::focused_address(&input).unwrap_or(input)
            } else {
                input
            };
            Request::new(engine, &input)
        })
        .transpose()
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn route(args: &[&str]) -> Option<Result<Request, String>> {
        parse(args.iter().copied().map(OsString::from))
    }

    #[test]
    fn standalone_routes_are_explicit_and_exclusive() {
        let url = "https://www.twitch.tv/crittervision";
        for (flag, engine) in [
            ("--webrust2-mse", Engine::Mse),
            ("--webrust2-gecko", Engine::Gecko),
        ] {
            let request = route(&[flag, url]).unwrap().unwrap();
            assert_eq!(request.engine, engine);
            assert_eq!(request.url, url);
            for invalid in [
                vec![flag],
                vec![flag, "--private"],
                vec![flag, url, url],
                vec![flag, url, "--no-first-run"],
                vec!["--private", flag, url],
                vec!["--profile", flag, url],
                vec![flag, "--webrust2-gecko", url],
            ] {
                assert!(matches!(route(&invalid), Some(Err(_))));
            }
        }
        for flag in [
            "--webrust2",
            "--webrust2-player",
            "--lightweight-player",
            "--private",
        ] {
            assert!(route(&[flag, url]).is_none());
        }
        assert!(route(&[]).is_none());
    }
}
