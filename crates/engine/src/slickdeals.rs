use super::{ICoreWebView2, NavigationStartingEventHandler};
use model::Settings;
use std::{cell::Cell, rc::Rc};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
    WebResourceRequestedEventHandler,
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
                let lite = super::read_page_text(|out| args.Uri(out), String::from_utf16_lossy)
                    .is_ok_and(|url| enabled(&url));
                if navigating.get() != lite {
                    navigating.set(configure(&core, lite).is_ok() && lite);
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
                &webview2_com::DOMContentLoadedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(core) = sender.filter(|_| ready.get()) {
                        inject(&core);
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

fn inject(core: &ICoreWebView2) {
    let script = HSTRING::from(include_str!("slickdeals_lite.js"));
    if unsafe { core.ExecuteScript(&script, None) }.is_err() {
        let _ = unsafe { core.Navigate(&HSTRING::from("https://slickdeals.net/?astra=full")) };
    }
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
