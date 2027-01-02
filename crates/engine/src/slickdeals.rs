use super::{ICoreWebView2, NavigationStartingEventHandler};
use model::Settings;
use std::{cell::Cell, rc::Rc};
use webview2_com::{
    ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_22, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
    },
    NavigationCompletedEventHandler, WebResourceRequestedEventHandler,
};
use windows::core::{w, Interface, Result, HSTRING};

pub(super) fn eligible(url: &str, settings: &Settings) -> bool {
    settings.slickdeals_lite
        && matches!(
            url,
            "https://slickdeals.net/" | "https://www.slickdeals.net/"
        )
        && !settings.compatibility_mode(url)
}

fn configure(core: &ICoreWebView2, lite: bool) -> Result<()> {
    // Leave browser event handling enabled for search, scrolling and Show more.
    // Only the Lite document needs this extra filter.
    let pattern = w!("https://*/*");
    unsafe {
        if let Ok(view) = core.cast::<ICoreWebView2_22>() {
            let source = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT;
            return if lite {
                view.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    pattern,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
                    source,
                )
            } else {
                view.RemoveWebResourceRequestedFilterWithRequestSourceKinds(
                    pattern,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
                    source,
                )
            };
        }
        if lite {
            core.AddWebResourceRequestedFilter(pattern, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT)
        } else {
            core.RemoveWebResourceRequestedFilter(pattern, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT)
        }
    }
}

pub(super) fn install(
    core: &ICoreWebView2,
    enabled: impl Fn(&str) -> bool + 'static,
) -> Result<()> {
    let mut token = 0;

    let active = Rc::new(Cell::new(false));
    let enabled = Rc::new(enabled);
    let start_policy = enabled.clone();
    let registered = Cell::new(false);
    let current = Rc::new(Cell::new(0u64));
    let started = current.clone();
    let parsed = current.clone();
    let completed = active.clone();
    let navigating = active.clone();
    let ready = active.clone();
    let scripts = active.clone();
    unsafe {
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                let (Some(core), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let mut canceled = Default::default();
                args.Cancel(&mut canceled)?;
                if canceled.as_bool() {
                    return Ok(());
                }
                let mut id = 0;
                args.NavigationId(&mut id)?;
                started.set(id);
                let lite = super::read_page_text(|out| args.Uri(out), String::from_utf16_lossy)
                    .is_ok_and(|url| start_policy(&url));
                // Filtering is an optimization, never a prerequisite for the reader.
                navigating.set(lite);
                if registered.get() != lite && configure(&core, lite).is_ok() {
                    registered.set(lite);
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
                if !scripts.get() {
                    return Ok(());
                }
                let (Some(core), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let mut context = Default::default();
                args.ResourceContext(&mut context)?;
                if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
                    let env = core.cast::<super::ICoreWebView2_2>()?.Environment()?;
                    let response = env.CreateWebResourceResponse(
                        None,
                        403,
                        w!("Slickdeals Lite"),
                        w!("Cache-Control: no-store\r\nContent-Length: 0\r\n"),
                    )?;
                    args.SetResponse(&response)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.cast::<super::ICoreWebView2_2>()?
            .add_DOMContentLoaded(
                &webview2_com::DOMContentLoadedEventHandler::create(Box::new(
                    move |sender, args| {
                        if !ready.get() {
                            return Ok(());
                        }
                        if let (Some(core), Some(args)) = (sender, args) {
                            let mut id = 0;
                            args.NavigationId(&mut id)?;
                            if parsed.get() == id {
                                inject(&core, false);
                            }
                        }
                        Ok(())
                    },
                )),
                &mut token,
            )?;
        // Reconcile the committed URL as well. Cached restores can miss the
        // parse event and the site can replace its initial markup during load.
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                let (Some(core), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let mut id = 0;
                args.NavigationId(&mut id)?;
                if current.get() != id {
                    return Ok(());
                }
                let mut success = Default::default();
                args.IsSuccess(&mut success)?;
                let lite = success.as_bool()
                    && super::read_page_text(|out| core.Source(out), String::from_utf16_lossy)
                        .is_ok_and(|url| enabled(&url));
                completed.set(lite);
                if lite {
                    inject(&core, true);
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args.filter(|_| active.get()) {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

fn inject(core: &ICoreWebView2, final_attempt: bool) {
    let source = include_str!("slickdeals_lite.js");
    let script = HSTRING::from(format!("{source}({final_attempt})"));
    let done = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        if std::env::var_os("ASTRA_SLICKDEALS_ONCE").is_some() {
            println!(
                "ASTRA_SLICKDEALS injection_ok={} final={final_attempt}",
                status.is_ok() && json == "true"
            );
        }
        Ok(())
    }));
    let _ = unsafe { core.ExecuteScript(&script, &done) };
}

#[test]
fn slickdeals_only_on_public_frontpage() {
    let mut prefs = Settings::default();
    assert!(eligible("https://slickdeals.net/", &prefs));
    assert!(eligible("https://www.slickdeals.net/", &prefs));
    for suffix in [
        "?astra=full",
        "?page=2",
        "f/123",
        "login/",
        "search?q=test",
        "#comments",
    ] {
        assert!(!eligible(
            &format!("https://slickdeals.net/{suffix}"),
            &prefs
        ));
    }
    assert!(!eligible("https://slickdeals.net.example.com/", &prefs));
    prefs
        .compatibility_sites
        .insert("https://slickdeals.net".into());
    assert!(!eligible("https://slickdeals.net/", &prefs));
    prefs.slickdeals_lite = false;
    assert!(!eligible("https://www.slickdeals.net/", &prefs));
}
