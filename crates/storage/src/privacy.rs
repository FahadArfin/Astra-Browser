pub(crate) use model::navigation::credentials::{needs_review, redact_url};
use model::{Link, Tab};

/// Remove recognizable URL credentials before a session or import checkpoint reaches SQLite.
pub(crate) fn redact_link(link: &mut Link) {
    if redact_url(&mut link.url) {
        link.title.clear();
    }
}

pub(crate) fn redact_tab(tab: &mut Tab) {
    // Mirror the transient fields skipped by the model's serializer.
    tab.loading = false;
    tab.audio = false;
    tab.sleeping = false;
    tab.discarded = false;
    tab.failed = false;
    model::navigation::credentials::redact_archived_tab(tab);
}
