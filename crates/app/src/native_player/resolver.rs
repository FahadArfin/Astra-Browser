use std::ffi::OsString;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use url::{Host, Url};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{Source, Tools};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(35);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_OUTPUT: usize = 32 * 1024;

const YOUTUBE_DOMAINS: &[&str] = &["googlevideo.com"];
const TWITCH_DOMAINS: &[&str] = &["ttvnw.net", "twitchcdn.net"];
const YOUTUBE_FORMAT: &str = concat!(
    "bv*[height=1080][fps>=59][fps<=60][vcodec^=av01]+ba/",
    "bv*[height=1080][fps>=59][fps<=60]+ba/",
    "b[height=1080][fps>=59][fps<=60]/",
    "bv*[height<=1080][fps<=?60]+ba/",
    "b[height<=1080][fps<=?60]"
);
const TWITCH_QUALITIES: &str = "1080p60,1080p,720p60,720p,480p60,480p,360p,160p,best";

const START_FAILED: &str = "Could not start the native video resolver.";
const UNAVAILABLE: &str = "No public stream was available for native playback.";
const INVALID_OUTPUT: &str = "The native video resolver did not return a supported media URL.";
const TIMED_OUT: &str = "The native video resolver timed out.";
const CANCELED: &str = "Native video playback was canceled.";

pub(super) fn resolve(
    tools: &Tools,
    source: &Source,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let (mut command, domains, max_urls) = match source {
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
            (command, YOUTUBE_DOMAINS, 2)
        }
        Source::Twitch(page) => {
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
                    "--stream-url",
                    "--",
                ])
                .arg(page)
                .arg(TWITCH_QUALITIES);
            (command, TWITCH_DOMAINS, 1)
        }
    };

    let output = read_resolver_output(&mut command, cancel)?;
    parse_media_urls(&output, domains, max_urls).map_err(str::to_owned)
}

fn read_resolver_output(
    command: &mut Command,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, &'static str> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELED);
    }

    let job = resolver_job()?;
    let mut child = command
        .creation_flags(CREATE_NO_WINDOW)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .env_remove("SSLKEYLOGFILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| START_FAILED)?;
    // SAFETY: Both handles are live and owned in this function.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        return Err(START_FAILED);
    }
    let stdout = child.stdout.take().ok_or(START_FAILED)?;
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("astra-media-resolver-output".into())
        .spawn(move || {
            let mut output = Vec::new();
            let read = stdout
                .take((MAX_OUTPUT + 1) as u64)
                .read_to_end(&mut output)
                .map(|_| output);
            let _ = send.send(read);
        })
        .map_err(|_| START_FAILED)?;

    let deadline = Instant::now() + RESOLVE_TIMEOUT;
    let mut output = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELED);
        }
        if Instant::now() >= deadline {
            return Err(TIMED_OUT);
        }
        if output.is_none() {
            match receive.try_recv() {
                Ok(Ok(bytes)) if bytes.len() <= MAX_OUTPUT => output = Some(bytes),
                Err(mpsc::TryRecvError::Empty) => {}
                _ => return Err(INVALID_OUTPUT),
            }
        }
        if let Some(status) = child.try_wait().map_err(|_| UNAVAILABLE)? {
            if !status.success() {
                return Err(UNAVAILABLE);
            }
            if let Some(bytes) = output {
                return Ok(bytes);
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn resolver_job() -> Result<OwnedHandle, &'static str> {
    // SAFETY: Null attributes and name create a private, non-inheritable job.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(START_FAILED);
    }
    // SAFETY: Successful creation transfers ownership of the handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The size and pointer match the job information class.
    let applied = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    };
    if applied == 0 {
        return Err(START_FAILED);
    }
    Ok(job)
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
