use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

use serde_json::Value;
use url::Url;

use super::{
    is_media_url, read_resolver_output, streamlink_command, Streams, Tools, INVALID_OUTPUT,
    UNAVAILABLE,
};

const LIVE_DOMAINS: &[&str] = &[
    "playlist.live-video.net",
    "hls.live-video.net",
    "playback.live-video.net",
];

pub(super) fn resolve(tools: &Tools, page: &str, cancel: &AtomicBool) -> Result<Streams, String> {
    let output = read_resolver_output(streamlink_command(tools, page), cancel)?;
    catalog(&output).map_err(str::to_owned)
}

fn catalog(output: &[u8]) -> Result<Streams, &'static str> {
    let data: Value = serde_json::from_slice(output).map_err(|_| INVALID_OUTPUT)?;
    if data["plugin"] != "kick" {
        return Err(INVALID_OUTPUT);
    }
    let streams = data["streams"].as_object().ok_or(INVALID_OUTPUT)?;
    let mut options = BTreeMap::new();
    let mut rates = BTreeMap::new();

    for (name, stream) in streams {
        let Some((height, fps)) = quality(name) else {
            continue;
        };
        let Some(url) = trusted_playlist(stream) else {
            continue;
        };
        if rates.get(&height).is_some_and(|previous| *previous >= fps) {
            continue;
        }
        options.insert(height, vec![url.to_owned()]);
        rates.insert(height, fps);
    }

    let initial = options
        .range(..=1080)
        .next_back()
        .or_else(|| options.first_key_value())
        .map(|(_, urls)| urls.clone())
        .or_else(|| {
            let url = trusted_playlist(streams.get("best")?)?;
            Some(vec![url.to_owned()])
        })
        .ok_or(UNAVAILABLE)?;

    Ok(Streams {
        initial,
        options,
        previews: Vec::new(),
    })
}

fn quality(name: &str) -> Option<(u32, u32)> {
    let (height, fps) = name.split_once('p')?;
    let height = height.parse().ok().filter(|n| (100..=4320).contains(n))?;
    let fps = if fps.is_empty() { 0 } else { fps.parse().ok()? };
    Some((height, fps))
}

fn trusted_playlist(stream: &Value) -> Option<&str> {
    if stream["type"] != "hls" {
        return None;
    }
    let raw = stream["url"].as_str()?;
    (is_media_url(raw, LIVE_DOMAINS) && Url::parse(raw).ok()?.path().ends_with(".m3u8"))
        .then_some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kick_live_catalog_prefers_video_up_to_1080p_and_highest_frame_rate() {
        let output = br#"{"plugin":"kick","streams":{
            "480p":{"type":"hls","url":"https://edge.hls.live-video.net/v1/playlist/480.m3u8"},
            "1080p30":{"type":"hls","url":"https://edge.playlist.live-video.net/v1/playlist/1080p30.m3u8"},
            "1080p60":{"type":"hls","url":"https://edge.playlist.live-video.net/v1/playlist/1080p60.m3u8?sig=A%2FB%3D"},
            "2160p60":{"type":"hls","url":"https://edge.playlist.live-video.net/v1/playlist/2160p60.m3u8"},
            "720p60":{"type":"hls","url":"https://edge.playlist.live-video.net.evil.test/720p60.m3u8"}
        }}"#;

        let streams = catalog(output).unwrap();
        assert_eq!(
            streams.initial,
            ["https://edge.playlist.live-video.net/v1/playlist/1080p60.m3u8?sig=A%2FB%3D"]
        );
        assert_eq!(
            streams.options.keys().copied().collect::<Vec<_>>(),
            [480, 1080, 2160]
        );
        assert!(streams.previews.is_empty());
    }

    #[test]
    fn kick_live_fallback_requires_a_trusted_hls_playlist() {
        for raw in [
            "http://edge.playlist.live-video.net/live.m3u8",
            "https://account@edge.playlist.live-video.net/live.m3u8",
            "https://edge.playlist.live-video.net:444/live.m3u8",
            "https://edge.playlist.live-video.net/live.mp4?type=.m3u8",
            "https://upload.live-video.net/live.m3u8",
            "https://kick.com/live.m3u8",
        ] {
            let output = serde_json::json!({
                "plugin": "kick",
                "streams": {"best": {"type": "hls", "url": raw}}
            });
            assert_eq!(
                catalog(output.to_string().as_bytes()).err(),
                Some(UNAVAILABLE)
            );
        }

        let output = br#"{"plugin":"kick","streams":{"best":{
            "type":"hls","url":"https://edge.playback.live-video.net/api/video/v1/live.m3u8"
        }}}"#;
        let streams = catalog(output).unwrap();
        assert!(streams.options.is_empty());
        assert_eq!(
            streams.initial,
            ["https://edge.playback.live-video.net/api/video/v1/live.m3u8"]
        );
    }
}
