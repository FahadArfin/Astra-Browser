//! One Evergreen listener per environment, with a local version comparison
//! on first menu use and a fresh comparison when About opens.
use super::Environment;
use std::{cell::Cell, rc::Rc};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, Microsoft::Web::WebView2::Win32::*,
    NewBrowserVersionAvailableEventHandler,
};
use windows::core::{Result, HSTRING, PCWSTR, PWSTR};

pub(super) struct Watch {
    environment: ICoreWebView2Environment,
    token: Option<i64>,
    event_pending: Rc<Cell<bool>>,
    local_pending: Cell<bool>,
    local_checked: Cell<bool>,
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
            local_pending: Cell::new(false),
            local_checked: Cell::new(false),
        }
    }

    fn observe_local_versions(&self, running: Option<&str>, installed: Option<&str>) {
        self.local_checked.set(true);
        let Some((current, next)) = running.zip(installed) else {
            return;
        };
        let mut order = 0;
        let compared = unsafe {
            CompareBrowserVersions(&HSTRING::from(current), &HSTRING::from(next), &mut order)
        };
        // Keep the last confirmed comparison if the loader cannot compare the
        // versions. A later successful About check may revise this result.
        if compared.is_ok() {
            self.local_pending.set(order < 0);
        }
    }

    fn restart_pending(&self) -> bool {
        self.event_pending.get() || self.local_pending.get()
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
    /// Once per environment, the menu can catch an update installed before
    /// the WebView2 listener was attached or while registration was unavailable.
    pub fn runtime_update_pending(&self) -> bool {
        if !self.updates.event_pending.get() && !self.updates.local_checked.replace(true) {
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
    pub installed: Option<String>,
    pub restart: bool,
    pub listening: bool,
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

fn installed_version() -> Option<String> {
    // Match initialize's stable channel, with no explicit browser folder.
    read_version(|version| unsafe {
        let options = CoreWebView2EnvironmentOptions::default();
        options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE);
        let options: ICoreWebView2EnvironmentOptions = options.into();
        GetAvailableCoreWebView2BrowserVersionStringWithOptions(PCWSTR::null(), &options, version)
    })
}

fn running_version(environment: &Environment) -> Option<String> {
    read_version(|version| unsafe { environment.raw.BrowserVersionString(version) })
}

/// Also cover a running browser process that predates event registration.
/// Reading local version strings cannot establish the latest remote release.
pub fn report(environment: Option<&Environment>) -> Report {
    let running = environment.and_then(running_version);
    let installed = installed_version();
    if let Some(env) = environment {
        env.updates
            .observe_local_versions(running.as_deref(), installed.as_deref());
    }
    Report {
        running,
        installed,
        restart: environment.is_some_and(|env| env.updates.restart_pending()),
        listening: environment.is_some_and(|env| env.updates.token.is_some()),
    }
}
