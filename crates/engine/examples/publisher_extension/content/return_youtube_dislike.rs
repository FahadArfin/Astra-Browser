//! Exercise the reviewed publisher extension in a disposable controller.

#[path = "return_youtube_dislike_public.rs"]
pub(crate) mod public;

use super::{install_https_fixture, Visit};
use engine::View;
use std::{fs::File, path::Path, time::Duration};
use windows::Win32::Foundation::RECT;

pub(super) const MANIFEST_DIGEST: &str =
    "77143561a4f3fd014b092aea97ca73867db1af279567d19e4448c5b03198baf5";
pub(super) const VISIT_TIMEOUT: Duration = Duration::from_secs(3);
const PAYLOAD_DIGEST: &str = "57d52b8812be88d9101c4d50d8bcf159648818466441c38595d6d4bbfd4a7ced";

const URL_PREFIX: &str = "https://www.youtube.com/watch?v=AstRaTest01&astra-ryd-fixture=";

// Local markup only. The real publisher content script locates these native
// reaction controls and attempts its own read-only lookup via the deny proxy.
const WATCH: &str = r#"<!doctype html>
<meta charset="utf-8"><title>Astra Return YouTube Dislike fixture</title>
<main id="fixture">
  <ytd-watch-flexy video-id="AstRaTest01">
    <div id="top-level-buttons-computed">
      <like-button-view-model>
        <button type="button" aria-pressed="false" aria-label="Like">
          <span role="text" id="native-likes">24</span>
        </button>
      </like-button-view-model>
      <dislike-button-view-model>
        <button type="button" aria-pressed="false" aria-label="Dislike">
          <span role="text" id="dislike-count"></span>
        </button>
      </dislike-button-view-model>
    </div>
  </ytd-watch-flexy>
</main>"#;

pub(super) fn url(visit: Visit) -> String {
    format!("{URL_PREFIX}{}", visit.route())
}

fn size_fixture(view: &View) -> Result<(), String> {
    // The extension verifies that the reaction controls have a rendered box.
    // Give the disposable controller a viewport without showing its host.
    unsafe {
        view.controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: 600,
            bottom: 400,
        })
    }
    .map_err(|error| format!("Size the Return YouTube Dislike fixture: {error}"))
}

pub(super) fn prepare(view: &View) -> Result<(), String> {
    size_fixture(view)?;
    install_https_fixture(view, &format!("{URL_PREFIX}*"), |uri| {
        let stage = uri.strip_prefix(URL_PREFIX)?;
        Visit::ALL
            .iter()
            .any(|visit| stage == visit.route())
            .then_some(WATCH)
    })
    .map_err(|error| format!("Register the Return YouTube Dislike fixture: {error}"))
}

pub(super) fn pin_package(folder: &Path) -> Result<Vec<File>, String> {
    super::payload::pin(folder, PAYLOAD_DIGEST, 8 * 1024 * 1024, 256)
        .map_err(|error| format!("Review Return YouTube Dislike 4.1.7 payload: {error}"))
}

pub(super) fn check(visit: Visit) -> &'static str {
    if visit.active() {
        r#"const count = document.querySelector("dislike-button-view-model #dislike-count");
        const status = count?.textContent.trim() ?? "";
        return /\p{Letter}/u.test(status) && !/\p{Decimal_Number}/u.test(status) &&
            count.getBoundingClientRect().width > 0 &&
            document.querySelector('#native-likes')?.textContent === "24" &&
            !document.querySelector("[data-ryd-ratebar-wrapper]");"#
    } else {
        r#"const count = document.querySelector("dislike-button-view-model #dislike-count");
        return performance.now() >= 350 && count?.textContent === "" &&
            document.querySelector('#native-likes')?.textContent === "24" &&
            !document.documentElement.hasAttribute("data-ryd-hide-clutter-buttons") &&
            !document.querySelector("[data-ryd-ratebar-wrapper]");"#
    }
}
