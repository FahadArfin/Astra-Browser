//! Local fixtures for the exact reviewed Dark Reader and uBlock Origin Lite builds.

use engine::View;
use std::{
    io::{self, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;

const ORIGIN: &str = "http://astra-publisher.test";
const VISIT_TIMEOUT: Duration = Duration::from_millis(1_400);

const DARK_READER_PAGE: &str = r#"<!doctype html>
<meta charset="utf-8"><title>Dark Reader fixture</title>
<style>:root { color-scheme: light; background-color: rgb(250, 250, 250); }</style>
<p id="fixture">Astra Dark Reader fixture</p>"#;

// The shipped, enabled EasyList ruleset in uBOL 2026.1223.54 blocks
// /xpopup/xpopup.js (rule 19). Both assets are harmless marker scripts.
const UBOL_PAGE: &str = r#"<!doctype html>
<meta charset="utf-8"><title>uBlock Origin Lite fixture</title>
<p id="fixture">Astra uBlock Origin Lite fixture</p>
<script src="fixture-control.js"></script>
<script src="xpopup/xpopup.js"></script>"#;
const CONTROL_SCRIPT: &str = "document.documentElement.dataset.fixtureControl = 'loaded';";
const MATCHING_SCRIPT: &str = "document.documentElement.dataset.fixtureMatching = 'loaded';";

#[derive(Clone, Copy)]
pub(super) enum Probe {
    DarkReader,
    UBlockOriginLite,
}

#[derive(Clone, Copy)]
pub(super) enum Visit {
    Baseline,
    Installed,
    Disabled,
    Reenabled,
    Removed,
}

impl Visit {
    const ALL: [Self; 5] = [
        Self::Baseline,
        Self::Installed,
        Self::Disabled,
        Self::Reenabled,
        Self::Removed,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Baseline => "before installation",
            Self::Installed => "after installation",
            Self::Disabled => "after disable",
            Self::Reenabled => "after re-enable",
            Self::Removed => "after removal",
        }
    }

    fn route(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Installed => "installed",
            Self::Disabled => "disabled",
            Self::Reenabled => "reenabled",
            Self::Removed => "removed",
        }
    }

    fn active(self) -> bool {
        matches!(self, Self::Installed | Self::Reenabled)
    }
}

impl Probe {
    pub(super) fn from_manifest_digest(digest: &str) -> Result<Self, String> {
        if digest.eq_ignore_ascii_case(
            "752f5dbaef071ed2a35012500324e2021a60de619775188369d1f945e6363705",
        ) {
            Ok(Self::DarkReader)
        } else if digest.eq_ignore_ascii_case(
            "d7be142d9661474d7437c8e5e825d572cfd1fdae59166357f1b55952b4b30a04",
        ) {
            Ok(Self::UBlockOriginLite)
        } else {
            Err("The content check requires the reviewed Dark Reader 4.9.138 or uBlock Origin Lite 2026.1223.54 manifest.".into())
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::DarkReader => "/dark-reader/",
            Self::UBlockOriginLite => "/ublock-origin-lite/",
        }
    }

    fn page(self) -> &'static str {
        match self {
            Self::DarkReader => DARK_READER_PAGE,
            Self::UBlockOriginLite => UBOL_PAGE,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::DarkReader => "Dark Reader dynamic styling",
            Self::UBlockOriginLite => "uBlock Origin Lite default network rule",
        }
    }

    /// Serve an exact fixture URL directly from the loopback deny proxy.
    /// Returning false lets the caller send its usual 403. No requests are forwarded.
    pub(super) fn write_response(self, request: &[u8], mut out: impl Write) -> io::Result<bool> {
        let Some((visit, resource)) = fixture_path(request)
            .and_then(|path| path.strip_prefix(self.path()))
            .and_then(|path| path.split_once('/'))
        else {
            return Ok(false);
        };
        if !Visit::ALL.iter().any(|phase| visit == phase.route()) {
            return Ok(false);
        }
        let (content_type, body) = match (self, resource) {
            (_, "") => ("text/html; charset=utf-8", self.page()),
            (Self::UBlockOriginLite, "fixture-control.js") => ("text/javascript", CONTROL_SCRIPT),
            (Self::UBlockOriginLite, "xpopup/xpopup.js") => ("text/javascript", MATCHING_SCRIPT),
            _ => return Ok(false),
        };
        write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
            Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        )?;
        Ok(true)
    }

    pub(super) fn check(self, view: &View, visit: Visit, deadline: Instant) -> Result<(), String> {
        let deadline = deadline.min(Instant::now() + VISIT_TIMEOUT);
        let url = format!("{ORIGIN}{}{}/", self.path(), visit.route());
        let context = format!("{} {}", self.name(), visit.label());
        // SAFETY: View and its callbacks belong to the worker's single UI apartment.
        unsafe { view.core.Navigate(&HSTRING::from(&url)) }
            .map_err(|error| format!("Navigate to the local fixture for {context}: {error}"))?;

        let check = match self {
            Self::DarkReader if visit.active() => {
                r#"const root = document.documentElement;
                const rgb = getComputedStyle(root).backgroundColor.match(/^rgb\((\d+), (\d+), (\d+)\)$/);
                return root.dataset.darkreaderMode === "dynamic" &&
                    root.dataset.darkreaderScheme === "dark" &&
                    !!rgb && rgb.slice(1).every(channel => Number(channel) < 128);"#
            }
            Self::DarkReader => {
                r#"const root = document.documentElement;
                return !root.hasAttribute("data-darkreader-mode") &&
                    !document.querySelector(".darkreader, .darkreader--fallback") &&
                    getComputedStyle(root).backgroundColor === "rgb(250, 250, 250)";"#
            }
            Self::UBlockOriginLite if visit.active() => {
                r#"const {fixtureControl, fixtureMatching} = document.documentElement.dataset;
                return fixtureControl === "loaded" && fixtureMatching === undefined;"#
            }
            Self::UBlockOriginLite => {
                r#"const {fixtureControl, fixtureMatching} = document.documentElement.dataset;
                return fixtureControl === "loaded" && fixtureMatching === "loaded";"#
            }
        };
        let script = HSTRING::from(format!(
            r#"(() => {{
                if (location.href !== "{url}" || document.readyState !== "complete" ||
                    !document.getElementById("fixture")) return false;
                {check}
            }})()"#,
        ));
        while Instant::now() < deadline {
            let (tx, rx) = mpsc::channel();
            let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
                let _ = tx.send(status.is_ok() && value == "true");
                Ok(())
            }));
            // SAFETY: The script reads only the fixture document in this worker's View.
            unsafe { view.core.ExecuteScript(&script, &handler) }
                .map_err(|error| format!("Read the local fixture for {context}: {error}"))?;
            if super::wait(&rx, deadline, "read the local fixture")? {
                println!("Verified {context} on the local fixture.");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err(format!("Could not verify {context} on the local fixture."))
    }
}

fn fixture_path(request: &[u8]) -> Option<&str> {
    let end = request.iter().position(|&byte| byte == b'\n')?;
    let line = std::str::from_utf8(&request[..end]).ok()?;
    let target = line.strip_prefix("GET ")?.strip_suffix(" HTTP/1.1\r")?;
    // Require a structural boundary after the exact origin. The caller
    // matches the remaining path and query without decoding or normalizing.
    let path = target.strip_prefix(ORIGIN)?;
    path.starts_with('/').then_some(path)
}
