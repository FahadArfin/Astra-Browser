use std::{
    io::{self, Write},
    ptr::null_mut,
};
use ui::dialog;
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE},
};

const TITLE: &str = "Astra Browser";
const VERSION: &str = concat!("Astra Browser ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "Usage
  astra.exe [options] [HTTP(S) URL ...]

Browser options
  --data-dir FOLDER            Use a separate Astra data root.
  --profile NAME               Open a named profile. Default is the standard profile.
  --private                    Start a private window.
  --no-first-run               Skip the first-run dialog.
  --no-restore                 Skip the saved session.
  --settings                   Open the native Settings tab.
  --require-unelevated         Require an unelevated browser launch.
  --size WIDTHxHEIGHT          Set the initial window size (e.g. 1280x800).
  --lazy                       Defer background launch URLs.
  --lean-streaming             Enable Lean streaming for the selected profile.
  --no-address-menu-clipboard  Skip clipboard access in the address menu.

Playback options
  --native-player URL          Play YouTube, Twitch live or Kick live/replays in mpv.
  --lightweight-player URL     Open a supported video or Twitch channel.
  --webrust2-player URL        Start a private session for one supported link.
  --compact-js                 Request compact JavaScript settings.
  --memory-saver               Enable compact JavaScript for --webrust2-player.

Standalone commands
  --site-app URL               Open a website in an Astra app window.
  --webrust2 URL               Start the optional Servo browser.
  --webrust2-mse URL            Start the optional Servo MSE host.
  --webrust2-mse-sandboxed URL  Start the optional AppContainer host.
  --webrust2-gecko URL          Start the optional Firefox Gecko host.
  --check-for-updates          Report the latest stable release to redirected output.
  --help, -h                   Show this usage guide.
  --version, -V                Show the executable version.";

/// Handle informational commands before initializing the browser or a profile.
pub(super) fn command() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    let flag = args.next()?;
    let message = match flag.to_str()? {
        "--help" | "-h" => HELP,
        "--version" | "-V" => VERSION,
        _ => return None,
    };
    if args.next().is_some() {
        report_error("Use --help or --version by itself.");
        return Some(1);
    }

    // The Windows GUI executable may have no console or redirected stdout.
    if !has_standard_handle(STD_OUTPUT_HANDLE) {
        dialog::report(null_mut(), TITLE, message);
        return Some(0);
    }
    let mut stdout = io::stdout().lock();
    let result = writeln!(stdout, "{message}").and_then(|()| stdout.flush());
    Some(if result.is_ok() { 0 } else { 1 })
}

pub(super) fn report_error(message: &str) {
    if has_standard_handle(STD_ERROR_HANDLE) {
        let _ = writeln!(io::stderr().lock(), "Astra: {message}");
    } else {
        dialog::info(null_mut(), TITLE, message);
    }
}

fn has_standard_handle(kind: u32) -> bool {
    // Query the inherited handle without taking ownership of it.
    let handle = unsafe { GetStdHandle(kind) };
    !handle.is_null() && handle != INVALID_HANDLE_VALUE
}
