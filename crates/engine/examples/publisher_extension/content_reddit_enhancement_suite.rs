//! Exercise the reviewed RES build with a local Old Reddit document and options panel.

use super::{install_https_fixture, payload, Visit};
use engine::{
    extensions::{PageKind, Pages, Panel},
    View,
};
use serde_json::json;
use std::{
    fs::File,
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2ExecuteScriptCompletedHandler,
};
use windows::{
    core::{w, Result as WinResult, HSTRING, PCWSTR},
    Win32::Foundation::RECT,
};

pub(super) const MANIFEST_SHA256: &str =
    "5c14cac4d0196bf7ae0dea601413be5895439e9586ef17b06aa76cfc6c73df89";
const PAYLOAD_SHA256: &str = "6a0b1d5c10f7b5f4117fb8d01af32f7a341953564d5c765bf47ae2641e270214";
const ROOT: &str = "https://old.reddit.com/r/astra_extension_fixture/";
const FILTER: &str = "https://old.reddit.com/r/astra_extension_fixture/*";
const KEYBOARD_OFF: &str = "keyboard-off";
const KEYBOARD_OFF_AFTER_RESTART: &str = "keyboard-off-after-restart";
const KEYBOARD_RESTORED: &str = "keyboard-restored";
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

// RES identifies Old Reddit from the xmlns attribute. These two inert posts
// are original markup, and the page records only the fixture's trusted keys.
const PAGE: &str = r##"<!doctype html>
<html lang="en" xmlns="http://www.w3.org/1999/xhtml">
<head>
<meta charset="utf-8"><title>Astra Reddit Enhancement Suite fixture</title>
<style>
#header-bottom-right { position: relative; top: 2px; }
.entry { min-height: 40px; }
</style>
</head>
<body class="listing-page">
<header id="header"><div id="header-bottom-right">Fixture navigation</div></header>
<main id="fixture" class="content" role="main">
<label>Fixture search <input id="fixture-input" type="text"></label>
<div id="siteTable" class="sitetable linklisting">
<div id="fixture-first" class="thing link id-t3_astra1" data-fullname="t3_astra1">
<div class="entry"><p class="title"><a class="title" href="#first">First fixture post</a></p></div>
</div>
<div id="fixture-second" class="thing link id-t3_astra2" data-fullname="t3_astra2">
<div class="entry"><p class="title"><a class="title" href="#second">Second fixture post</a></p></div>
</div>
</div>
</main>
<script>
window.addEventListener("keydown", event => {
    if (event.isTrusted && (event.key === "j" || event.key === "k")) {
        document.getElementById("fixture").dataset.capturedKey = event.key;
    }
}, true);
document.addEventListener("keydown", event => {
    if (!event.isTrusted || (event.key !== "j" && event.key !== "k")) return;
    const fixture = document.getElementById("fixture");
    fixture.dataset.key = event.key;
    fixture.dataset.handled = String(event.defaultPrevented);
});
</script>
</body>
</html>"##;

const NAVBAR: &str = r##"const nav = document.getElementById("header-bottom-right");
    const version = document.getElementById("RESConsoleVersion");
    return version?.textContent === "5.26.3" &&
        /^[a-p]{32}$/.test(version.dataset.id) &&
        !!nav?.closest(".res-navTop") && getComputedStyle(nav).top === "19px";"##;
const PLAIN_NAVBAR: &str = r##"const nav = document.getElementById("header-bottom-right");
    const navLoad = performance.getEntriesByType("navigation")[0];
    return navLoad?.domComplete > 0 && performance.now() - navLoad.domComplete >= 300 &&
        !document.getElementById("RESConsoleVersion") &&
        !!nav && !nav.closest(".res-navTop") && getComputedStyle(nav).top === "2px";"##;
const FIRST_SELECTED: &str = r##"const entries = fixture.querySelectorAll("#siteTable > .thing.res-selected");
    return entries.length === 1 && entries[0].id === "fixture-first";"##;

pub(super) fn pin_package(folder: &Path) -> Result<Vec<File>, String> {
    // Canonical file listing from the exact chrome.zip pinned in publisher_packages.py.
    payload::pin(folder, PAYLOAD_SHA256, 24 * 1024 * 1024, 24)
        .map_err(|error| format!("Review Reddit Enhancement Suite 5.26.3 payload: {error}"))
}

fn document(uri: &str) -> Option<&'static str> {
    let phase = uri.strip_prefix(ROOT)?.strip_prefix("?phase=")?;
    (matches!(
        phase,
        KEYBOARD_OFF | KEYBOARD_OFF_AFTER_RESTART | KEYBOARD_RESTORED
    ) || Visit::ALL.into_iter().any(|visit| visit.route() == phase))
    .then_some(PAGE)
}

pub(in super::super) fn prepare(view: &View) -> Result<(), String> {
    install_https_fixture(view, FILTER, document)
        .map_err(|error| format!("Serve the local RES fixture: {error}"))?;
    // Set a viewport for selection and drawing while the parent window
    // remains hidden. All calls belong to the disposable worker's STA.
    unsafe {
        view.controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: 600,
            bottom: 400,
        })
    }
    .map_err(|error| format!("Size the local RES fixture: {error}"))?;
    Ok(())
}

pub(super) fn check(view: &View, visit: Visit, deadline: Instant) -> Result<(), String> {
    if matches!(visit, Visit::Baseline) {
        prepare(view)?;
    }
    if visit.active() {
        load_fixture(view, visit.route(), NAVBAR, deadline)?;
        verify_selection(view, visit.route(), true, deadline)?;
    } else {
        load_fixture(view, visit.route(), PLAIN_NAVBAR, deadline)?;
    }
    println!(
        "Verified RES navbar {} on the local fixture.",
        visit.label()
    );
    Ok(())
}

fn load_fixture(view: &View, phase: &str, check: &str, deadline: Instant) -> Result<(), String> {
    let url = HSTRING::from(format!("{ROOT}?phase={phase}"));
    // SAFETY: Every navigation is a fixed URL with a registered local document.
    unsafe { view.core.Navigate(&url) }
        .map_err(|error| format!("Open the local RES fixture: {error}"))?;
    poll_page(view, phase, check, "verify the local RES navbar", deadline)
}

fn verify_selection(
    view: &View,
    phase: &str,
    enabled: bool,
    deadline: Instant,
) -> Result<(), String> {
    poll_page(
        view,
        phase,
        FIRST_SELECTED,
        "find the first RES selection",
        deadline,
    )?;
    send_key(view, 'j', deadline)?;
    let (expected_id, handled) = if enabled {
        ("fixture-second", "true")
    } else {
        ("fixture-first", "false")
    };
    let selection_check = format!(
        r##"return fixture.dataset.key === "j" && fixture.dataset.handled === "{handled}" &&
            fixture.querySelector("#siteTable > .thing.res-selected")?.id === "{expected_id}";"##,
    );
    poll_page(
        view,
        phase,
        &selection_check,
        "observe the RES J shortcut",
        deadline,
    )?;
    if enabled {
        send_key(view, 'k', deadline)?;
        poll_page(
            view,
            phase,
            r##"if (fixture.dataset.key !== "k" || fixture.dataset.handled !== "true") return false;
               const field = document.getElementById("fixture-input");
               if (!fixture.querySelector("#fixture-first.res-selected")) return false;
               field.focus();
               return document.activeElement === field;"##,
            "observe the RES K shortcut and focus the fixture field",
            deadline,
        )?;
        send_key(view, 'j', deadline)?;
        poll_page(
            view,
            phase,
            r##"return fixture.dataset.key === "j" && fixture.dataset.handled === "false" &&
                document.getElementById("fixture-input").value === "j" &&
                !!fixture.querySelector("#fixture-first.res-selected");"##,
            "type J without changing the RES selection",
            deadline,
        )?;
        println!("Verified RES J/K selection and preserved text input ({phase}).");
    }
    Ok(())
}

pub(in super::super) fn send_key(view: &View, key: char, deadline: Instant) -> Result<(), String> {
    let upper = key.to_ascii_uppercase();
    for kind in ["keyDown", "keyUp"] {
        let mut args = json!({
            "type": kind,
            "key": key,
            "code": format!("Key{upper}"),
            "windowsVirtualKeyCode": u32::from(upper),
        });
        if kind == "keyDown" {
            args["text"] = json!(key);
            args["unmodifiedText"] = json!(key);
        }
        call_protocol(
            view,
            w!("Input.dispatchKeyEvent"),
            &HSTRING::from(args.to_string()),
            "deliver the RES diagnostic key",
            deadline,
        )?;
    }
    Ok(())
}

fn call_protocol(
    view: &View,
    method: PCWSTR,
    args: &HSTRING,
    operation: &str,
    deadline: Instant,
) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let completed =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
            let _ = tx.send(status);
            Ok(())
        }));
    // SAFETY: This worker alone owns the diagnostic controller on this STA.
    unsafe {
        view.core
            .CallDevToolsProtocolMethod(method, args, &completed)
    }
    .map_err(|error| format!("Could not {operation}: {error}"))?;
    super::super::wait(&rx, deadline, operation)?
        .map_err(|error| format!("Could not {operation}: {error}"))
}

pub(in super::super) fn check_options(
    view: &View,
    panel: Panel,
    id: &str,
    pages: &Pages,
    reopen: impl FnOnce(Instant) -> Result<Panel, String>,
    deadline: Instant,
) -> Result<(), String> {
    let url = options_url(id, pages)?;
    change_module_setting(&panel, &url, "keyboardNav", true, deadline)?;
    drop(panel);

    load_fixture(view, KEYBOARD_OFF, NAVBAR, deadline)?;
    verify_selection(view, KEYBOARD_OFF, false, deadline)?;
    println!("Verified RES options disabled the J shortcut on a fresh document.");

    let panel = reopen(deadline.min(Instant::now() + CHECK_TIMEOUT))?;
    change_module_setting(&panel, &url, "keyboardNav", false, deadline)?;
    drop(panel);
    load_fixture(view, KEYBOARD_RESTORED, NAVBAR, deadline)?;
    verify_selection(view, KEYBOARD_RESTORED, true, deadline)?;
    println!(
        "Verified RES reopened with keyboard navigation disabled and restored it from options."
    );
    Ok(())
}

fn options_url(id: &str, pages: &Pages) -> Result<String, String> {
    let url = pages
        .extension_url(id, PageKind::Options)
        .ok_or("RES has no reviewed options page.")?;
    serde_json::to_string(&url).map_err(|error| error.to_string())
}

pub(in super::super) fn disable_keyboard_for_restart(
    view: &View,
    panel: Panel,
    id: &str,
    pages: &Pages,
    deadline: Instant,
) -> Result<(), String> {
    let url = options_url(id, pages)?;
    change_module_setting(&panel, &url, "keyboardNav", true, deadline)?;
    drop(panel);
    check_keyboard_fixture(view, KEYBOARD_OFF, id, false, deadline)?;
    println!("Verified RES saved keyboard navigation off and left J unhandled before shutdown.");
    Ok(())
}

pub(in super::super) fn verify_keyboard_disabled_after_restart(
    view: &View,
    id: &str,
    deadline: Instant,
) -> Result<(), String> {
    // Keep the controller active while its native owner stays hidden.
    // SAFETY: The resumed worker owns both the fixed fixture and the controller on this STA.
    unsafe { view.controller.SetIsVisible(true) }
        .map_err(|error| format!("Activate the resumed RES fixture controller: {error}"))?;
    check_keyboard_fixture(view, KEYBOARD_OFF_AFTER_RESTART, id, false, deadline)?;
    println!("Verified RES left J unhandled on the fixture after restart.");
    Ok(())
}

pub(in super::super) fn restore_keyboard_after_restart(
    view: &View,
    panel: Panel,
    id: &str,
    pages: &Pages,
    deadline: Instant,
) -> Result<(), String> {
    let url = options_url(id, pages)?;
    select_module_setting(&panel, &url, "keyboardNav", deadline)?;
    read_module_setting(&panel, &url, "keyboardNav", false, deadline)?;
    println!("Verified RES reopened with keyboard navigation off in its options and storage.");
    change_module_setting(&panel, &url, "keyboardNav", false, deadline)?;
    drop(panel);
    check_keyboard_fixture(view, KEYBOARD_RESTORED, id, true, deadline)?;
    println!("Verified RES restored keyboard navigation through its options after restart.");
    Ok(())
}

fn check_keyboard_fixture(
    view: &View,
    phase: &str,
    id: &str,
    enabled: bool,
    deadline: Instant,
) -> Result<(), String> {
    let id = serde_json::to_string(id).map_err(|error| error.to_string())?;
    let check = format!(
        r#"return document.getElementById("RESConsoleVersion")?.dataset.id === {id} &&
            (() => {{ {NAVBAR} }})();"#,
    );
    load_fixture(view, phase, &check, deadline)?;
    if matches!(phase, KEYBOARD_OFF_AFTER_RESTART | KEYBOARD_RESTORED) {
        // Scope focus emulation to the committed local fixture and avoid desktop focus changes.
        call_protocol(
            view,
            w!("Emulation.setFocusEmulationEnabled"),
            &HSTRING::from(r#"{"enabled":true}"#),
            "enable focus emulation for the RES keyboard fixture",
            deadline,
        )?;
    }
    verify_selection(view, phase, enabled, deadline).map_err(|error| {
        let state = keyboard_fixture_state(view, phase, deadline);
        format!("RES {phase}: {error} Fixture state: {state}")
    })
}

fn keyboard_fixture_state(view: &View, phase: &str, deadline: Instant) -> String {
    let script = HSTRING::from(format!(
        r##"(() => {{
            if (location.href !== "{ROOT}?phase={phase}") return null;
            const fixture = document.getElementById("fixture");
            if (!fixture) return null;
            return {{
                focused: document.hasFocus(),
                visibility: document.visibilityState,
                activeElement: document.activeElement?.tagName,
                capturedKey: fixture.dataset.capturedKey ?? null,
                key: fixture.dataset.key ?? null,
                handled: fixture.dataset.handled ?? null,
                selected: Array.from(
                    fixture.querySelectorAll("#siteTable > .thing.res-selected"),
                    entry => entry.id
                )
            }};
        }})()"##,
    ));
    let (tx, rx) = mpsc::channel();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
        let _ = tx.send(status.map(|()| value));
        Ok(())
    }));
    // SAFETY: This expression reads fixed state on the exact local fixture URL.
    let result = unsafe { view.core.ExecuteScript(&script, &handler) };
    if result.is_err() {
        return "unavailable".into();
    }
    let deadline = deadline.min(Instant::now() + Duration::from_millis(500));
    match super::super::wait(&rx, deadline, "read the RES keyboard fixture state") {
        Ok(Ok(state)) => state,
        _ => "unavailable".into(),
    }
}

fn select_module_setting(
    panel: &Panel,
    url: &str,
    module: &str,
    deadline: Instant,
) -> Result<(), String> {
    let select = format!(
        r##"(() => {{
            if (location.href.split("#")[0] !== {url}) return false;
            const link = document.querySelector('.moduleButton[data-module="{module}"]');
            if (!link) return false;
            if (!link.classList.contains("active")) link.click();
            return location.hash === "#res:settings/{module}" &&
                link.classList.contains("active") && !!document.querySelector(".moduleToggle");
        }})()"##,
    );
    poll(
        &select,
        "open the RES module settings",
        deadline,
        |script, handler| panel.execute_diagnostic_script(script, handler),
    )
}

pub(in super::super) fn change_module_setting(
    panel: &Panel,
    url: &str,
    module: &str,
    previously_enabled: bool,
    deadline: Instant,
) -> Result<(), String> {
    select_module_setting(panel, url, module, deadline)?;
    let change = format!(
        r##"(() => {{
            if (location.href.split("#")[0] !== {url} ||
                location.hash !== "#res:settings/{module}") return false;
            const toggle = document.querySelector(".moduleToggle");
            if (!toggle || toggle.classList.contains("enabled") !== {previously_enabled}) return false;
            toggle.click();
            return true;
        }})()"##,
    );
    poll(
        &change,
        "change the RES module setting",
        deadline,
        |script, handler| panel.execute_diagnostic_script(script, handler),
    )?;
    read_module_setting(panel, url, module, !previously_enabled, deadline)
}

fn read_module_setting(
    panel: &Panel,
    url: &str,
    module: &str,
    enabled: bool,
    deadline: Instant,
) -> Result<(), String> {
    let check = format!(
        r##"(() => {{
            if (location.href.split("#")[0] !== {url} ||
                location.hash !== "#res:settings/{module}" ||
                document.querySelector(".moduleToggle")?.classList.contains("enabled") !== {enabled} ||
                !globalThis.chrome?.storage?.local) return false;
            const checks = window.__astraResModuleChecks ??= Object.create(null);
            const state = checks["{module}:{enabled}"] ??= {{ pending: false, persisted: false }};
            if (!state.pending && !state.persisted) {{
                state.pending = true;
                chrome.storage.local.get("RES.modulePrefs", record => {{
                    state.persisted = !chrome.runtime.lastError &&
                        record?.["RES.modulePrefs"]?.["{module}"] === {enabled};
                    state.pending = false;
                }});
            }}
            return state.persisted;
        }})()"##,
    );
    poll(
        &check,
        "read the persisted RES module setting",
        deadline,
        |script, handler| panel.execute_diagnostic_script(script, handler),
    )
}

fn poll_page(
    view: &View,
    phase: &str,
    check: &str,
    detail: &str,
    deadline: Instant,
) -> Result<(), String> {
    let script = format!(
        r##"(() => {{
            if (location.href !== "{ROOT}?phase={phase}" || document.readyState !== "complete") return false;
            const fixture = document.getElementById("fixture");
            if (!fixture) return false;
            {check}
        }})()"##,
    );
    poll(&script, detail, deadline, |script, handler| {
        // SAFETY: The script checks the exact fixture URL before touching its DOM.
        unsafe { view.core.ExecuteScript(script, handler) }
    })
}

pub(in super::super) fn poll(
    script: &str,
    detail: &str,
    deadline: Instant,
    execute: impl Fn(&HSTRING, &ICoreWebView2ExecuteScriptCompletedHandler) -> WinResult<()>,
) -> Result<(), String> {
    let script = HSTRING::from(script);
    let deadline = deadline.min(Instant::now() + CHECK_TIMEOUT);
    while Instant::now() < deadline {
        let (tx, rx) = mpsc::channel();
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let _ = tx.send(status.is_ok() && value == "true");
            Ok(())
        }));
        execute(&script, &handler).map_err(|error| format!("Could not {detail}: {error}"))?;
        if super::super::wait(&rx, deadline, detail)? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Err(format!("Could not {detail} before the deadline."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_explicit_res_test_phases_at_the_fixture_origin() {
        for phase in [
            "baseline",
            "installed",
            KEYBOARD_OFF,
            KEYBOARD_OFF_AFTER_RESTART,
            KEYBOARD_RESTORED,
        ] {
            assert!(document(&format!("{ROOT}?phase={phase}")).is_some());
        }
        for uri in [
            "https://old.reddit.com.evil.example/r/astra_extension_fixture/?phase=baseline",
            "https://old.reddit.com/r/astra_extension_fixture/?phase=keyboard-off&x=y",
            "https://old.reddit.com/r/rust/?phase=baseline",
            "https://old.reddit.com/r/astra_extension_fixture/?phase=other",
        ] {
            assert!(document(uri).is_none(), "{uri}");
        }
    }
}
