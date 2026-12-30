//! Route genuine middle-button link activations to the tab strip.

use crate::{Event, Navigation, ProfilePreferences, SendEvent};
use model::navigation;
use serde::Deserialize;
use std::{rc::Rc, sync::LazyLock};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR, ContentLoadingEventHandler,
    DOMContentLoadedEventHandler, DevToolsProtocolEventReceivedEventHandler,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_2},
};
use windows::core::{w, Interface, Result, HSTRING, PWSTR};

const WORLD: &str = "AstraBackgroundLink";
const BINDING: &str = "__astraOpenBackgroundLink";
const MAX_EVENT_UNITS: usize = 128 * 1024;

const LISTENER: &str = r#"
(() => {
    if (window !== window.top) return;
    window.addEventListener('auxclick', event => {
        if (!event.isTrusted || event.button !== 1 || event.shiftKey || event.altKey ||
            event.defaultPrevented || !event.cancelable) return;
        const link = event.composedPath().find(node =>
            node instanceof Element && node.matches('a:any-link, area:any-link'));
        if (!link || link.hasAttribute('download')) return;
        const binding = globalThis.__astraOpenBackgroundLink;
        if (typeof binding !== 'function') return;
        const href = link.href;
        let url;
        try {
            url = new URL(typeof href === 'string' ? href : href.baseVal, link.baseURI);
        } catch {
            return;
        }
        if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password) return;
        const source = location.href;
        if (source.length + url.href.length > 16384) return;
        binding(JSON.stringify({source, url: url.href}));
        event.preventDefault();
    });
})()
"#;

static BINDING_PARAMS: LazyLock<HSTRING> = LazyLock::new(|| {
    HSTRING::from(serde_json::json!({ "name": BINDING, "executionContextName": WORLD }).to_string())
});

// Share the existing isolated world. A second world would allocate another
// JavaScript context in every frame even when the page is unrelated.
fn script_params(source: &str) -> HSTRING {
    HSTRING::from(
        serde_json::json!({ "source": source, "worldName": WORLD, "runImmediately": true })
            .to_string(),
    )
}

static SCRIPT_PARAMS: LazyLock<HSTRING> = LazyLock::new(|| script_params(LISTENER));
static EMAIL_FIRST_PARAMS: LazyLock<HSTRING> = LazyLock::new(|| {
    script_params(&format!(
        "{LISTENER};\n{}",
        include_str!("google_email_first.js")
    ))
});

#[derive(Deserialize)]
struct BindingEvent<'a> {
    name: &'a str,
    payload: String,
}

#[derive(Deserialize)]
struct Link {
    source: String,
    url: String,
}

pub(super) fn install(
    core: &ICoreWebView2,
    id: u64,
    document: &Rc<Navigation>,
    profile: Rc<ProfilePreferences>,
    send: SendEvent,
) -> Result<()> {
    // Only the isolated world gets the binding. The page cannot call it, and
    // dispatchEvent cannot produce an isTrusted auxclick. Host objects and
    // WebView2 web messaging remain disabled.
    let script = if profile.current.borrow().google_email_first {
        &*EMAIL_FIRST_PARAMS
    } else {
        &*SCRIPT_PARAMS
    };
    let document = Rc::downgrade(document);
    let received =
        DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |sender, args| {
            let (Some(sender), Some(args)) = (sender, args) else {
                return Ok(());
            };
            let mut raw = PWSTR::null();
            let result = unsafe { args.ParameterObjectAsJson(&mut raw) };
            let raw = CoTaskMemPWSTR::from(raw);
            result?;
            let borrowed = raw.as_ref();
            let json = borrowed.as_pcwstr();
            if json.is_null() {
                return Ok(());
            }
            let json = unsafe { json.as_wide() };
            if json.len() > MAX_EVENT_UNITS {
                return Ok(());
            }
            let json = String::from_utf16_lossy(json);
            let Ok(event) = serde_json::from_str::<BindingEvent>(&json) else {
                return Ok(());
            };
            if event.name != BINDING {
                return Ok(());
            }
            let Ok(link) = serde_json::from_str::<Link>(&event.payload) else {
                return Ok(());
            };
            let Some(stamp) = document
                .upgrade()
                .and_then(|current| current.stamp(true).or_else(|| current.stamp(false)))
            else {
                return Ok(());
            };
            let current = unsafe {
                crate::read_page_text(|out| sender.Source(out), String::from_utf16_lossy)
            }?;
            if current != link.source || !navigation::allowed(&current) {
                return Ok(());
            }
            if navigation::allowed(&link.url)
                && (!profile.https_only.get() || navigation::allowed_in_https_only(&link.url))
            {
                send(Event::BackgroundLink(id, link.url, stamp));
            }
            Ok(())
        }));
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    let mut token = 0;
    // SAFETY: Register on the owning STA. Controller close releases the receiver.
    unsafe {
        core.GetDevToolsProtocolEventReceiver(w!("Runtime.bindingCalled"))?
            .add_DevToolsProtocolEventReceived(&received, &mut token)?;
        core.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(|sender, _| {
                bind(sender);
                Ok(())
            })),
            &mut token,
        )?;
        core.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
            &DOMContentLoadedEventHandler::create(Box::new(|sender, _| {
                bind(sender);
                Ok(())
            })),
            &mut token,
        )?;
        // The WebView2 Page agent can accept the registration without
        // installing the script on subsequent documents until enabled.
        core.CallDevToolsProtocolMethod(w!("Page.enable"), w!("{}"), &done)?;
        core.CallDevToolsProtocolMethod(w!("Page.addScriptToEvaluateOnNewDocument"), script, &done)
    }
}

fn bind(core: Option<ICoreWebView2>) {
    if let Some(core) = core {
        // Rebind the already-created isolated context after each navigation.
        // A second attempt at DOMContentLoaded covers document-start races
        // without enabling Runtime's ongoing console and context reporting.
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        let _ = unsafe {
            core.CallDevToolsProtocolMethod(w!("Runtime.addBinding"), &*BINDING_PARAMS, &done)
        };
    }
}
