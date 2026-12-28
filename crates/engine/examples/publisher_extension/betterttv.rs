//! Offline content check for the BetterTTV 7.7.36 Chrome Web Store build.
//!
//! Inspect a private unpacked copy supplied by the operator. The payload
//! digest covers the files in the original CRX ZIP, except Store metadata.
//! https://chromewebstore.google.com/detail/betterttv/ajopnjidmegmdimjlfnijceegpefgped

use super::{install_https_fixture, Visit};
use engine::View;
use std::{fs::File, path::Path};

pub(super) const MANIFEST: &str =
    "6b98c3cffac1aa6223c97a36a913514d486c9a9bf2baf3e4fd7b2fcba1b45858";
const PAYLOAD: &str = "647851af85fdd591d8dab7dd934b4f4ffe6f8e5ad5f5d58fa6e1c39167061be6";
const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;

pub(super) const ORIGIN: &str = "https://www.twitch.tv";
pub(super) const PATH: &str = "/astra-publisher-fixture/betterttv/";
pub(super) const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8"><title>BetterTTV fixture</title>
<p id="fixture">Astra BetterTTV fixture</p>"#;

pub(super) fn prepare(view: &View) -> Result<(), String> {
    let prefix = format!("{ORIGIN}{PATH}");
    install_https_fixture(view, &format!("{prefix}*"), move |url| {
        let phase = url.strip_prefix(&prefix)?.strip_suffix('/')?;
        Visit::ALL
            .iter()
            .any(|visit| visit.route() == phase)
            .then_some(PAGE)
    })
    .map_err(|error| format!("Install the local BetterTTV document handler: {error}"))
}

pub(super) fn assertion(visit: Visit) -> String {
    if !visit.active() {
        // The manifest uses document_idle. Let the page settle after load
        // before deciding that the publisher entry point did not run.
        return r#"const loadEnd = performance.getEntriesByType("navigation")[0]?.loadEventEnd;
                  return loadEnd > 0 && performance.now() - loadEnd >= 150 &&
                      window.BetterTTV === undefined && window.__betterttv === undefined;"#
            .into();
    }
    // Use the shipped settings implementation on the fixture origin. A new
    // document must reload the value that was written before disable.
    let state = match visit {
        Visit::Installed => {
            r#"if (settings.get("emoteMenu") !== 2) return false;
               if (settings.set("emoteMenu", 0) !== 0) return false;"#
        }
        _ => "",
    };
    format!(
        r#"const bttv = window.BetterTTV;
           if (bttv?.version !== "7.7.36" ||
               typeof bttv.emoteMenu?.registerProvider !== "function" ||
               typeof bttv.settings?.get !== "function" ||
               typeof bttv.settings?.set !== "function") return false;
           const settings = bttv.settings;
           {state}
           return settings.get("emoteMenu") === 0 &&
               JSON.parse(localStorage.getItem("bttv_settings"))?.emoteMenu === 0;"#,
    )
}

pub(super) fn pin_package(folder: &Path) -> Result<Vec<File>, String> {
    super::payload::pin(folder, PAYLOAD, MAX_PAYLOAD_BYTES, MAX_ENTRIES)
        .map_err(|error| format!("Review BetterTTV 7.7.36 payload: {error}"))
}
