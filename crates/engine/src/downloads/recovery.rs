use super::*;
use url::Url;

/// Limit source links to plain web documents. The shell stores only a reference
/// to an existing session tab, with a fingerprint of its validated URL.
pub fn retry_source_url(raw: &str) -> Option<Url> {
    if raw.len() > 512 || !raw.is_ascii() || raw.contains(['?', '#', '%', ';', '\\']) {
        return None;
    }
    let url = model::navigation::storable_url(raw)?;
    if !model::navigation::allowed_in_https_only(url.as_str())
        || url.path().split('/').any(|part| {
            ["auth", "oauth", "oauth2", "callback", "login", "signin"]
                .iter()
                .any(|blocked| part.eq_ignore_ascii_case(blocked))
        })
    {
        return None;
    }
    url.path()
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-~".contains(&byte))
        .then_some(url)
}

pub(super) fn source_at_start(
    core: &ICoreWebView2,
    download: &ICoreWebView2DownloadOperation,
) -> Option<Url> {
    let source = current_source(core)?;
    let request =
        unsafe { crate::read_page_text(|raw| download.Uri(raw), String::from_utf16_lossy) }.ok()?;
    let request = model::navigation::web_url(&request)?;
    (request.origin() == source.origin() && request.path() != source.path()).then_some(source)
}

fn current_source(core: &ICoreWebView2) -> Option<Url> {
    let raw =
        unsafe { crate::read_page_text(|raw| core.Source(raw), String::from_utf16_lossy) }.ok()?;
    retry_source_url(&raw)
}

/// The current document was the source when a known pending transfer
/// started. Never expose a file URL or bypass an interruption verdict.
pub fn has_retry_source(core: &ICoreWebView2, source: &Url) -> bool {
    let Some(owner) = continuity::transfer_owner(core) else {
        return false;
    };
    if !crate::reputation_checks_required(core).unwrap_or(false)
        || current_source(core).as_ref() != Some(source)
    {
        return false;
    }
    let operations = owner.operations.borrow().clone();
    operations.iter().any(|(observer, _)| {
        observer.retry_source.as_ref() == Some(source)
            && !observer.retry_blocked.get()
            && eligible_transfer_state(&observer.download)
            && !observer.retry_blocked.get()
    })
}

fn eligible_transfer_state(download: &ICoreWebView2DownloadOperation) -> bool {
    let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
    if unsafe { download.State(&mut state) }.is_err() {
        return false;
    }
    if state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
        return true;
    }
    if state != COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
        return false;
    }
    let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
    unsafe { download.InterruptReason(&mut reason) }.is_ok()
        && matches!(
            reason,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED
                | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED
                | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT
                | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_url_excludes_auth_routes_and_non_document_parameters() {
        for source in [
            "https://example.test/files",
            "http://127.0.0.1:1234/download",
        ] {
            assert!(retry_source_url(source).is_some(), "{source}");
        }
        for source in [
            "http://example.test/files",
            "https://user@example.test/files",
            "https://example.test/files?signature=secret",
            "https://example.test/files#access_token=secret",
            "https://example.test/oauth/callback",
            "https://example.test/%64ownload",
            "https://example.test/files;token=secret",
            "file:///C:/Downloads/archive.zip",
            "blob:https://example.test/1234",
        ] {
            assert!(retry_source_url(source).is_none(), "{source}");
        }
    }
}
