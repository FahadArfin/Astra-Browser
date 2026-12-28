//! Standalone WebRust2 hosts. Only validated URLs and host-selected player flags cross this boundary.
mod host;
mod policy;
#[cfg(test)]
mod tests;

use crate::{dialog, HWND};
use std::ffi::{OsStr, OsString};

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

pub(super) struct Request {
    engine: Engine,
    url: String,
}

impl Request {
    pub(super) fn new(engine: Engine, raw: &str) -> Result<Self, String> {
        let url = policy::approved_url(engine, raw).ok_or(engine.guidance())?;
        Ok(Self { engine, url })
    }

    fn run(self) -> Result<(), String> {
        let mut child = host::launch(self.engine, &self.url)?;
        match child.wait() {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!(
                "{} exited unsuccessfully ({status}). Check the installed runtime.",
                self.engine.title()
            )),
            Err(error) => Err(format!(
                "Could not wait for {}. {error}",
                self.engine.title()
            )),
        }
    }

    pub(super) fn open_window(self) -> Result<(), String> {
        let title = self.engine.title();
        // Keep hashing and waiting off the browser's UI thread.
        std::thread::Builder::new()
            .name(title.into())
            .spawn(move || {
                if let Err(error) = self.run() {
                    dialog::info(std::ptr::null_mut(), title, &error);
                }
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
    let link = model::player::focused_website(&input)
        .ok_or("Use a direct public YouTube or Twitch link without playlists, timestamps or private parameters.")?;
    Request::new(Engine::Mse, &link).map(Some)
}

pub(super) fn offer(hwnd: HWND, engine: Engine, active: &str) -> Result<Option<Request>, String> {
    let initial = menu_address(engine, active);
    let prompt = format!(
        "{}\n\nThis experimental window runs outside Astra’s profile and WebView2 sandbox. Avoid sign-ins and private links. Playback may be unavailable.",
        engine.guidance()
    );
    dialog::ask(hwnd, engine.title(), &prompt, &initial)
        .map(|input| Request::new(engine, &input))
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
