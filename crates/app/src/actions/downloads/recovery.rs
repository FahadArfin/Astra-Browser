use super::*;
use storage::{DownloadSource, MAX_DOWNLOAD_SOURCES};
use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};

const HISTORY: &str = "Review live transfers and downloads history";
const FORGET: &str = "Forget saved source pages";

pub(super) struct Source {
    address: String,
    pub(super) reference: DownloadSource,
}

fn source_for(tab: &model::Tab) -> Option<(Source, url::Url)> {
    let url = downloads::retry_source_url(&tab.url)?;
    let input = url.as_str().as_bytes();
    let mut page = [0; 32];
    // Bind the reference to the existing tab URL without saving a second
    // copy of it. Use Windows' SHA-256 provider so this survives upgrades.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            input.as_ptr(),
            u32::try_from(input.len()).ok()?,
            page.as_mut_ptr(),
            page.len() as u32,
        )
    };
    (status >= 0).then(|| {
        (
            Source {
                address: url.to_string(),
                reference: DownloadSource {
                    tab_id: tab.id,
                    page,
                },
            },
            url,
        )
    })
}

/// Only offer source preservation when the tab will still belong to the
/// restored session. The live document and the tracked operation must agree.
pub(super) fn pending(app: &App, ids: &[u64]) -> Vec<Source> {
    if app.store.is_none() || app.profile.private || !app.state.settings.restore {
        return Vec::new();
    }
    ids.iter()
        .filter(|&&id| downloads::active(id))
        .filter_map(|id| {
            let live = app.live.get(id)?;
            let tab = app.state.session.tab(*id)?;
            let (source, url) = source_for(tab)?;
            downloads::has_retry_source(&live.view.core, &url).then_some(source)
        })
        .take(MAX_DOWNLOAD_SOURCES)
        .collect()
}

pub(super) fn confirm_save(hwnd: HWND, sources: &[Source]) -> bool {
    let pages = sources
        .iter()
        .map(|source| source.address.as_str())
        .collect::<Vec<_>>()
        .join("\r\n");
    dialog::confirm(
        hwnd,
        "Save download source pages?",
        &format!(
            "Astra will close and keep these source pages available through Downloads for up to seven days. Open a source page later and use the site's download control to start over.\r\n\r\n{pages}"
        ),
    )
}

/// Returns true when the user's choice has handled the Downloads command.
pub(super) fn show(app: &mut App, wid: u64, hwnd: HWND) -> Result<bool, String> {
    if app.profile.private || !app.state.settings.restore {
        return Ok(false);
    }
    let Some(store) = app.store.as_ref() else {
        return Ok(false);
    };
    let references = match store.download_sources() {
        Ok(references) => references,
        Err(_) => {
            dialog::info(
                hwnd,
                TITLE,
                "Astra could not read saved download source pages. Continuing to live Downloads.",
            );
            return Ok(false);
        }
    };
    let sources: Vec<_> = references
        .into_iter()
        .filter_map(|reference| {
            let tab = app.state.session.tab(reference.tab_id)?;
            let (source, _) = source_for(tab)?;
            (source.reference == reference).then_some(source)
        })
        .collect();
    if sources.is_empty() {
        return Ok(false);
    }
    let mut labels = vec![HISTORY.to_owned()];
    labels.extend(
        sources
            .iter()
            .map(|source| format!("Open saved source page · {}", source.address)),
    );
    labels.push(FORGET.to_owned());
    match dialog::choose(hwnd, TITLE, &labels) {
        None => Ok(true),
        Some(0) => Ok(false),
        Some(index) if index == labels.len() - 1 => {
            if dialog::confirm(
                hwnd,
                "Forget saved source pages?",
                "Remove the saved references from Downloads?",
            ) {
                store.clear_download_sources()?;
            }
            Ok(true)
        }
        Some(index) => {
            let Some(source) = sources.get(index - 1) else {
                return Ok(true);
            };
            if dialog::confirm(
                hwnd,
                "Open saved download source?",
                &format!(
                    "Open this page in a new tab, then use the site's download control to start a fresh download.\r\n\r\n{}",
                    source.address
                ),
            ) && app.state.session.window(wid).is_some()
            {
                app.state.session.new_tab(wid, source.address.clone(), true);
                app.engine_failed = false;
                app.dirty = true;
                app.sync()?;
                app.focus_view(wid);
            }
            Ok(true)
        }
    }
}
