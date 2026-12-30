pub(crate) use model::navigation::credentials::{record_needs_review, redact_url};
use model::{navigation::credentials, BookmarkBarKey, Link, State};

pub(crate) fn safe_bookmark_bar_key(key: &BookmarkBarKey) -> bool {
    match key {
        BookmarkBarKey::Link { url, .. } => {
            !credentials::needs_review(url) || !redact_url(&mut url.clone())
        }
        BookmarkBarKey::Folder(_) => true,
    }
}

/// Apply current credential exclusions to state decoded from an older snapshot.
pub(crate) fn redact_restored_state(state: &mut State) {
    redact_url(&mut state.settings.home);
    state.bookmark_bar_order.retain(safe_bookmark_bar_key);
    for link in state.bookmarks.iter_mut().chain(&mut state.history) {
        redact_link(link);
    }
    for tab in &mut state.session.closed {
        credentials::redact_archived_tab(tab);
    }
    for group in &mut state.session.saved_groups {
        for tab in &mut group.tabs {
            credentials::redact_archived_tab(tab);
        }
    }
    for window in state
        .session
        .windows
        .iter_mut()
        .chain(&mut state.session.closed_windows)
    {
        for tab in &mut window.tabs {
            credentials::redact_archived_tab(tab);
        }
    }
}

/// Remove recognizable URL credentials before a session or import checkpoint reaches SQLite.
pub(crate) fn redact_link(link: &mut Link) {
    if redact_url(&mut link.url) || model::navigation::credentials::sensitive_title(&link.title) {
        link.title.clear();
    }
}
