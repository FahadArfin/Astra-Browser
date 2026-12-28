//! Opt-in RES verification on one signed-out public Old Reddit listing.

use super::{
    content::{change_reddit_module_setting, poll_reddit, send_reddit_key},
    wait, Visit,
};
use engine::extensions::{PageKind, Pages, Panel};
use engine::View;
use serde::Deserialize;
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream, ToSocketAddrs},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use webview2_com::{
    take_pwstr, ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::*,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    WebResourceRequestedEventHandler,
};
use windows::{
    core::{w, Interface, BOOL, HSTRING, PWSTR},
    Win32::{
        Foundation::{E_POINTER, RECT},
        System::Com::IStream,
    },
};

const URL: &str = "https://old.reddit.com/r/rust/";
const MODERN_URL: &str = "https://www.reddit.com/r/rust/";
const MAX_TUNNELS: usize = 16;
const LOAD_TIMEOUT: Duration = Duration::from_secs(5);
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(3);
const SNAPSHOT: &str = include_str!("reddit_public_l570.js");

/// The loopback proxy recognizes only Chromium's CONNECT to the fixed TLS
/// destination. HTTPS is still established and checked by WebView2.
#[derive(Default)]
pub(super) struct PublicTunnels {
    active: Vec<JoinHandle<()>>,
}

#[derive(Clone, Copy)]
pub(super) enum Site {
    Old,
    Modern,
}

impl Site {
    fn authority(self) -> &'static str {
        match self {
            Self::Old => "old.reddit.com",
            Self::Modern => "www.reddit.com",
        }
    }
}

impl PublicTunnels {
    pub(super) fn read_request(client: &mut TcpStream, buffer: &mut [u8]) -> io::Result<usize> {
        let deadline = Instant::now() + Duration::from_millis(60);
        let mut size = 0;
        while size < buffer.len() && Instant::now() < deadline {
            let read = client.read(&mut buffer[size..])?;
            if read == 0 {
                break;
            }
            size += read;
            if buffer[..size].ends_with(b"\r\n\r\n") {
                break;
            }
        }
        Ok(size)
    }

    pub(super) fn permits(site: Site, request: &[u8]) -> bool {
        let prefix = match site {
            Site::Old => b"CONNECT old.reddit.com:443 HTTP/1.1\r\n",
            Site::Modern => b"CONNECT www.reddit.com:443 HTTP/1.1\r\n",
        };
        request.starts_with(prefix) && request.ends_with(b"\r\n\r\n")
    }

    pub(super) fn open(&mut self, site: Site, client: TcpStream) {
        self.active.retain(|handle| !handle.is_finished());
        if self.active.len() < MAX_TUNNELS {
            self.active.push(thread::spawn(move || {
                let _ = tunnel(site, client);
            }));
        }
    }
}

fn tunnel(site: Site, mut client: TcpStream) -> io::Result<()> {
    let upstream = (site.authority(), 443)
        .to_socket_addrs()?
        .take(4)
        .find_map(|address| TcpStream::connect_timeout(&address, Duration::from_secs(1)).ok())
        .ok_or_else(|| io::Error::other("Could not reach the fixed Reddit origin"))?;
    let timeout = Some(LOAD_TIMEOUT);
    for stream in [&client, &upstream] {
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
    }
    client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    thread::scope(|scope| {
        scope.spawn(|| relay(&client, &upstream));
        relay(&upstream, &client);
    });
    Ok(())
}

fn relay(mut from: &TcpStream, mut to: &TcpStream) {
    let _ = io::copy(&mut from, &mut to);
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}

pub(super) fn prepare(view: &View) -> Result<(), String> {
    prepare_controller(view, None)
        .map_err(|error| format!("Prepare the signed-out Old Reddit controller: {error}"))
}

pub(super) struct RedirectProbe {
    attempts: mpsc::Receiver<()>,
}

impl RedirectProbe {
    pub(super) fn prepare(view: &View) -> Result<Self, String> {
        let (attempt, attempts) = mpsc::channel();
        prepare_controller(view, Some(attempt))
            .map_err(|error| format!("Prepare the public Reddit redirect probe: {error}"))?;
        Ok(Self { attempts })
    }

    pub(super) fn check_unredirected(
        &self,
        view: &View,
        label: &str,
        deadline: Instant,
    ) -> Result<(), String> {
        navigate(
            view,
            MODERN_URL,
            deadline.min(Instant::now() + LOAD_TIMEOUT),
        )?;
        let script = format!(
            r#"(() => {{
                const timing = performance.getEntriesByType("navigation")[0];
                return location.href === "{MODERN_URL}" && document.readyState === "complete" &&
                    timing?.domComplete > 0 && performance.now() - timing.domComplete >= 500 &&
                    !!document.querySelector("shreddit-app shreddit-post") &&
                    !!document.querySelector('#login-button, header a[href^="/login"]');
            }})()"#
        );
        poll_reddit(
            &script,
            "verify the signed-out modern Reddit listing",
            deadline,
            |source, handler| {
                // SAFETY: The controller belongs to this diagnostic STA and the
                // observer reads only anonymous listing markers at the exact URL.
                unsafe { view.core.ExecuteScript(source, handler) }
            },
        )?;
        if self.attempts.try_recv().is_ok() {
            return Err(
                "Old Reddit navigation was attempted with the redirect setting off.".into(),
            );
        }
        println!("Verified the signed-out modern Reddit listing {label}.");
        Ok(())
    }

    pub(super) fn check_options(
        &self,
        view: &View,
        panel: Panel,
        id: &str,
        pages: &Pages,
        reopen: impl FnOnce(Instant) -> Result<Panel, String>,
        deadline: Instant,
    ) -> Result<(), String> {
        const MODULE: &str = "oldRedditRedirect";
        let url = pages
            .extension_url(id, PageKind::Options)
            .ok_or("RES has no reviewed options page.")?;
        let url = serde_json::to_string(&url).map_err(|error| error.to_string())?;
        change_reddit_module_setting(&panel, &url, MODULE, false, deadline)?;
        drop(panel);

        // SAFETY: The normal public source is fixed. The starting guard
        // cancels the candidate target before any Old Reddit request.
        unsafe { view.core.Navigate(&HSTRING::from(MODERN_URL)) }.map_err(|error| {
            format!("Load the public source with the RES redirect enabled: {error}")
        })?;
        wait(
            &self.attempts,
            deadline.min(Instant::now() + LOAD_TIMEOUT),
            "RES Old Reddit navigation attempt",
        )?;
        println!(
            "Verified the RES 5.26.3 Old Reddit navigation attempt on the public modern listing."
        );

        let panel = reopen(deadline.min(Instant::now() + OBSERVE_TIMEOUT))?;
        change_reddit_module_setting(&panel, &url, MODULE, true, deadline)?;
        drop(panel);
        self.check_unredirected(view, "after restoring the RES redirect setting", deadline)
    }
}

fn prepare_controller(
    view: &View,
    redirect_attempt: Option<mpsc::Sender<()>>,
) -> windows::core::Result<()> {
    let core = &view.core;
    let modern = redirect_attempt.is_some();
    let expected = if modern { MODERN_URL } else { URL };
    let filter = if modern {
        w!("https://www.reddit.com/*")
    } else {
        w!("https://old.reddit.com/*")
    };
    // SAFETY: All event registration and handling occurs on this view's STA.
    unsafe {
        view.controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: 850,
            bottom: 630,
        })?;
        let mut token = 0;
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let mut uri = PWSTR::null();
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if uri != expected {
                    args.SetCancel(true)?;
                    let mut redirected = BOOL::default();
                    args.IsRedirected(&mut redirected)?;
                    if let Some(attempt) = &redirect_attempt {
                        if !redirected.as_bool() && uri == URL {
                            let _ = attempt.send(());
                        }
                        return Ok(());
                    }
                    if redirected.as_bool() {
                        let target = uri.split(['?', '#']).next();
                        match target {
                            Some(
                                "https://old.reddit.com/login" | "https://old.reddit.com/login/",
                            ) => {
                                eprintln!("Old Reddit redirected the public listing to sign-in.");
                            }
                            _ => {
                                eprintln!(
                                    "Old Reddit redirected outside the fixed public listing."
                                );
                            }
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let environment = core.cast::<ICoreWebView2_2>()?.Environment()?;
        core.cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                filter,
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let mut method = PWSTR::null();
                args.Request()?.Method(&mut method)?;
                if !matches!(take_pwstr(method).as_str(), "GET" | "HEAD") {
                    let blocked = environment.CreateWebResourceResponse(
                        None::<&IStream>,
                        403,
                        w!("Forbidden"),
                        w!("Content-Length: 0"),
                    )?;
                    args.SetResponse(&blocked)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

pub(super) fn check(
    view: &View,
    visit: Visit,
    extension_id: Option<&str>,
    deadline: Instant,
) -> Result<(), String> {
    let label = visit.label();
    navigate(view, URL, deadline.min(Instant::now() + LOAD_TIMEOUT))
        .map_err(|error| format!("Public Old Reddit {label}: {error}"))?;
    let args = serde_json::json!([URL, extension_id]);
    let script = HSTRING::from(format!("({SNAPSHOT})(...{args})"));
    let active = visit.active();
    let ready = observe(view, &script, deadline, |state| {
        state.listing
            && if active {
                state.publisher_match
                    && state.navbar
                    && state.selected.is_some()
                    && state.page_focused
            } else {
                state.settled && !state.version_present && !state.navbar && !state.selection_present
            }
    });
    let ready = ready.map_err(|error| format!("Public Old Reddit {label}: {error}"))?;
    if let Some(initial) = ready.selected {
        send_reddit_key(view, 'j', deadline)?;
        observe(view, &script, deadline, |state| {
            state.listing
                && state.publisher_match
                && state.page_focused
                && state.selected.is_some_and(|index| index > initial)
        })
        .map_err(|error| format!("RES J did not select a later public post {label}: {error}"))?;
        send_reddit_key(view, 'k', deadline)?;
        observe(view, &script, deadline, |state| {
            state.listing && state.publisher_match && state.selected == Some(initial)
        })
        .map_err(|error| format!("RES K did not restore the first selection {label}: {error}"))?;
        println!("Verified RES 5.26.3 navbar and J/K on signed-out Old Reddit {label}.");
    } else {
        println!("Verified signed-out Old Reddit listing without RES markers {label}.");
    }
    Ok(())
}

fn navigate(view: &View, url: &str, deadline: Instant) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let handler = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
        let status = (|| {
            let args = args.ok_or(E_POINTER)?;
            let mut success = BOOL::default();
            let mut http_status = 0;
            let mut network = COREWEBVIEW2_WEB_ERROR_STATUS::default();
            // SAFETY: The event and its queried interface are live on the callback
            // STA, and all output pointers refer to initialized local values.
            unsafe {
                args.IsSuccess(&mut success)?;
                args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()?
                    .HttpStatusCode(&mut http_status)?;
                if !success.as_bool() {
                    args.WebErrorStatus(&mut network)?;
                }
            }
            Ok::<_, windows::core::Error>((success.as_bool(), http_status, network.0))
        })();
        let _ = tx.send(status);
        Ok(())
    }));
    let mut token = 0;
    let target = HSTRING::from(url);
    // SAFETY: The handler is attached to this owned view just for the fixed
    // public navigation and removed before returning to the lifecycle.
    unsafe { view.core.add_NavigationCompleted(&handler, &mut token) }
        .map_err(|error| format!("Observe public navigation: {error}"))?;
    let result = unsafe { view.core.Navigate(&target) }
        .map_err(|error| format!("Start the public navigation: {error}"))
        .and_then(|()| wait(&rx, deadline, "public Old Reddit navigation"));
    unsafe { view.core.remove_NavigationCompleted(token) }
        .map_err(|error| format!("Detach the navigation observer: {error}"))?;
    let (success, status, network) =
        result?.map_err(|error| format!("Read public navigation result: {error}"))?;
    if status == 0 && network == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0 {
        return Err("Public listing navigation was canceled before a document loaded.".into());
    }
    if !success || status != 200 {
        return Err(format!(
            "Public listing unavailable (HTTP {status}, WebView2 status {network})."
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Snapshot {
    listing: bool,
    settled: bool,
    publisher_match: bool,
    version_present: bool,
    navbar: bool,
    selection_present: bool,
    selected: Option<usize>,
    page_focused: bool,
}

fn observe(
    view: &View,
    script: &HSTRING,
    deadline: Instant,
    accepts: impl Fn(&Snapshot) -> bool,
) -> Result<Snapshot, String> {
    let deadline = deadline.min(Instant::now() + OBSERVE_TIMEOUT);
    let mut listing_observed = false;
    while Instant::now() < deadline {
        let (tx, rx) = mpsc::channel();
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let _ = tx.send(status.map(|()| value));
            Ok(())
        }));
        // SAFETY: The script checks the exact URL and returns aggregate DOM
        // state only. The disposable controller belongs to this STA.
        unsafe { view.core.ExecuteScript(script, &handler) }
            .map_err(|error| format!("Inspect the signed-out listing: {error}"))?;
        let value = wait(&rx, deadline, "signed-out listing observation")?
            .map_err(|error| format!("Inspect the signed-out listing: {error}"))?;
        if let Ok(state) = serde_json::from_str::<Snapshot>(&value) {
            listing_observed |= state.listing;
            if accepts(&state) {
                return Ok(state);
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    if listing_observed {
        Err("The expected RES state did not appear on the signed-out listing.".into())
    } else {
        Err("The signed-out listing structure was unavailable.".into())
    }
}
