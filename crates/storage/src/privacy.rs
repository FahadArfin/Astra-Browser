pub(crate) use model::navigation::credentials::{record_needs_review, redact_url};
use model::Link;

/// Remove recognizable URL credentials before a session or import checkpoint reaches SQLite.
pub(crate) fn redact_link(link: &mut Link) {
    if redact_url(&mut link.url) || model::navigation::credentials::sensitive_title(&link.title) {
        link.title.clear();
    }
}
