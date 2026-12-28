//! Exercise the original 7TV 3.1.6 Twitch content loader in a local document.

use super::Visit;
use engine::View;

pub(super) const MANIFEST_SHA256: &str =
    "8808b06f89d56c2e90c082955e0d9475a6b2f21b3ded52159f67c6d0a5ee92d8";

const FILTER: &str = "https://www.twitch.tv/astra-extension-fixture/7tv/*";
const ROOT: &str = "https://www.twitch.tv/astra-extension-fixture/7tv/";
const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8"><title>Astra 7TV fixture</title>
<script>
  document.addEventListener("load", event => {
    if (event.isTrusted && event.target.id === "seventv-extension") {
      document.documentElement.dataset.fixtureSiteModule = "loaded";
    }
  }, true);
</script>
<p id="fixture">Astra 7TV fixture</p>"#;

pub(super) fn prepare(view: &View) -> Result<(), String> {
    super::install_https_fixture(view, FILTER, document)
        .map_err(|error| format!("Register the local 7TV document: {error}"))
}

pub(super) fn url(visit: Visit) -> String {
    format!("{ROOT}{}/", visit.route())
}

fn document(uri: &str) -> Option<&'static str> {
    let visit = uri.strip_prefix(ROOT)?.strip_suffix('/')?;
    Visit::ALL
        .iter()
        .any(|phase| phase.route() == visit)
        .then_some(PAGE)
}

pub(super) fn assertion(active: bool) -> &'static str {
    if active {
        r#"const script = document.querySelector("script#seventv-extension");
        const style = document.querySelector("link#seventv-stylesheet");
        const origin = script?.getAttribute("extension_origin");
        return /^chrome-extension:\/\/[a-p]{32}\/$/.test(origin ?? "") &&
            script.type === "module" && script.src === origin + "site.js" &&
            script.getAttribute("worker_url") === origin + "worker.js" &&
            document.documentElement.dataset.fixtureSiteModule === "loaded" &&
            style?.rel === "stylesheet" && style.sheet !== null &&
            style.href === origin + "assets/seventv.style.3.1.6.css";"#
    } else {
        // Wait past document load so document-idle extension injection has
        // an opportunity to run on every negative control.
        r#"const loaded = performance.getEntriesByType("navigation")[0]?.loadEventEnd;
        return !!loaded && performance.now() - loaded >= 250 &&
            !document.querySelector('#seventv-extension, #seventv-stylesheet') &&
            document.documentElement.dataset.fixtureSiteModule === undefined;"#
    }
}
