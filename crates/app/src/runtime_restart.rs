use crate::{profiles::Profile, Args};
use engine::Environment;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Command,
};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Environment8, COREWEBVIEW2_PROCESS_KIND, COREWEBVIEW2_PROCESS_KIND_BROWSER,
};
use windows::core::Interface;
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
};

const RUNTIME_EXIT_TIMEOUT_MS: u32 = 8_000;
const CANNOT_WATCH_RUNTIME: &str =
    "Astra could not track WebView2 shutdown. Close all Astra windows, then reopen Astra.";

pub(super) struct Options {
    flags: Vec<&'static str>,
    size: Option<(i32, i32)>,
}

impl Options {
    pub(super) fn for_startup(args: &Args) -> Option<Self> {
        if args.private || args.no_restore {
            return None;
        }
        // A regular restart restores the saved tabs. Replay only launch
        // settings that do not open a new window, URL or private session.
        let flags = [
            (args.no_first, "--no-first-run"),
            (
                args.no_address_menu_clipboard,
                "--no-address-menu-clipboard",
            ),
            (args.lazy, "--lazy"),
            (args.lean, "--lean-streaming"),
            (args.compact_js, "--compact-js"),
        ]
        .into_iter()
        .filter_map(|(enabled, flag)| enabled.then_some(flag))
        .collect();
        Some(Self {
            flags,
            size: args.size,
        })
    }

    fn apply(&self, command: &mut Command) {
        command.args(&self.flags);
        if let Some((width, height)) = self.size {
            command.arg("--size").arg(format!("{width}x{height}"));
        }
    }
}

pub(super) struct Restart {
    command: Command,
    browser: OwnedHandle,
}

impl Restart {
    pub(super) fn prepare(
        profile: &Profile,
        environment: &Environment,
        options: &Options,
    ) -> Result<Self, String> {
        let mut command = profile.launch_command(&profile.name, false)?;
        options.apply(&mut command);
        let browser = browser_handle(environment).map_err(str::to_owned)?;
        Ok(Self { command, browser })
    }

    /// Run only after dropping the app, its store and queued COM callbacks,
    /// and uninitializing its STA. Never terminate a WebView2 process.
    pub(super) fn launch(mut self) -> Result<(), String> {
        let stopped =
            unsafe { WaitForSingleObject(self.browser.as_raw_handle(), RUNTIME_EXIT_TIMEOUT_MS) };
        if stopped != WAIT_OBJECT_0 {
            return Err(
                "Astra could not confirm that the previous WebView2 process stopped. Close any remaining Astra windows, then reopen Astra."
                    .into(),
            );
        }
        self.command.spawn().map(drop).map_err(|error| {
            format!("Could not reopen the Astra profile. Open Astra manually.\n\n{error}")
        })
    }
}

fn browser_handle(environment: &Environment) -> Result<OwnedHandle, &'static str> {
    let runtime: ICoreWebView2Environment8 =
        environment.raw.cast().map_err(|_| CANNOT_WATCH_RUNTIME)?;
    // Enumerate WebView2's browser process for the current environment even
    // when all of this profile's controllers have already been discarded.
    unsafe {
        let infos = runtime
            .GetProcessInfos()
            .map_err(|_| CANNOT_WATCH_RUNTIME)?;
        let mut count = 0;
        infos.Count(&mut count).map_err(|_| CANNOT_WATCH_RUNTIME)?;
        let mut browser = None;
        for index in 0..count {
            let info = infos
                .GetValueAtIndex(index)
                .map_err(|_| CANNOT_WATCH_RUNTIME)?;
            let mut kind = COREWEBVIEW2_PROCESS_KIND(-1);
            info.Kind(&mut kind).map_err(|_| CANNOT_WATCH_RUNTIME)?;
            if kind != COREWEBVIEW2_PROCESS_KIND_BROWSER {
                continue;
            }
            let mut pid = 0;
            info.ProcessId(&mut pid).map_err(|_| CANNOT_WATCH_RUNTIME)?;
            let pid = u32::try_from(pid).map_err(|_| CANNOT_WATCH_RUNTIME)?;
            if browser.is_some() || pid == 0 || pid == std::process::id() {
                return Err(CANNOT_WATCH_RUNTIME);
            }
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if process.is_null() {
                return Err(CANNOT_WATCH_RUNTIME);
            }
            browser = Some(OwnedHandle::from_raw_handle(process));
        }
        browser.ok_or(CANNOT_WATCH_RUNTIME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_private_and_no_restore_startups() {
        for (private, no_restore) in [(true, false), (false, true), (true, true)] {
            assert!(Options::for_startup(&Args {
                private,
                no_restore,
                ..Args::default()
            })
            .is_none());
        }
    }

    #[test]
    fn preserves_launch_preferences_without_replaying_urls() {
        let args = Args {
            no_first: true,
            no_address_menu_clipboard: true,
            lazy: true,
            lean: true,
            compact_js: true,
            size: Some((1200, 900)),
            urls: vec!["https://example.invalid/".into()],
            ..Args::default()
        };
        let mut command = Command::new("astra.exe");
        Options::for_startup(&args).unwrap().apply(&mut command);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "--no-first-run",
                "--no-address-menu-clipboard",
                "--lazy",
                "--lean-streaming",
                "--compact-js",
                "--size",
                "1200x900",
            ]
        );
    }
}
