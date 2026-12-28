//! Serve a small app-owned HTML document directly from memory. Only the
//! provider iframe issues network requests. No web host, player library,
//! cross-origin messaging bridge, arbitrary redirect or media proxy.
use model::player::{self, Target};
use webview2_com::{
    take_pwstr, Microsoft::Web::WebView2::Win32::*, WebResourceRequestedEventHandler,
};
use windows::{
    core::{w, Interface, Result, HSTRING, PWSTR},
    Win32::{
        Foundation::{E_OUTOFMEMORY, E_POINTER},
        UI::Shell::SHCreateMemStream,
    },
};

fn html(target: &Target) -> String {
    let (title, dimensions) = match target {
        Target::YouTube(id) => (
            format!("YouTube · {id}"),
            "min-width:200px;min-height:200px",
        ),
        Target::Twitch(name) => (
            format!("Twitch · {name}"),
            "min-width:400px;min-height:300px",
        ),
        Target::Vod(id) => (
            format!("Twitch video · {id}"),
            "min-width:400px;min-height:300px",
        ),
    };
    let src = target.embed().replace('&', "&amp;");
    format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="referrer" content="strict-origin-when-cross-origin">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · Lightweight player</title>
<style>html,body{{margin:0;background:#090b10;height:100%}}iframe{{display:block;border:0;width:100%;height:100%;{dimensions}}}</style>
<iframe name="astra-player" title="{title}" src="{src}" allow="autoplay; fullscreen; picture-in-picture; encrypted-media" allowfullscreen></iframe></html>"#
    )
}

pub fn install(core: &ICoreWebView2) -> Result<()> {
    crate::player_frame::install(core)?;
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
        let args = args.ok_or(E_POINTER)?;
        // Called on the controller STA. The stream is retained by the response.
        unsafe {
            let req = args.Request()?;
            let mut raw = PWSTR::null();
            req.Uri(&mut raw)?;
            let uri = take_pwstr(raw);
            if !uri.starts_with(player::ROOT) {
                return Ok(());
            }
            let env = sender
                .ok_or(E_POINTER)?
                .cast::<ICoreWebView2_2>()?
                .Environment()?;
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            args.ResourceContext(&mut context)?;
            let mut method = PWSTR::null();
            req.Method(&mut method)?;
            let get = take_pwstr(method) == "GET";
            let response = if let Some(t) = player::local(&uri)
                .filter(|_| get && context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT)
            {
                let body = html(&t);
                let stream = SHCreateMemStream(Some(body.as_bytes())).ok_or(E_OUTOFMEMORY)?;
                env.CreateWebResourceResponse(&stream,200,w!("OK"),
                    w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: strict-origin-when-cross-origin\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-src https://www.youtube.com https://player.twitch.tv; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n"))?
            } else {
                env.CreateWebResourceResponse(
                    None,
                    404,
                    w!("Not Found"),
                    w!("Cache-Control: no-store\r\nContent-Length: 0\r\n"),
                )?
            };
            args.SetResponse(&response)
        }
    }));
    unsafe {
        core.AddWebResourceRequestedFilter(
            &HSTRING::from(format!("{}*", player::ROOT)),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        let mut token = 0;
        core.add_WebResourceRequested(&handler, &mut token)
    }
}
