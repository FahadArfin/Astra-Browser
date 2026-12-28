//! Offline content probe for the pinned FrankerFaceZ Chromium build.

use super::{install_https_fixture, Visit};
use engine::View;

pub(super) const MANIFEST_SHA256: &str =
    "93de548c840c1a7d633bf6ba56220074833137e27493fccf5d3437c41e1ecb6f";
const ORIGIN: &str = "https://www.twitch.tv";
pub(super) const PATH: &str = "/astra-publisher-fixture/frankerfacez/";
pub(super) const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8"><title>FrankerFaceZ fixture</title>
<p id="fixture">Astra FrankerFaceZ fixture</p>"#;

pub(super) fn url(visit: Visit) -> String {
    format!("{ORIGIN}{PATH}{}/", visit.route())
}

pub(super) fn install(view: &View) -> windows::core::Result<()> {
    // The publisher manifest matches Twitch hosts. WebView2 serves these
    // exact fixture documents in memory before a connection is made.
    let prefix = format!("{ORIGIN}{PATH}");
    let filter = format!("{prefix}*");
    install_https_fixture(view, &filter, move |uri| {
        let phase = uri.strip_prefix(&prefix)?.strip_suffix('/')?;
        Visit::ALL
            .iter()
            .any(|visit| phase == visit.route())
            .then_some(PAGE)
    })
}

pub(super) fn check(visit: Visit) -> &'static str {
    if visit.active() {
        // The fixture sets no markers and runs no scripts. Check the publisher's
        // page-world entry point and a registered chat emote setting.
        return r#"
            const {ffzSource, ffzExtension} = document.body.dataset;
            const entry = document.getElementById("ffz-script");
            if (ffzSource !== "extension" || !/^[a-p]{32}$/.test(ffzExtension) ||
                !(entry instanceof HTMLScriptElement)) return false;
            const source = new URL(entry.src);
            if (source.protocol !== "chrome-extension:" || source.hostname !== ffzExtension ||
                source.pathname !== "/web/avalon.js") return false;
            const publisher = window.FrankerFaceZ;
            const instance = publisher?.get?.();
            return !!instance && instance === window.ffz &&
                instance.settings?.definitions?.get("chat.emotes.animated")?.ui?.title === "Animated Emotes";
        "#;
    }

    // A document_idle content script can follow load. Observe a short quiet
    // interval before accepting a negative result on a fresh navigation.
    r#"
        const navigation = performance.getEntriesByType("navigation")[0];
        return navigation?.loadEventEnd > 0 && performance.now() - navigation.loadEventEnd >= 250 &&
            !document.body.hasAttribute("data-ffz-source") &&
            !document.body.hasAttribute("data-ffz-extension") &&
            !document.getElementById("ffz-script") &&
            window.FrankerFaceZ === undefined && window.ffz === undefined;
    "#
}
