pub(crate) use model::navigation::credentials::{record_needs_review, redact_url};
use model::{navigation::credentials::redact_archived_tab, Link, State};

/// Apply current credential exclusions to state decoded from an older snapshot.
pub(crate) fn redact_restored_state(state: &mut State) {
    redact_url(&mut state.settings.home);
    for link in state.bookmarks.iter_mut().chain(&mut state.history) {
        redact_link(link);
    }
    for tab in &mut state.session.closed {
        redact_archived_tab(tab);
    }
    for window in state
        .session
        .windows
        .iter_mut()
        .chain(&mut state.session.closed_windows)
    {
        for tab in &mut window.tabs {
            redact_archived_tab(tab);
        }
    }
}

/// Remove recognizable URL credentials before a session or import checkpoint reaches SQLite.
pub(crate) fn redact_link(link: &mut Link) {
    if redact_url(&mut link.url) || model::navigation::credentials::sensitive_title(&link.title) {
        link.title.clear();
    }
}
