//! Read-only snapshots for the explicitly selected Windows media session.

use crate::{media::PRIMARY_PLAYER, player_frame};
use serde::Deserialize;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::{
    core::{w, Result, HSTRING},
    Win32::Foundation::E_ACCESSDENIED,
};

const TITLE_LIMIT: usize = 120;
const ARTIST_LIMIT: usize = 80;
const REPLY_LIMIT: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Snapshot {
    pub title: String,
    pub artist: String,
    pub playing: bool,
}

/// Observe the selected player once, without keeping the WebView alive.
/// Callers must verify their document stamp before applying a reply.
pub fn observe(
    core: &ICoreWebView2,
    expected_url: &str,
    callback: impl FnOnce(Option<Snapshot>) + 'static,
) -> Result<()> {
    let url = model::navigation::web_url(expected_url).ok_or(E_ACCESSDENIED)?;
    let source =
        unsafe { crate::read_page_text(|out| core.Source(out), String::from_utf16_lossy)? };
    if source != expected_url {
        return Err(E_ACCESSDENIED.into());
    }

    if url.host_str() == Some(model::player::HOST) {
        let embed = model::player::local(expected_url)
            .ok_or(E_ACCESSDENIED)?
            .embed();
        let frame = player_frame::Inspection::begin(core)?.ok_or(E_ACCESSDENIED)?;
        if frame.embed().as_deref() != Some(embed.as_str()) {
            return Err(E_ACCESSDENIED.into());
        }
        let script = HSTRING::from(expression(&embed));
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
            let result = (status.is_ok() && frame.current())
                .then(|| parse(&json, false))
                .flatten();
            callback(result);
            Ok(())
        }));
        return player_frame::execute(core, &script, &handler);
    }

    // This WebView2 evaluation path preserves page activation state.
    let args = serde_json::json!({
        "expression": expression(expected_url),
        "userGesture": false,
        "returnByValue": true,
        "silent": true,
        "allowUnsafeEvalBlockedByCSP": false
    });
    let handler =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
            callback(status.ok().and_then(|_| parse(&json, true)));
            Ok(())
        }));
    unsafe {
        core.CallDevToolsProtocolMethod(
            w!("Runtime.evaluate"),
            &HSTRING::from(args.to_string()),
            &handler,
        )
    }
}

fn expression(expected_url: &str) -> String {
    let url = serde_json::Value::from(expected_url);
    let title_units = TITLE_LIMIT * 2;
    let artist_units = ARTIST_LIMIT * 2;
    format!(
        r#"(() => {{
            if (location.href !== {url}) return null;
            {PRIMARY_PLAYER}

            // The common case needs no style or layout observation.
            const videos = document.getElementsByTagName('video');
            const audios = document.getElementsByTagName('audio');
            const video = videos.item(0);
            const audio = audios.item(0);
            const pip = document.pictureInPictureElement;
            if (!pip && !video && !audio) return null;
            const player = pip || (video && !audio && !videos.item(1) ? video
                : audio && !video && !audios.item(1) ? audio : primaryPlayer('video,audio'));
            if (!(player instanceof HTMLMediaElement) || !player.isConnected
                || player.error || player.ended || isPreview(player)) return null;
            const playing = isPlaying(player);
            if (!player.played.length
                && (!playing || player.readyState < HTMLMediaElement.HAVE_CURRENT_DATA)) return null;

            const metadata = navigator.mediaSession?.metadata;
            const text = (value, units) => typeof value === 'string'
                ? value.slice(0, units).replace(/[\uD800-\uDFFF]/gu, '\uFFFD') : '';
            const title = text(metadata?.title, {title_units});
            const artist = text(metadata?.artist, {artist_units});
            if (location.href !== {url}) return null;
            return {{ __proto__: null, title, artist, playing }};
        }})()"#
    )
}

fn parse(json: &str, devtools: bool) -> Option<Snapshot> {
    #[derive(Deserialize)]
    struct Evaluation {
        result: RemoteValue,
    }

    #[derive(Deserialize)]
    struct RemoteValue {
        value: Option<Snapshot>,
    }

    if json.len() > REPLY_LIMIT {
        return None;
    }
    let mut result: Snapshot = if devtools {
        serde_json::from_str::<Evaluation>(json)
            .ok()?
            .result
            .value?
    } else {
        serde_json::from_str(json).ok()?
    };
    result.title = clean(&result.title, TITLE_LIMIT);
    if result.title.is_empty() {
        result.title = "Astra media".into();
    }
    result.artist = clean(&result.artist, ARTIST_LIMIT);
    Some(result)
}

fn clean(value: &str, limit: usize) -> String {
    let cleaned: String = value
        .trim()
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect();
    cleaned.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_metadata_uses_the_generic_name() {
        let snapshot = parse(
            r#"{"result":{"value":{"title":"\u202e","artist":"","playing":true}}}"#,
            true,
        )
        .unwrap();
        assert_eq!(snapshot.title, "Astra media");
        assert!(snapshot.artist.is_empty());
        assert!(snapshot.playing);
    }

    #[test]
    fn metadata_is_bounded_and_single_line() {
        let json = serde_json::json!({
            "title": format!("\u{2067}{}", "😀".repeat(TITLE_LIMIT + 1)),
            "artist": " Name\u{202e}\nHere\u{0000} ",
            "playing": false
        });
        let snapshot = parse(&json.to_string(), false).unwrap();
        assert_eq!(snapshot.title, "😀".repeat(TITLE_LIMIT));
        assert_eq!(snapshot.artist, "NameHere");
        assert!(!snapshot.playing);
    }

    #[test]
    fn unusable_replies_do_not_create_a_session() {
        assert!(parse("null", false).is_none());
        assert!(parse(
            r#"{"result":{"type":"object","subtype":"null","value":null}}"#,
            true
        )
        .is_none());
        let json =
            serde_json::json!({"title": "x".repeat(REPLY_LIMIT), "artist": "", "playing": true});
        assert!(parse(&json.to_string(), false).is_none());
    }
}
