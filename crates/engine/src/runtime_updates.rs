//! One Evergreen listener per environment, with on-demand local version
//! checks from the main menu and About.
use super::Environment;
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, Microsoft::Web::WebView2::Win32::*,
    NewBrowserVersionAvailableEventHandler,
};
use windows::core::{Result, HSTRING, PCWSTR, PWSTR};

const LOCAL_RETRY_INTERVAL: Duration = Duration::from_secs(300);

pub(super) struct Watch {
    environment: ICoreWebView2Environment,
    token: Option<i64>,
    event_pending: Rc<Cell<bool>>,
    local_pending: Cell<Option<bool>>,
    last_local_check: Cell<Option<Instant>>,
}

impl Watch {
    pub(super) fn attach(environment: &ICoreWebView2Environment) -> Self {
        let event_pending = Rc::new(Cell::new(false));
        // Never capture the environment or the shell in a handler owned by COM.
        let signal = event_pending.clone();
        let handler = NewBrowserVersionAvailableEventHandler::create(Box::new(move |_, _| {
            signal.set(true);
            Ok(())
        }));
        let mut token = 0;
        let registered =
            unsafe { environment.add_NewBrowserVersionAvailable(&handler, &mut token) };
        Self {
            environment: environment.clone(),
            token: registered.ok().map(|()| token),
            event_pending,
            local_pending: Cell::new(None),
            last_local_check: Cell::new(None),
        }
    }

    fn begin_menu_check(&self) -> bool {
        if self.restart_pending() {
            return false;
        }
        if let Some(previous) = self.last_local_check.get() {
            // A working listener takes over after the first confirmed comparison.
            if self.token.is_some() && self.local_pending.get().is_some() {
                return false;
            }
            if previous.elapsed() < LOCAL_RETRY_INTERVAL {
                return false;
            }
        }
        // Record the attempt before invoking COM in case the STA is re-entered.
        self.last_local_check.set(Some(Instant::now()));
        true
    }

    fn observe_local_versions(&self, running: Option<&str>, installed: Option<&str>) -> bool {
        let Some((current, next)) = running.zip(installed) else {
            return false;
        };
        let mut order = 0;
        let compared = unsafe {
            CompareBrowserVersions(&HSTRING::from(current), &HSTRING::from(next), &mut order)
        };
        // Keep the last confirmed comparison if the loader cannot compare the
        // versions. A later successful About check may revise this result.
        if compared.is_err() {
            return false;
        }
        self.local_pending.set(Some(order < 0));
        true
    }

    fn restart_pending(&self) -> bool {
        self.event_pending.get() || self.local_pending.get() == Some(true)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            let _ = unsafe { self.environment.remove_NewBrowserVersionAvailable(token) };
        }
    }
}

impl Environment {
    /// Check on first use and retry on later openings while an initial local
    /// comparison or WebView2 event registration is unavailable.
    pub fn runtime_update_pending(&self) -> bool {
        if self.updates.begin_menu_check() {
            let running = running_version(self);
            let installed = installed_version();
            self.updates
                .observe_local_versions(running.as_deref(), installed.as_deref());
        }
        self.updates.restart_pending()
    }
}

pub struct Report {
    pub running: Option<String>,
    pub installed: InstalledVersion,
    /// Whether this request compared both local versions successfully.
    pub compared: bool,
    pub restart: bool,
    pub listening: bool,
}

pub enum InstalledVersion {
    Available(String),
    Unavailable,
    SkippedByOverride,
}

impl InstalledVersion {
    fn as_deref(&self) -> Option<&str> {
        match self {
            Self::Available(version) => Some(version),
            Self::Unavailable | Self::SkippedByOverride => None,
        }
    }
}

fn read_version(read: impl FnOnce(&mut PWSTR) -> Result<()>) -> Option<String> {
    let mut version = PWSTR::null();
    let result = read(&mut version);
    let _buffer = CoTaskMemPWSTR::from(version);
    result.ok()?;
    if version.is_null() {
        return None;
    }
    // Both WebView2 calls return a null-terminated COM-allocated string.
    unsafe { version.to_string().ok() }.filter(|value| !value.is_empty())
}

fn installed_version() -> InstalledVersion {
    // About can run before launch validation. The loader also honors these
    // inherited overrides during a version query, including executable paths.
    if [
        "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
        "WEBVIEW2_RELEASE_CHANNELS",
    ]
    .into_iter()
    .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return InstalledVersion::SkippedByOverride;
    }
    // Match initialize's stable channel, with no explicit browser folder.
    read_version(|version| unsafe {
        let options = CoreWebView2EnvironmentOptions::default();
        options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE);
        let options: ICoreWebView2EnvironmentOptions = options.into();
        GetAvailableCoreWebView2BrowserVersionStringWithOptions(PCWSTR::null(), &options, version)
    })
    .map_or(InstalledVersion::Unavailable, InstalledVersion::Available)
}

fn running_version(environment: &Environment) -> Option<String> {
    read_version(|version| unsafe { environment.raw.BrowserVersionString(version) })
}

/// Also cover a running browser process that predates event registration.
/// Reading local version strings cannot establish the latest remote release.
pub fn report(environment: Option<&Environment>) -> Report {
    let running = environment.and_then(|env| {
        env.updates.last_local_check.set(Some(Instant::now()));
        running_version(env)
    });
    let installed = installed_version();
    let compared = environment.is_some_and(|env| {
        env.updates
            .observe_local_versions(running.as_deref(), installed.as_deref())
    });
    Report {
        running,
        installed,
        compared,
        restart: environment.is_some_and(|env| env.updates.restart_pending()),
        listening: environment.is_some_and(|env| env.updates.token.is_some()),
    }
}
