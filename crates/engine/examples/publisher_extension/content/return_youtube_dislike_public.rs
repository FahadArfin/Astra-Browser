//! Verify publisher rendering with one real, read-only provider response.

use super::{install_https_fixture, size_fixture, WATCH};
use engine::View;
use std::{
    cell::Cell,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    rc::Rc,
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
        Foundation::{E_OUTOFMEMORY, E_POINTER},
        UI::Shell::SHCreateMemStream,
    },
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

// https://www.returnyoutubedislike.com/docs/fetching
const VIDEO_ID: &str = "kxOuG8jMIgI";
const WATCH_URL: &str = "https://www.youtube.com/watch?v=kxOuG8jMIgI&astra-ryd-fixture=public";
const VOTES_URL: &str = "https://returnyoutubedislikeapi.com/votes?videoId=kxOuG8jMIgI";
const BODY_LIMIT: u64 = 8 * 1024;

fn fetch() -> Result<(Vec<u8>, u64), String> {
    let mut system = [0; 260];
    // SAFETY: The writable buffer stays valid for the call.
    let size = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    if size == 0 || size >= system.len() {
        return Err("Could not locate the Windows system curl client.".into());
    }
    let curl = PathBuf::from(String::from_utf16_lossy(&system[..size])).join("curl.exe");
    let mut client = Command::new(curl)
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--connect-timeout",
            "4",
            "--max-time",
            "8",
            "--max-filesize",
            "8192",
            "--header",
            "Accept: application/json",
            VOTES_URL,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Start the Windows system curl client: {error}"))?;
    let mut body = Vec::new();
    let read = client
        .stdout
        .take()
        .expect("piped stdout")
        .take(BODY_LIMIT + 1)
        .read_to_end(&mut body);
    if read.is_err() || body.len() as u64 > BODY_LIMIT {
        let _ = client.kill();
    }
    let status = client
        .wait()
        .map_err(|error| format!("Wait for the public estimate: {error}"))?;
    if !status.success() || read.is_err() || body.len() as u64 > BODY_LIMIT {
        return Err(format!(
            "Could not read the live provider response ({status})."
        ));
    }
    let data: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| "The live provider response was invalid JSON.")?;
    let count = data["dislikes"]
        .as_u64()
        .filter(|count| (1..=9_007_199_254_740_991).contains(count))
        .ok_or("The live provider response lacked a usable dislike estimate.")?;
    if data["id"].as_str() != Some(VIDEO_ID) || data["deleted"].as_bool() != Some(false) {
        return Err("The live provider response did not match the public example video.".into());
    }
    Ok((body, count))
}

fn provide_snapshot(view: &View, body: Vec<u8>) -> windows::core::Result<Rc<Cell<bool>>> {
    let core = &view.core;
    let filter = HSTRING::from(VOTES_URL);
    let context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
    let served = Rc::new(Cell::new(false));
    let observed = served.clone();
    // SAFETY: The environment and handler stay on the disposable view's STA.
    let env = unsafe { core.cast::<ICoreWebView2_2>()?.Environment()? };
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let args = args.ok_or(E_POINTER)?;
        // SAFETY: WebView2 delivers the request on the same STA.
        unsafe {
            let request = args.Request()?;
            let mut method = PWSTR::null();
            request.Method(&mut method)?;
            if take_pwstr(method) != "GET" {
                return Ok(());
            }
            let mut uri = PWSTR::null();
            request.Uri(&mut uri)?;
            if take_pwstr(uri) != VOTES_URL {
                return Ok(());
            }
            let stream = SHCreateMemStream(Some(&body)).ok_or(E_OUTOFMEMORY)?;
            let response = env.CreateWebResourceResponse(
                &stream,
                200,
                w!("OK"),
                w!("Content-Type: application/json\r\nAccess-Control-Allow-Origin: https://www.youtube.com\r\nCache-Control: no-store\r\n"),
            )?;
            args.SetResponse(&response)?;
            observed.set(true);
            Ok(())
        }
    }));
    // SAFETY: The filters and callback are registered before fixture navigation.
    unsafe {
        core.cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                &filter,
                context,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            )?;
        let mut token = 0;
        core.add_WebResourceRequested(&handler, &mut token)?;
    }
    Ok(served)
}

pub(crate) fn check(view: &View, deadline: Instant) -> Result<(), String> {
    // The extension and all WebView2 requests remain behind the deny proxy.
    // Only this fixed, cookie-free GET leaves the disposable worker.
    println!("Public estimate enabled. Return YouTube Dislike receives the public example video ID and network IP for one GET.");
    let (response, count) = fetch()?;
    let markup = WATCH
        .replace("AstRaTest01", VIDEO_ID)
        .replace("<!doctype html>", "<!doctype html><html lang=\"en\">");
    size_fixture(view)?;
    install_https_fixture(view, WATCH_URL, move |uri| {
        (uri == WATCH_URL).then(|| markup.clone())
    })
    .map_err(|error| format!("Register the public-video fixture: {error}"))?;
    let served = provide_snapshot(view, response).map_err(|error| {
        format!("Register the live response for the publisher fixture: {error}")
    })?;
    let url = HSTRING::from(WATCH_URL);
    // SAFETY: Navigation and fixture inspection run on the view's STA.
    unsafe { view.core.Navigate(&url) }
        .map_err(|error| format!("Navigate to the public-video fixture: {error}"))?;
    let script = HSTRING::from(format!(
        r##"(() => {{
            if (location.href !== "{WATCH_URL}" || document.readyState !== "complete") return false;
            const label = document.querySelector("dislike-button-view-model #dislike-count");
            const expected = new Intl.NumberFormat("en", {{ notation: "compact" }}).format({count});
            return label?.textContent.trim() === expected && label.getBoundingClientRect().width > 0 &&
                document.querySelector("#native-likes")?.textContent === "24" &&
                Array.from(document.querySelectorAll("button[aria-pressed]")).every(
                    button => button.getAttribute("aria-pressed") === "false");
        }})()"##
    ));
    let deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    while Instant::now() < deadline {
        let (tx, rx) = mpsc::channel();
        let result = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let _ = tx.send(status.is_ok() && value == "true");
            Ok(())
        }));
        unsafe { view.core.ExecuteScript(&script, &result) }
            .map_err(|error| format!("Read the publisher's public estimate label: {error}"))?;
        if super::super::super::wait(&rx, deadline, "publisher estimate label")? && served.get() {
            println!("Verified the publisher rendered the live estimate of {count} dislikes as a compact label on the disposable fixture.");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Err("The publisher did not render the fetched public estimate on the fixture.".into())
}
