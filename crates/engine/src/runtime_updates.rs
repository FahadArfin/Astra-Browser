//! One Evergreen listener per environment. The toolbar reads the flag when
//! its native menu opens. Only an explicit About request queries the loader.
use super::Environment;
use std::{cell::Cell, rc::Rc};
use webview2_com::{
    take_pwstr, CoreWebView2EnvironmentOptions, Microsoft::Web::WebView2::Win32::*,
    NewBrowserVersionAvailableEventHandler,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

pub(super) struct Watch {
    environment: ICoreWebView2Environment,
    token: Option<i64>,
    pending: Rc<Cell<bool>>,
}

impl Watch {
    pub(super) fn attach(environment: &ICoreWebView2Environment) -> Self {
        let pending = Rc::new(Cell::new(false));
        // Never capture the environment or the shell in a handler owned by COM.
        let signal = pending.clone();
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
            pending,
        }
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
    pub fn runtime_update_pending(&self) -> bool {
        self.updates.pending.get()
    }
}

pub struct Report {
    pub running: Option<String>,
    pub installed: Option<String>,
    pub restart: bool,
    pub listening: bool,
}

fn installed_version() -> Option<String> {
    let mut version = PWSTR::null();
    // Match initialize's stable channel, with no explicit browser folder.
    unsafe {
        let options = CoreWebView2EnvironmentOptions::default();
        options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE);
        let options: ICoreWebView2EnvironmentOptions = options.into();
        GetAvailableCoreWebView2BrowserVersionStringWithOptions(
            PCWSTR::null(),
            &options,
            &mut version,
        )
        .ok()?;
    }
    (!version.is_null())
        .then(|| take_pwstr(version))
        .filter(|v| !v.is_empty())
}

fn running_version(environment: &Environment) -> Option<String> {
    let mut version = PWSTR::null();
    unsafe { environment.raw.BrowserVersionString(&mut version).ok()? };
    (!version.is_null())
        .then(|| take_pwstr(version))
        .filter(|v| !v.is_empty())
}

/// Also cover a running browser process that predates event registration.
/// Reading local version strings cannot establish the latest remote release.
pub fn report(environment: Option<&Environment>) -> Report {
    let running = environment.and_then(running_version);
    let installed = installed_version();
    if let (Some(env), Some(current), Some(next)) = (environment, &running, &installed) {
        let mut order = 0;
        let compared = unsafe {
            CompareBrowserVersions(
                &HSTRING::from(current.as_str()),
                &HSTRING::from(next.as_str()),
                &mut order,
            )
        };
        if compared.is_ok() && order < 0 {
            env.updates.pending.set(true);
        }
    }
    Report {
        running,
        installed,
        restart: environment.is_some_and(Environment::runtime_update_pending),
        listening: environment.is_some_and(|env| env.updates.token.is_some()),
    }
}
