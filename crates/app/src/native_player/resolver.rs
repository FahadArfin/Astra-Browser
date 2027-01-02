use std::ffi::OsString;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use url::{Host, Url};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{Source, Tools};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(35);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(25);
const MAX_OUTPUT: usize = 2 * 1024 * 1024;

const YOUTUBE_DOMAINS: &[&str] = &["googlevideo.com"];
const TWITCH_DOMAINS: &[&str] = &["ttvnw.net", "twitchcdn.net"];
const YOUTUBE_FORMAT: &str = concat!(
    "bv*[height=1080][fps>=59][fps<=60][vcodec^=av01]+ba/",
    "bv*[height=1080][fps>=59][fps<=60]+ba/",
    "b[height=1080][fps>=59][fps<=60]/",
    "bv*[height<=1080][fps<=?60]+ba/",
    "b[height<=1080][fps<=?60]"
);
pub(super) struct Streams {
    pub initial: Vec<String>,
    pub options: std::collections::BTreeMap<u32, Vec<String>>,
    pub previews: Vec<super::preview::Sheet>,
}

const START_FAILED: &str = "Could not start the native video resolver.";
const UNAVAILABLE: &str = "No public stream was available for native playback.";
const INVALID_OUTPUT: &str = "The native video resolver did not return a supported media URL.";
const TIMED_OUT: &str = "The native video resolver timed out.";
const CANCELED: &str = "Native video playback was canceled.";

mod kick_live;
mod kick_vod;

fn streamlink_command(tools: &Tools, page: &str) -> Command {
    let mut command = Command::new(&tools.streamlink);
    command
        .args([
            "--no-config",
            "--no-plugin-cache",
            "--no-plugin-sideloading",
            "--webbrowser",
            "no",
            "--http-ignore-env",
            "--http-timeout",
            "8",
            "--loglevel",
            "none",
            "--json",
            "--",
        ])
        .arg(page);
    command
}

pub(super) fn resolve(
    tools: &Tools,
    source: &Source,
    cancel: &AtomicBool,
) -> Result<Streams, String> {
    let command = match source {
        Source::KickLive(page) => return kick_live::resolve(tools, page, cancel),
        Source::KickVod(page) => return kick_vod::resolve(tools, page, cancel),
        Source::Youtube(page) => {
            let mut command = Command::new(&tools.yt_dlp);
            command.args([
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
                "--print","%(formats.:.{protocol,acodec,vcodec,height,width,rows,columns,url,fps,fragments})j",
                "--get-url",
                "--format",
                YOUTUBE_FORMAT,
            ]);
            if let Some(node) = &tools.node {
                let mut runtime = OsString::from("node:");
                runtime.push(node.as_os_str());
                command.arg("--js-runtimes").arg(runtime);
            }
            command.arg("--").arg(page);
            command
        }
        Source::Twitch(page) => streamlink_command(tools, page),
    };

    let output = read_resolver_output(command, cancel)?;
    catalog(source, &output).map_err(str::to_owned)
}

fn catalog(source: &Source, output: &[u8]) -> Result<Streams, &'static str> {
    use serde_json::Value;
    use std::collections::BTreeMap;
    let mut options = BTreeMap::new();
    let mut previews = Vec::new();
    let initial = match source {
        Source::KickLive(_) | Source::KickVod(_) => return Err(INVALID_OUTPUT),
        Source::Youtube(_) => {
            let mut links = Vec::new();
            let mut formats = Vec::new();
            for line in output.split(|b| *b == b'\n') {
                if line.starts_with(b"[") {
                    formats =
                        serde_json::from_slice::<Vec<Value>>(line).map_err(|_| INVALID_OUTPUT)?;
                } else if !line.is_empty() {
                    links.extend_from_slice(line);
                    links.push(b'\n');
                }
            }
            let initial = parse_media_urls(&links, YOUTUBE_DOMAINS, 2)?;
            let audio = initial.get(1).map(String::as_str).or_else(|| {
                formats
                    .iter()
                    .rev()
                    .filter(|f| {
                        f["protocol"] == "https"
                            && f["vcodec"] == "none"
                            && f["acodec"].as_str().is_some_and(|c| c.starts_with("mp4a"))
                    })
                    .filter_map(|f| f["url"].as_str())
                    .find(|s| is_media_url(s, YOUTUBE_DOMAINS))
            });
            let mut scores = BTreeMap::new();
            for f in &formats {
                if f["protocol"] == "mhtml" && f["width"] == 160 {
                    let Some(cols) = f["columns"].as_u64().filter(|n| (1..=10).contains(n)) else {
                        continue;
                    };
                    let Some(rows) = f["rows"].as_u64().filter(|n| (1..=10).contains(n)) else {
                        continue;
                    };
                    let Some(fps) = f["fps"].as_f64().filter(|n| *n > 0. && *n <= 10.) else {
                        continue;
                    };
                    if let Some(sheets) = f["fragments"].as_array() {
                        for part in sheets.iter().take(1024) {
                            let Some(url) = part["url"]
                                .as_str()
                                .filter(|s| is_media_url(s, &["i.ytimg.com"]))
                            else {
                                break;
                            };
                            previews.push(super::preview::Sheet {
                                url: url.into(),
                                cols: cols as u32,
                                rows: rows as u32,
                                fps,
                            });
                        }
                    }
                }
                if f["protocol"] != "https" || f["vcodec"] == "none" {
                    continue;
                }
                let Some(height) = f["height"]
                    .as_u64()
                    .filter(|v| (100..=4320).contains(v))
                    .map(|v| v as u32)
                else {
                    continue;
                };
                let Some(url) = f["url"]
                    .as_str()
                    .filter(|s| is_media_url(s, YOUTUBE_DOMAINS))
                else {
                    continue;
                };
                let score = (
                    f["fps"].as_f64().unwrap_or(0.).min(60.) as u32,
                    f["vcodec"].as_str().is_some_and(|v| v.starts_with("av01")),
                );
                if scores.get(&height).is_some_and(|s| s >= &score) {
                    continue;
                }
                let mut pair = vec![url.to_owned()];
                if f["acodec"] == "none" {
                    let Some(a) = audio else { continue };
                    pair.push(a.to_owned());
                }
                options.insert(height, pair);
                scores.insert(height, score);
            }
            initial
        }
        Source::Twitch(page) => {
            let data: Value = serde_json::from_slice(output).map_err(|_| INVALID_OUTPUT)?;
            let streams = data["streams"].as_object().ok_or(INVALID_OUTPUT)?;
            let mut rates = BTreeMap::new();
            for (name, stream) in streams {
                let Some((h, rate)) = name.split_once('p') else {
                    continue;
                };
                let Some(height) = h.parse::<u32>().ok().filter(|n| (100..=4320).contains(n))
                else {
                    continue;
                };
                let fps = rate.parse::<u32>().unwrap_or(0);
                if rates.get(&height).is_some_and(|old| *old >= fps) {
                    continue;
                }
                let Some(url) = stream["url"]
                    .as_str()
                    .filter(|s| is_media_url(s, TWITCH_DOMAINS))
                else {
                    continue;
                };
                options.insert(height, vec![url.to_owned()]);
                rates.insert(height, fps);
            }
            let channel = page.rsplit('/').next().ok_or(INVALID_OUTPUT)?;
            previews.push(super::preview::Sheet {
                url: format!(
                    "https://static-cdn.jtvnw.net/previews-ttv/live_user_{channel}-160x90.jpg"
                ),
                cols: 1,
                rows: 1,
                fps: 0.,
            });
            options
                .range(..=1080)
                .next_back()
                .or_else(|| options.first_key_value())
                .map(|(_, v)| v.clone())
                .or_else(|| {
                    // Streamlink can expose a channel without named resolutions.
                    streams.get("best")?["url"]
                        .as_str()
                        .filter(|url| is_media_url(url, TWITCH_DOMAINS))
                        .map(|url| vec![url.to_owned()])
                })
                .ok_or(UNAVAILABLE)?
        }
    };
    Ok(Streams {
        initial,
        options,
        previews,
    })
}

fn read_resolver_output(
    mut command: Command,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, &'static str> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELED);
    }

    command
        .creation_flags(CREATE_NO_WINDOW)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .env_remove("SSLKEYLOGFILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut child, _job) = super::job::spawn(command).map_err(|_| START_FAILED)?;
    let stdout = child.stdout.take().ok_or(START_FAILED)?;
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("astra-media-resolver-output".into())
        .spawn(move || {
            let result = (|| {
                let mut output = Vec::new();
                stdout
                    .take((MAX_OUTPUT + 1) as u64)
                    .read_to_end(&mut output)
                    .map_err(|_| INVALID_OUTPUT)?;
                if output.len() > MAX_OUTPUT {
                    return Err(INVALID_OUTPUT);
                }
                let status = child.wait().map_err(|_| UNAVAILABLE)?;
                if !status.success() {
                    return Err(UNAVAILABLE);
                }
                Ok(output)
            })();
            let _ = send.send(result);
        })
        .map_err(|_| START_FAILED)?;

    // The worker wakes this thread as soon as the output and exit status are ready.
    // The job stays here so cancellation or timeout can end a blocked worker's child.
    let deadline = Instant::now() + RESOLVE_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELED);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(TIMED_OUT);
        }
        match receive.recv_timeout(remaining.min(CANCEL_CHECK_INTERVAL)) {
            Ok(result) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELED);
                }
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(INVALID_OUTPUT),
        }
    }
}

fn parse_media_urls(
    output: &[u8],
    domains: &[&str],
    max_urls: usize,
) -> Result<Vec<String>, &'static str> {
    let output = std::str::from_utf8(output).map_err(|_| INVALID_OUTPUT)?;
    let mut urls = Vec::new();
    for line in output.lines() {
        if urls.len() == max_urls || !is_media_url(line, domains) {
            return Err(INVALID_OUTPUT);
        }
        urls.push(line.to_owned());
    }
    if urls.is_empty() {
        return Err(INVALID_OUTPUT);
    }
    Ok(urls)
}

fn is_media_url(raw: &str, domains: &[&str]) -> bool {
    let Some(rest) = raw.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty()
        || authority.contains('@')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.port_or_known_default() != Some(443) || url.fragment().is_some() {
        return false;
    }
    let Some(Host::Domain(host)) = url.host() else {
        return false;
    };
    domains.iter().any(|&domain| {
        host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires local media tools and a public Kick URL in ASTRA_KICK_PROBE"]
    fn kick_manifest_probe() {
        let source = Source::parse(&std::env::var("ASTRA_KICK_PROBE").unwrap()).unwrap();
        assert!(matches!(source, Source::KickLive(_) | Source::KickVod(_)));
        let tools = Tools::discover(&source).unwrap();
        let streams = resolve(&tools, &source, &AtomicBool::new(false)).unwrap();
        assert_eq!(streams.initial.len(), 1);
        assert!(!streams.options.is_empty());
        eprintln!("Available heights: {:?}", streams.options.keys());
    }

    #[test]
    fn quality_options_keep_audio_and_reject_untrusted_variants() {
        let source = Source::Youtube(String::new());
        let data=br#"[{"height":720,"protocol":"https","vcodec":"av01","acodec":"none","url":"https://v.googlevideo.com/720"},{"height":480,"protocol":"https","vcodec":"av01","url":"https://evil.invalid/video"}]
https://v.googlevideo.com/1080
https://a.googlevideo.com/audio
"#;
        let streams = catalog(&source, data).unwrap();
        assert_eq!(streams.options.len(), 1);
        assert_eq!(
            streams.options[&720],
            [
                "https://v.googlevideo.com/720",
                "https://a.googlevideo.com/audio"
            ]
        );
    }

    #[test]
    fn twitch_prefers_highest_fps_per_height_and_starts_at_most_1080_when_possible() {
        let data=br#"{"streams":{"720p30":{"url":"https://edge.ttvnw.net/low"},"720p60":{"url":"https://edge.ttvnw.net/high"},"1440p60":{"url":"https://edge.ttvnw.net/source"},"best":{"url":"https://edge.ttvnw.net/source"}}}"#;
        let streams = catalog(
            &Source::Twitch("https://www.twitch.tv/example".into()),
            data,
        )
        .unwrap();
        assert_eq!(streams.initial, ["https://edge.ttvnw.net/high"]);
        assert_eq!(streams.options.len(), 2);
    }

    #[test]
    fn twitch_uses_a_trusted_best_url_when_no_resolution_is_listed() {
        let source = Source::Twitch("https://www.twitch.tv/example".into());
        let data = br#"{"streams":{"live":{"url":"https://edge.ttvnw.net/live"},"best":{"url":"https://edge.ttvnw.net/live"}}}"#;
        let streams = catalog(&source, data).unwrap();
        assert_eq!(streams.initial, ["https://edge.ttvnw.net/live"]);
        assert!(streams.options.is_empty());

        let untrusted = br#"{"streams":{"best":{"url":"https://evil.invalid/live"}}}"#;
        assert_eq!(catalog(&source, untrusted).err(), Some(UNAVAILABLE));
    }

    #[test]
    fn youtube_media_urls_preserve_video_then_audio_and_signature() {
        let video = "https://rr1---sn-test.googlevideo.com/videoplayback?sig=ABC%2F%3D";
        let audio = "https://rr2---sn-test.googlevideo.com/videoplayback?sig=DEF%2B%3D";
        let output = format!("{video}\r\n{audio}\r\n");
        assert_eq!(
            parse_media_urls(output.as_bytes(), YOUTUBE_DOMAINS, 2).unwrap(),
            [video, audio]
        );
    }

    #[test]
    fn twitch_requires_one_url_from_its_media_domains() {
        let stream = "https://video-weaver.example.hls.ttvnw.net/v1/playlist/live.m3u8";
        assert_eq!(
            parse_media_urls(stream.as_bytes(), TWITCH_DOMAINS, 1).unwrap(),
            [stream]
        );
        let extra = format!("{stream}\n{stream}");
        assert_eq!(
            parse_media_urls(extra.as_bytes(), TWITCH_DOMAINS, 1),
            Err(INVALID_OUTPUT)
        );
        assert!(!is_media_url(stream, YOUTUBE_DOMAINS));
    }

    #[test]
    fn media_urls_reject_unsupported_schemes_hosts_and_authorities() {
        for url in [
            "http://media.googlevideo.com/video",
            "https://googlevideo.com.example.com/video",
            "https://notgooglevideo.com/video",
            "https://googlevideo.com@evil.test/video",
            "https://viewer@media.googlevideo.com/video",
            "https://@media.googlevideo.com/video",
            "https://media.googlevideo.com:8443/video",
            "https://media.googlevideo.com/video#fragment",
            "https://media.googlevideo.com/vi\tdeo",
            "https://media.googlevideo.com\\@evil.test/video",
            "https://127.0.0.1/video",
            "file:///video",
        ] {
            assert!(!is_media_url(url, YOUTUBE_DOMAINS), "{url}");
        }
    }

    #[test]
    fn malformed_resolver_output_is_reported_without_output_contents() {
        for output in [b"".as_slice(), b"warning: secret output", b"\xff"] {
            assert_eq!(
                parse_media_urls(output, YOUTUBE_DOMAINS, 2),
                Err(INVALID_OUTPUT)
            );
        }
    }
}
