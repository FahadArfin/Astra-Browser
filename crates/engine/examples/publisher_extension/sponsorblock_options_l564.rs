//! Exercise the reviewed SponsorBlock 6.1.7 package in the disposable worker.

use engine::extensions::{PageKind, Pages, Panel};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;

const MANIFEST_SHA256: &str = "93bb0ba1badb5443eafbf2a133d241a1e4bc0b91f9c535b848633f42b3c7a8d3";
const FIXTURE: &str = include_str!("sponsorblock_options_l564.js");

pub(super) fn validate_manifest(digest: &str) -> Result<(), String> {
    if !digest.eq_ignore_ascii_case(MANIFEST_SHA256) {
        return Err("The options check requires the reviewed SponsorBlock 6.1.7 manifest.".into());
    }
    Ok(())
}

pub(super) fn check(
    panel: Panel,
    id: &str,
    pages: &Pages,
    reopen: impl FnOnce(Instant) -> Result<Panel, String>,
    deadline: Instant,
) -> Result<(), String> {
    let url = pages
        .extension_url(id, PageKind::Options)
        .ok_or("SponsorBlock has no reviewed options page.")?;
    let deadline = deadline.min(Instant::now() + Duration::from_millis(3_500));
    let url = serde_json::to_string(&url).map_err(|error| error.to_string())?;
    poll(
        &panel,
        &url,
        "select-manual",
        "change the Sponsor skip setting",
        deadline,
    )?;
    poll(
        &panel,
        &url,
        "saved",
        "read the saved Sponsor skip setting",
        deadline,
    )?;

    // A new dedicated controller requires the publisher to rebuild its options
    // UI from profile storage. The first controller has already been closed.
    drop(panel);
    let panel = reopen(deadline)?;
    poll(
        &panel,
        &url,
        "restored",
        "restore the Sponsor skip setting after reopening options",
        deadline,
    )?;
    println!("Verified SponsorBlock changed the Sponsor category from automatic to manual skipping and restored the selection after reopening options.");
    Ok(())
}

fn poll(
    panel: &Panel,
    url: &str,
    operation: &str,
    detail: &str,
    deadline: Instant,
) -> Result<(), String> {
    let script = HSTRING::from(format!("({FIXTURE})({url}, '{operation}')"));
    while Instant::now() < deadline {
        let (tx, rx) = mpsc::channel();
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let _ = tx.send(status.is_ok() && value == "true");
            Ok(())
        }));
        panel
            .execute_diagnostic_script(&script, &handler)
            .map_err(|error| format!("Could not {detail}: {error}"))?;
        if super::wait(&rx, deadline, detail)? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Err(format!(
        "SponsorBlock did not {detail} before the deadline."
    ))
}
