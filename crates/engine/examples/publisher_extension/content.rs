//! Local fixtures for reviewed publisher builds.

#[path = "betterttv.rs"]
mod betterttv;
#[path = "content_bitwarden.rs"]
pub(super) mod bitwarden;
#[path = "frankerfacez.rs"]
mod frankerfacez;
#[path = "content/payload.rs"]
mod payload;
#[path = "content_reddit_enhancement_suite.rs"]
pub(super) mod reddit_enhancement_suite;
#[path = "content/return_youtube_dislike.rs"]
pub(super) mod return_youtube_dislike;
#[path = "seventv.rs"]
mod seventv;

pub(super) use reddit_enhancement_suite::{
    change_module_setting as change_reddit_module_setting, check_options as check_reddit_options,
    poll as poll_reddit, send_key as send_reddit_key,
};

use engine::View;
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use webview2_com::{
    take_pwstr, ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::*,
    WebResourceRequestedEventHandler,
};
use windows::{
    core::{w, Interface, HSTRING, PWSTR},
    Win32::{
        Foundation::{E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER},
        UI::Shell::SHCreateMemStream,
    },
};

const ORIGIN: &str = "http://astra-publisher.test";
const VISIT_TIMEOUT: Duration = Duration::from_millis(3_000);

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
    BetterTtv,
    Bitwarden,
    FrankerFaceZ,
    RedditEnhancementSuite,
    ReturnYouTubeDislike,
    SevenTv,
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

    pub(super) fn label(self) -> &'static str {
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

    pub(super) fn active(self) -> bool {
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
        } else if digest.eq_ignore_ascii_case(betterttv::MANIFEST) {
            Ok(Self::BetterTtv)
        } else if digest.eq_ignore_ascii_case(bitwarden::MANIFEST_SHA256) {
            Ok(Self::Bitwarden)
        } else if digest.eq_ignore_ascii_case(frankerfacez::MANIFEST_SHA256) {
            Ok(Self::FrankerFaceZ)
        } else if digest.eq_ignore_ascii_case(reddit_enhancement_suite::MANIFEST_SHA256) {
            Ok(Self::RedditEnhancementSuite)
        } else if digest.eq_ignore_ascii_case(return_youtube_dislike::MANIFEST_DIGEST) {
            Ok(Self::ReturnYouTubeDislike)
        } else if digest.eq_ignore_ascii_case(seventv::MANIFEST_SHA256) {
            Ok(Self::SevenTv)
        } else {
            Err("The content check requires a supported, reviewed publisher manifest.".into())
        }
    }

    pub(super) fn pin_package(self, folder: &Path) -> Result<Vec<File>, String> {
        match self {
            Self::BetterTtv => betterttv::pin_package(folder),
            Self::RedditEnhancementSuite => reddit_enhancement_suite::pin_package(folder),
            Self::ReturnYouTubeDislike => return_youtube_dislike::pin_package(folder),
            _ => Ok(Vec::new()),
        }
    }

    fn http_fixture(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::DarkReader => Some(("/dark-reader/", DARK_READER_PAGE)),
            Self::UBlockOriginLite => Some(("/ublock-origin-lite/", UBOL_PAGE)),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::DarkReader => "Dark Reader dynamic styling",
            Self::UBlockOriginLite => "uBlock Origin Lite default network rule",
            Self::BetterTtv => "BetterTTV emote menu settings",
            Self::Bitwarden => "Bitwarden vault-page installation acknowledgment",
            Self::FrankerFaceZ => "FrankerFaceZ Twitch bootstrap and emote setting",
            Self::RedditEnhancementSuite => {
                "Reddit Enhancement Suite navigation and keyboard settings"
            }
            Self::ReturnYouTubeDislike => "Return YouTube Dislike outage handling",
            Self::SevenTv => "7TV Twitch content loader",
        }
    }

    /// Serve an exact fixture URL directly from the loopback deny proxy.
    /// Returning false lets the caller send its usual 403. No requests are forwarded.
    pub(super) fn write_response(self, request: &[u8], mut out: impl Write) -> io::Result<bool> {
        let Some((prefix, page)) = self.http_fixture() else {
            return Ok(false);
        };
        let Some((visit, resource)) = fixture_path(request)
            .and_then(|path| path.strip_prefix(prefix))
            .and_then(|path| path.split_once('/'))
        else {
            return Ok(false);
        };
        if !Visit::ALL.iter().any(|phase| visit == phase.route()) {
            return Ok(false);
        }
        let (content_type, body) = match (self, resource) {
            (_, "") => ("text/html; charset=utf-8", page),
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
        let context = format!("{} {}", self.name(), visit.label());
        let baseline = matches!(visit, Visit::Baseline);
        let url = match self {
            Self::Bitwarden => return bitwarden::check(view, visit, deadline),
            Self::BetterTtv => {
                if baseline {
                    betterttv::prepare(view)?;
                }
                format!("{}{}{}/", betterttv::ORIGIN, betterttv::PATH, visit.route())
            }
            Self::FrankerFaceZ => {
                if baseline {
                    frankerfacez::install(view).map_err(|error| {
                        format!("Install the local FrankerFaceZ fixture: {error}")
                    })?;
                }
                frankerfacez::url(visit)
            }
            Self::RedditEnhancementSuite => {
                return reddit_enhancement_suite::check(view, visit, deadline)
            }
            Self::ReturnYouTubeDislike => {
                if baseline {
                    return_youtube_dislike::prepare(view)?;
                }
                return_youtube_dislike::url(visit)
            }
            Self::SevenTv => {
                if baseline {
                    seventv::prepare(view)?;
                }
                seventv::url(visit)
            }
            Self::DarkReader | Self::UBlockOriginLite => {
                let (path, _) = self.http_fixture().ok_or("Missing HTTP fixture.")?;
                format!("{ORIGIN}{path}{}/", visit.route())
            }
        };
        let timeout = match self {
            Self::ReturnYouTubeDislike => return_youtube_dislike::VISIT_TIMEOUT,
            _ => VISIT_TIMEOUT,
        };
        let deadline = deadline.min(Instant::now() + timeout);
        // SAFETY: View and its callbacks belong to the worker's single UI apartment.
        unsafe { view.core.Navigate(&HSTRING::from(&url)) }
            .map_err(|error| format!("Navigate to the local fixture for {context}: {error}"))?;

        let betterttv_check;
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
            Self::BetterTtv => {
                betterttv_check = betterttv::assertion(visit);
                &betterttv_check
            }
            Self::Bitwarden => unreachable!("Bitwarden performs its own fixture checks"),
            Self::FrankerFaceZ => frankerfacez::check(visit),
            Self::RedditEnhancementSuite => unreachable!("RES performs its own fixture checks"),
            Self::ReturnYouTubeDislike => return_youtube_dislike::check(visit),
            Self::SevenTv => seventv::assertion(visit.active()),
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

/// Serve the selected fixture from memory in this disposable controller.
/// The loopback deny proxy stays in place for all other requests.
fn install_https_fixture<T: AsRef<[u8]>>(
    view: &View,
    filter: &str,
    document: impl Fn(&str) -> Option<T> + 'static,
) -> windows::core::Result<()> {
    let core = &view.core;
    // SAFETY: The environment is read on the same STA as the view.
    let env = unsafe { core.cast::<ICoreWebView2_2>()?.Environment()? };
    let context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
    let filter = HSTRING::from(filter);
    let headers = HSTRING::from(concat!(
        "Content-Type: text/html; charset=utf-8\r\n",
        "Cache-Control: no-store\r\n",
        "X-Content-Type-Options: nosniff\r\n",
        "Referrer-Policy: no-referrer\r\n",
    ));
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let args = args.ok_or(E_POINTER)?;
        // SAFETY: The event is delivered on the same STA as the view and environment.
        unsafe {
            let mut requested_context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            args.ResourceContext(&mut requested_context)?;
            if requested_context != context {
                return Ok(());
            }
            let request = args.Request()?;
            let mut raw_uri = PWSTR::null();
            request.Uri(&mut raw_uri)?;
            let uri = take_pwstr(raw_uri);
            let Some(body) = document(&uri) else {
                return Ok(());
            };
            let mut raw_method = PWSTR::null();
            request.Method(&mut raw_method)?;
            if take_pwstr(raw_method) != "GET" {
                return Ok(());
            }
            let stream = SHCreateMemStream(Some(body.as_ref())).ok_or(E_OUTOFMEMORY)?;
            let response = env.CreateWebResourceResponse(&stream, 200, w!("OK"), &headers)?;
            args.SetResponse(&response)
        }
    }));
    // SAFETY: The fixture is registered before navigation on the view's STA.
    // Closing the disposable controller releases the handler.
    unsafe {
        match core.cast::<ICoreWebView2_22>() {
            Ok(modern) => modern.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &filter,
                context,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            )?,
            Err(error) if error.code() == E_NOINTERFACE => {
                core.AddWebResourceRequestedFilter(&filter, context)?;
            }
            Err(error) => return Err(error),
        }
        let mut token = 0;
        core.add_WebResourceRequested(&handler, &mut token)
    }
}
