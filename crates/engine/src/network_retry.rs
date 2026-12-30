//! Diagnostics for network error pages and one-shot recovery of an Astra address.

use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;

const SETTLE: Duration = Duration::from_secs(2);
const EXPIRES: Duration = Duration::from_secs(300);
const RESUME_WINDOW: Duration = Duration::from_secs(30);
const RESUME_EVENT_SKEW: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionFailure {
    Disconnected,
    NameNotResolved,
    TimedOut,
    Unreachable,
    Interrupted,
}

impl ConnectionFailure {
    pub(super) fn from_status(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> Option<Self> {
        match status {
            COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => Some(Self::Disconnected),
            COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => Some(Self::NameNotResolved),
            COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => Some(Self::TimedOut),
            COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT
            | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE => Some(Self::Unreachable),
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
            | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET => Some(Self::Interrupted),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Retry {
    requested: Option<String>,
    started: Option<Attempt>,
    failed: Option<Failure>,
}

struct Attempt {
    id: u64,
    url: String,
    error_page: bool,
}

struct Failure {
    url: String,
    revision: u64,
    at: Instant,
    disconnected: bool,
}

impl Retry {
    pub(super) fn prepare(&mut self, url: &str) {
        *self = Self {
            requested: model::navigation::web_url(url)
                .filter(|url| url.host_str() != Some(model::player::HOST))
                .map(|url| url.to_string()),
            ..Self::default()
        };
    }

    pub(super) fn awaiting_start(&self) -> bool {
        self.requested.is_some()
    }

    pub(super) fn start(&mut self, id: u64, new_address: Option<&str>) {
        // Clear on every top-level start, including redirects and policy blocks.
        // A retry uses Navigate directly and deliberately leaves no new ticket.
        self.started = None;
        self.failed = None;
        let Some(requested) = self.requested.take() else {
            return;
        };
        if new_address
            .and_then(model::navigation::web_url)
            .is_some_and(|url| url.as_str() == requested)
        {
            self.started = Some(Attempt {
                id,
                url: requested,
                error_page: false,
            });
        }
    }

    pub(super) fn content_loading(&mut self, id: u64, error_page: bool) {
        if let Some(attempt) = self.started.as_mut().filter(|attempt| attempt.id == id) {
            attempt.error_page = error_page;
        }
    }

    pub(super) fn complete(
        &mut self,
        id: u64,
        status: Option<COREWEBVIEW2_WEB_ERROR_STATUS>,
        revision: u64,
        now: Instant,
    ) {
        let Some(attempt) = self
            .started
            .take()
            .filter(|attempt| attempt.id == id && attempt.error_page)
        else {
            return;
        };
        let Some(failure) = status.and_then(ConnectionFailure::from_status) else {
            return;
        };
        self.failed = Some(Failure {
            url: attempt.url,
            revision,
            at: now,
            disconnected: failure == ConnectionFailure::Disconnected,
        });
    }

    pub(super) fn ready(&self, revision: u64, now: Instant, resumed: Option<Instant>) -> bool {
        self.failed.as_ref().is_some_and(|failure| {
            let age = now.saturating_duration_since(failure.at);
            let near_resume = resumed.is_some_and(|resume| {
                failure.at.saturating_duration_since(resume) <= RESUME_WINDOW
                    && resume.saturating_duration_since(failure.at) <= RESUME_EVENT_SKEW
            });
            let wake_settled =
                resumed.is_none_or(|resume| now.saturating_duration_since(resume) >= SETTLE);
            failure.revision == revision
                && (SETTLE..EXPIRES).contains(&age)
                && wake_settled
                && (failure.disconnected || near_resume)
        })
    }

    pub(super) fn take(&mut self) -> Option<String> {
        self.failed.take().map(|failure| failure.url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.test/";
    const REVISION: u64 = 8;

    fn complete(retry: &mut Retry, now: Instant, status: COREWEBVIEW2_WEB_ERROR_STATUS) {
        retry.content_loading(1, true);
        retry.complete(1, Some(status), REVISION, now);
    }

    #[test]
    fn confirmed_offline_address_is_delayed_and_consumed_once() {
        let now = Instant::now();
        let mut retry = Retry::default();
        retry.prepare(URL);
        retry.start(1, Some(URL));
        complete(&mut retry, now, COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED);
        assert!(!retry.ready(REVISION, now, None));
        assert!(!retry.ready(REVISION + 1, now + SETTLE, None));
        assert!(!retry.ready(REVISION, now + EXPIRES, None));
        assert!(retry.ready(REVISION, now + SETTLE, None));
        assert_eq!(retry.take().as_deref(), Some(URL));
        retry.start(1, Some(URL));
        complete(&mut retry, now, COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED);
        assert!(!retry.ready(REVISION, now + SETTLE, None));
    }

    #[test]
    fn only_error_documents_from_the_original_address_are_eligible() {
        let now = Instant::now();
        for redirected in [false, true] {
            let mut retry = Retry::default();
            retry.prepare(URL);
            retry.start(1, Some(URL));
            if redirected {
                retry.start(1, None);
                retry.content_loading(1, true);
            }
            retry.complete(
                1,
                Some(COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED),
                REVISION,
                now,
            );
            assert!(!retry.ready(REVISION, now + SETTLE, None));
        }
    }

    #[test]
    fn only_transient_errors_gain_eligibility_after_resume() {
        let now = Instant::now();
        let mut retry = Retry::default();
        retry.prepare(URL);
        retry.start(1, Some(URL));
        complete(&mut retry, now, COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT);
        assert!(!retry.ready(REVISION, now + SETTLE, None));
        assert!(retry.ready(REVISION, now + SETTLE, Some(now)));
        retry.prepare(URL);
        retry.start(1, Some(URL));
        complete(
            &mut retry,
            now,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
        );
        assert!(!retry.ready(REVISION, now + SETTLE, Some(now)));
    }
}
