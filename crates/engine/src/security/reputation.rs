use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2Settings8};
use windows::{
    core::{Error, Interface, Result, BOOL},
    Win32::Foundation::E_ACCESSDENIED,
};

pub(crate) fn settings(core: &ICoreWebView2) -> Result<ICoreWebView2Settings8> {
    // SAFETY: The caller uses a live controller on its UI apartment.
    unsafe { core.Settings() }
        .and_then(|settings| settings.cast())
        .map_err(|error| {
            Error::new(
                error.code(),
                "WebView2 could not expose its SmartScreen setting",
            )
        })
}

/// Read this controller's SmartScreen requirement. Windows can override it,
/// and the getter cannot attest to a check of a particular URL or download.
pub fn reputation_checks_required(core: &ICoreWebView2) -> Result<bool> {
    read_required(&settings(core)?)
}

pub(crate) fn require(settings: &ICoreWebView2Settings8) -> Result<()> {
    confirm(
        // SAFETY: The caller uses a live settings interface on its UI apartment.
        || unsafe { settings.SetIsReputationCheckingRequired(true) },
        || read_required(settings),
    )
}

fn read_required(settings: &ICoreWebView2Settings8) -> Result<bool> {
    let mut required = BOOL::default();
    // SAFETY: This synchronous UI-apartment call receives a live out parameter.
    unsafe { settings.IsReputationCheckingRequired(&mut required) }?;
    Ok(required.as_bool())
}

fn confirm(
    request: impl FnOnce() -> Result<()>,
    readback: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    request().map_err(|error| {
        Error::new(
            error.code(),
            "WebView2 could not require SmartScreen reputation checks",
        )
    })?;
    let required = readback().map_err(|error| {
        Error::new(
            error.code(),
            "WebView2 could not read back its SmartScreen setting",
        )
    })?;
    if !required {
        return Err(Error::new(
            E_ACCESSDENIED,
            "WebView2 did not retain the SmartScreen reputation check requirement",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Foundation::{E_FAIL, E_NOINTERFACE};

    #[test]
    fn admission_requires_a_successful_request_before_affirmative_readback() {
        let requested = Cell::new(false);
        confirm(
            || {
                requested.set(true);
                Ok(())
            },
            || {
                assert!(requested.get(), "readback ran before request");
                Ok(true)
            },
        )
        .unwrap();

        let error = confirm(
            || Err(E_FAIL.into()),
            || panic!("readback after failed request"),
        )
        .expect_err("a failed request must never admit the controller");
        assert_eq!(error.code(), E_FAIL);
    }

    #[test]
    fn admission_distinguishes_false_from_unavailable_readback() {
        let denied = confirm(|| Ok(()), || Ok(false))
            .expect_err("a false readback must never admit the controller");
        assert_eq!(denied.code(), E_ACCESSDENIED);

        let unavailable = confirm(|| Ok(()), || Err(E_NOINTERFACE.into()))
            .expect_err("an unavailable readback must never admit the controller");
        assert_eq!(unavailable.code(), E_NOINTERFACE);
    }
}
