use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use serde_json::Value;
use url::Url;

use super::{is_media_url, read_resolver_output, Streams, Tools, INVALID_OUTPUT, UNAVAILABLE};

// Kick VODs use a specific CloudFront distribution and MediaTailor namespace.
const KICK_VOD_CDN: &str = "d26yk4zpyhjeeq.cloudfront.net";
const KICK_RECORDINGS: &str = "stream.kick.com";
const KICK_MANIFEST: &str = "web.kick.com";

pub(super) fn resolve(tools: &Tools, page: &str, cancel: &AtomicBool) -> Result<Streams, String> {
    let video_id = page.rsplit('/').next().ok_or(INVALID_OUTPUT)?;
    let mut command = Command::new(&tools.yt_dlp);
    command
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-cookies",
            "--no-cookies-from-browser",
            "--no-playlist",
            "--no-js-runtimes",
            "--no-remote-components",
            "--socket-timeout",
            "8",
            "--retries",
            "0",
            "--extractor-retries",
            "0",
            "--ies",
            "kick:vod",
            "--print",
            "%(.{extractor_key,id,availability,is_live})j",
            "--print",
            "%(formats.:.{protocol,vcodec,acodec,height,fps,tbr,has_drm,url})j",
            "--",
        ])
        .arg(page);

    let output = read_resolver_output(command, cancel)?;
    catalog(video_id, &output).map_err(str::to_owned)
}

fn catalog(video_id: &str, output: &[u8]) -> Result<Streams, &'static str> {
    let mut lines = output
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty());
    let info: Value =
        serde_json::from_slice(lines.next().ok_or(INVALID_OUTPUT)?).map_err(|_| INVALID_OUTPUT)?;
    let formats: Vec<Value> =
        serde_json::from_slice(lines.next().ok_or(INVALID_OUTPUT)?).map_err(|_| INVALID_OUTPUT)?;
    if lines.next().is_some() || info["extractor_key"] != "KickVOD" || info["id"] != video_id {
        return Err(INVALID_OUTPUT);
    }
    if info["availability"] != "public" || info["is_live"] != false {
        return Err(UNAVAILABLE);
    }

    let mut options = BTreeMap::new();
    let mut scores = BTreeMap::new();
    for format in formats {
        if !matches!(format["protocol"].as_str(), Some("m3u8" | "m3u8_native"))
            || format["has_drm"] == true
            || !["vcodec", "acodec"].iter().all(|codec| {
                format[*codec]
                    .as_str()
                    .is_some_and(|name| !name.is_empty() && name != "none")
            })
        {
            continue;
        }
        let Some(height) = format["height"]
            .as_u64()
            .filter(|height| (100..=4320).contains(height))
            .map(|height| height as u32)
        else {
            continue;
        };
        let Some(url) = format["url"].as_str().filter(|url| is_recording_url(url)) else {
            continue;
        };
        let score = (
            format["fps"].as_f64().unwrap_or_default(),
            format["tbr"].as_f64().unwrap_or_default(),
        );
        if scores.get(&height).is_some_and(|prior| *prior >= score) {
            continue;
        }
        scores.insert(height, score);
        options.insert(height, vec![url.to_owned()]);
    }

    let initial = options
        .range(..=1080)
        .next_back()
        .or_else(|| options.first_key_value())
        .ok_or(UNAVAILABLE)?
        .1
        .clone();
    Ok(Streams {
        initial,
        options,
        previews: Vec::new(),
    })
}

fn is_recording_url(raw: &str) -> bool {
    if !is_media_url(raw, &[KICK_VOD_CDN, KICK_RECORDINGS, KICK_MANIFEST]) {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let path = url.path();
    if !path.ends_with(".m3u8") {
        return false;
    }
    match url.host_str() {
        Some(KICK_VOD_CDN) => path
            .strip_prefix("/v1/manifest/")
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(_, path)| path.starts_with("production-kick-vod/")),
        Some(KICK_RECORDINGS) => path.contains("/ivs/v1/") && path.contains("/media/hls/"),
        Some(KICK_MANIFEST) => path == "/api/v1/stream/manifest.m3u8",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VOD: &str = "00000000-0000-4000-8000-000000000000";
    const VOD_ROOT: &str =
        "https://d26yk4zpyhjeeq.cloudfront.net/v1/manifest/site/production-kick-vod/recording";

    fn info(availability: &str, is_live: bool) -> Value {
        json!({"extractor_key": "KickVOD", "id": VOD, "availability": availability, "is_live": is_live})
    }

    fn format(height: u32, fps: u32, url: &str) -> Value {
        json!({"protocol": "m3u8_native", "vcodec": "avc1", "acodec": "mp4a", "height": height, "fps": fps, "url": url})
    }

    fn output(info: &Value, formats: &[Value]) -> String {
        format!("{info}\r\n{}\r\n", json!(formats))
    }

    #[test]
    fn quality_catalog_prefers_fps_and_caps_startup_quality() {
        let low = format!("{VOD_ROOT}/low.m3u8");
        let high = format!("{VOD_ROOT}/high.m3u8?signature=EXAMPLE%2F");
        let source = format!("{VOD_ROOT}/source.m3u8");
        let streams = catalog(
            VOD,
            output(
                &info("public", false),
                &[
                    format(720, 30, &low),
                    format(720, 60, &high),
                    format(1440, 60, &source),
                ],
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(streams.initial, [high.as_str()]);
        assert_eq!(streams.options[&720], [high.as_str()]);
        assert_eq!(streams.options[&1440], [source.as_str()]);
    }

    #[test]
    fn rejects_live_private_incomplete_and_wrong_video_metadata() {
        for metadata in [
            info("public", true),
            info("subscriber_only", false),
            info("private", false),
        ] {
            assert_eq!(
                catalog(VOD, output(&metadata, &[]).as_bytes()).err(),
                Some(UNAVAILABLE)
            );
        }
        let mut metadata = info("public", false);
        metadata["is_live"] = Value::Null;
        assert_eq!(
            catalog(VOD, output(&metadata, &[]).as_bytes()).err(),
            Some(UNAVAILABLE)
        );
        assert_eq!(
            catalog("another-video", output(&metadata, &[]).as_bytes()).err(),
            Some(INVALID_OUTPUT)
        );
    }

    #[test]
    fn accepts_only_expected_kick_playlist_hosts_and_paths() {
        let cdn_url = format!("{VOD_ROOT}/0.m3u8");
        for url in [
            cdn_url.as_str(),
            "https://stream.kick.com/site/ivs/v1/recording/media/hls/720p60/playlist.m3u8",
            "https://web.kick.com/api/v1/stream/manifest.m3u8?init=EXAMPLE",
        ] {
            assert!(is_recording_url(url), "{url}");
        }
        for url in [
            "https://cloudfront.net/v1/manifest/site/production-kick-vod/a.m3u8",
            "https://other.cloudfront.net/v1/manifest/site/production-kick-vod/a.m3u8",
            "https://d26yk4zpyhjeeq.cloudfront.net/v1/manifest/site/unrelated/a.m3u8",
            "https://d26yk4zpyhjeeq.cloudfront.net.invalid/v1/manifest/site/production-kick-vod/a.m3u8",
            "https://sub.stream.kick.com/site/ivs/v1/recording/media/hls/720p60/playlist.m3u8",
            "https://viewer@web.kick.com/api/v1/stream/manifest.m3u8",
            "https://web.kick.com:8443/api/v1/stream/manifest.m3u8",
            "https://web.kick.com/api/v1/stream/manifest.m3u8#fragment",
            "https://web.kick.com/api/v1/another.m3u8",
            "http://web.kick.com/api/v1/stream/manifest.m3u8",
            "https://stream.kick.com/site/ivs/v1/recording/media/hls/segment.ts",
        ] {
            assert!(!is_recording_url(url), "{url}");
        }
    }

    #[test]
    fn ignores_audio_only_protected_and_non_hls_formats() {
        let url = format!("{VOD_ROOT}/0.m3u8");
        let mut audio = format(720, 60, &url);
        audio["vcodec"] = json!("none");
        let mut drm = format(720, 60, &url);
        drm["has_drm"] = json!(true);
        let mut non_hls = format(720, 60, &url);
        non_hls["protocol"] = json!("https");
        let data = output(&info("public", false), &[audio, drm, non_hls]);
        assert_eq!(catalog(VOD, data.as_bytes()).err(), Some(UNAVAILABLE));
    }
}
