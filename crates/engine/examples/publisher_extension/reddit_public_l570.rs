//! Opt-in RES verification on one signed-out public Old Reddit listing.

use super::{content::send_reddit_key, wait, Visit};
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
const DESTINATION: (&str, u16) = ("old.reddit.com", 443);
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

    pub(super) fn permits(request: &[u8]) -> bool {
        request.starts_with(b"CONNECT old.reddit.com:443 HTTP/1.1\r\n")
            && request.ends_with(b"\r\n\r\n")
    }

    pub(super) fn open(&mut self, client: TcpStream) {
        self.active.retain(|handle| !handle.is_finished());
        if self.active.len() < MAX_TUNNELS {
            self.active.push(thread::spawn(move || {
                let _ = tunnel(client);
            }));
        }
    }
}

fn tunnel(mut client: TcpStream) -> io::Result<()> {
    let upstream = DESTINATION
        .to_socket_addrs()?
        .take(4)
        .find_map(|address| TcpStream::connect_timeout(&address, Duration::from_secs(1)).ok())
        .ok_or_else(|| io::Error::other("Could not reach Old Reddit"))?;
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
    prepare_controller(view)
        .map_err(|error| format!("Prepare the signed-out Old Reddit controller: {error}"))
}

fn prepare_controller(view: &View) -> windows::core::Result<()> {
    let core = &view.core;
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
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                let args = args.ok_or(E_POINTER)?;
                let mut uri = PWSTR::null();
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if uri != URL {
                    args.SetCancel(true)?;
                    let mut redirected = BOOL::default();
                    args.IsRedirected(&mut redirected)?;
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
                w!("https://old.reddit.com/*"),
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
    navigate(view, deadline.min(Instant::now() + LOAD_TIMEOUT))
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

fn navigate(view: &View, deadline: Instant) -> Result<(), String> {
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
    let target = HSTRING::from(URL);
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
