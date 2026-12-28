//! Account-free checks against the exact reviewed Bitwarden Chromium package.

use super::{install_https_fixture, Visit};
use engine::extensions::{PageKind, Pages, Panel};
use engine::View;
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;

pub(super) const MANIFEST_SHA256: &str =
    "27d71178a66500c3727bfb0d6f37bd6e150ca202f57c6b6a446d46ddd68a6630";
const ORIGIN: &str = "https://vault.bitwarden.com";
pub(super) const PATH: &str = "/astra-publisher-fixture/bitwarden/";
const VISIT_TIMEOUT: Duration = Duration::from_millis(3_000);
const ABSENCE_WINDOW: Duration = Duration::from_millis(300);
const POPUP_CHECK: &str = include_str!("bitwarden_popup_l563.js");

// No vendor HTML or scripts are served. This fixture uses the publisher's
// default vault origin for its unprivileged install acknowledgment, and a
// marker matching the declaration in the package's content/autofill.css.
pub(super) const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8"><title>Astra Bitwarden fixture</title>
<p id="astra-bitwarden-fixture"><span id="fill-marker" data-bwautofill
 class="com-bitwarden-browser-animated-fill">Marker</span>
 <span id="fill-control" data-bwautofill>Control</span></p>"#;

// The runtime receives only Bitwarden's own installation-check message. The
// fixture never submits an account, reads storage, or fills any form field.
const SAMPLE: &str = r#"
    const fixture = document.getElementById("astra-bitwarden-fixture");
    const marker = document.getElementById("fill-marker");
    const control = document.getElementById("fill-control");
    if (!fixture || !marker || !control) return null;
    if (!fixture.dataset.listening) {
        fixture.dataset.listening = "true";
        window.addEventListener("message", event => {
            if (event.isTrusted && event.source === window && event.origin === location.origin &&
                event.data?.command === "hasBwInstalled") fixture.dataset.acknowledged = "true";
        });
    }
    const acknowledged = fixture.dataset.acknowledged === "true";
    if (!acknowledged) {
        window.postMessage({command: "checkIfBWExtensionInstalled"}, location.origin);
    }
    return [acknowledged, getComputedStyle(marker).display === "inline-block",
            getComputedStyle(control).display === "inline"];
"#;

fn url(visit: Visit) -> String {
    format!("{ORIGIN}{PATH}{}", visit.route())
}

fn document(request: &str) -> Option<&'static str> {
    Visit::ALL
        .iter()
        .any(|&visit| request == url(visit))
        .then_some(PAGE)
}

pub(super) fn check(view: &View, visit: Visit, deadline: Instant) -> Result<(), String> {
    if matches!(visit, Visit::Baseline) {
        install_https_fixture(view, &format!("{ORIGIN}{PATH}*"), document)
            .map_err(|error| format!("Attach the local Bitwarden document: {error}"))?;
    }
    let url = url(visit);
    let deadline = deadline.min(Instant::now() + VISIT_TIMEOUT);
    // SAFETY: This fixture owns the controller and only navigates to an exact
    // intercepted document URL. The loopback proxy denies all outbound traffic.
    unsafe { view.core.Navigate(&HSTRING::from(&url)) }
        .map_err(|error| format!("Navigate to the Bitwarden fixture: {error}"))?;
    let script = HSTRING::from(format!(
        r#"(() => {{
            if (location.href !== "{url}" || document.readyState !== "complete") return null;
            {SAMPLE}
        }})()"#,
    ));
    let mut first_clear_sample = None;
    let mut last_sample = None;
    while Instant::now() < deadline {
        let (sender, receiver) = mpsc::channel();
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let state = status.map_err(|error| error.to_string()).and_then(|()| {
                serde_json::from_str::<Option<[bool; 3]>>(&value)
                    .map_err(|_| "Unexpected Bitwarden fixture response.".to_owned())
            });
            let _ = sender.send(state);
            Ok(())
        }));
        // SAFETY: The script checks the exact fixture URL before probing any DOM.
        unsafe { view.core.ExecuteScript(&script, &handler) }
            .map_err(|error| format!("Read the Bitwarden fixture: {error}"))?;
        if let Some(sample) = super::super::wait(&receiver, deadline, "Bitwarden fixture")?? {
            last_sample = Some(sample);
            let [acknowledged, publisher_style, control_unchanged] = sample;
            if !control_unchanged {
                return Err("The Bitwarden fixture styling control was not inline.".into());
            }
            let passed = if visit.active() {
                acknowledged && publisher_style
            } else {
                if acknowledged || publisher_style {
                    return Err(format!("Unexpected Bitwarden content {}.", visit.label()));
                }
                first_clear_sample
                    .get_or_insert_with(Instant::now)
                    .elapsed()
                    >= ABSENCE_WINDOW
            };
            if passed {
                println!(
                    "Verified Bitwarden vault-page acknowledgment and autofill stylesheet {} ({}) on the local fixture.",
                    visit.label(), if visit.active() { "present" } else { "absent" },
                );
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(35));
    }
    Err(format!(
        "Could not verify Bitwarden content {} (last acknowledgment/style/control sample: {last_sample:?}).",
        visit.label(),
    ))
}

pub(crate) fn check_popup(
    panel: &Panel,
    id: &str,
    pages: &Pages,
    deadline: Instant,
) -> Result<(), String> {
    let url = pages
        .extension_url(id, PageKind::Popup)
        .ok_or("Bitwarden has no reviewed action page.")?;
    let url = serde_json::to_string(&url).map_err(|error| error.to_string())?;
    let deadline = deadline.min(Instant::now() + Duration::from_secs(4));
    for (action, label) in [
        ("open", "open the signed-out server selector"),
        (
            "inspect",
            "show the public Bitwarden US and EU server options",
        ),
    ] {
        let script = HSTRING::from(format!("({POPUP_CHECK})({url}, '{action}')"));
        loop {
            let (sender, receiver) = mpsc::channel();
            let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
                let state = status
                    .map(|()| value == "true")
                    .map_err(|error| error.to_string());
                let _ = sender.send(state);
                Ok(())
            }));
            panel
                .execute_diagnostic_script(&script, &handler)
                .map_err(|error| format!("Could not {label}: {error}"))?;
            if super::super::wait(&receiver, deadline, label)?? {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("Bitwarden did not {label} before the deadline."));
            }
            thread::sleep(Duration::from_millis(35));
        }
    }
    println!("Verified Bitwarden's signed-out popup opened its server selector with US and EU options in the disposable profile.");
    Ok(())
}
