//! Serve a small app-owned HTML document directly from memory. Only the
//! provider iframe issues network requests. No web host, player library,
//! cross-origin messaging bridge, arbitrary redirect or media proxy.
use model::player;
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

pub use webrust2_media::Player;

fn document(uri: &str) -> Option<String> {
    let target = player::local(uri)?;
    let media = Player::parse(&target.website())?;
    // The outer controller and frame guards must recognize the exact same
    // origin, path and embed as the independently versioned player library.
    (media.address() == uri && media.embed() == target.embed()).then(|| media.document())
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
            let body = if get && context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                document(&uri)
            } else {
                None
            };
            let response = if let Some(body) = body {
                let stream = SHCreateMemStream(Some(body.as_bytes())).ok_or(E_OUTOFMEMORY)?;
                env.CreateWebResourceResponse(
                    &stream,
                    200,
                    w!("OK"),
                    &HSTRING::from(webrust2_media::HEADERS),
                )?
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approved_players_match_the_frame_guard() {
        for (provider, id) in [
            ("youtube", "8aGhZQkoFbQ"),
            ("twitch", "crittervision"),
            ("vod", "42"),
        ] {
            let uri = format!("{}{provider}/{id}", player::ROOT);
            let html = document(&uri).unwrap();
            assert_eq!(html.matches("<iframe ").count(), 1);
            assert!(html.contains("name=\"astra-player\""));
            assert!(!html.contains("<script"));
            assert!(document(&format!("{uri}?secret=a")).is_none());
        }
    }
}
