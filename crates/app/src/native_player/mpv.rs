use super::{Source, Tools};
use crate::webrust2_routes::PlayerWindow;
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{self, Child, Command, ExitStatus, Stdio},
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
        SECURITY_IDENTIFICATION,
    },
    System::{
        Pipes::{
            CreateNamedPipeW, GetNamedPipeClientProcessId, PeekNamedPipe,
            PIPE_REJECT_REMOTE_CLIENTS,
        },
        Threading::CREATE_NO_WINDOW,
    },
};

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const MAX_LOAD_BYTES: usize = 16 * 1024;
const LOAD_REQUEST_ID: u64 = 1;
const POLL: Duration = Duration::from_millis(50);
const IPC_START_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const IPC_ERROR: &str = "Lost the connection to the native player.";

pub(super) fn play(
    tools: &Tools,
    source: &Source,
    streams: super::resolver::Streams,
    cancel: &AtomicBool,
    launch: Option<SyncSender<PlayerWindow>>,
    control: super::Control,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let request = load_request(source, &streams.initial, 0.)?;
    let mut playback = Playback::new(source, streams);
    let (server, mut client) =
        private_pipe().map_err(|_| "Could not create the native player connection.")?;
    let controls = Controls::create().ok();
    let mut command = Command::new(&tools.mpv);
    command.args(player_args(source));
    if let Some(script) = &controls {
        let mut arg = std::ffi::OsString::from("--script=");
        arg.push(&script.path);
        command.arg("--osc=no").arg(arg);
        if matches!(source, Source::Twitch(_) | Source::KickLive(_)) {
            command.arg("--script-opts=astra-live=yes");
        }
    } else {
        command.args([
            "--osc=yes",
            "--script-opts=osc-layout=bottombar,osc-visibility=always",
        ]);
    }
    command
        .arg(format!("--wid={}", control.hwnd as u32))
        .arg(if control.muted {
            "--mute=yes"
        } else {
            "--mute=no"
        })
        .stdin(Stdio::from(server))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let (mut child, _job) = super::job::spawn(command).map_err(|_| "Could not start mpv.")?;
    let _lease = crate::metrics::players::Lease::mpv(&child, control.hwnd);

    let result = client
        .write_all(&request)
        .map_err(|_| IPC_ERROR.to_owned())
        .and_then(|()| {
            monitor(
                &mut child,
                &mut client,
                cancel,
                launch,
                &control,
                &mut playback,
                controls.is_some(),
            )
        });
    if !matches!(child.try_wait(), Ok(Some(_))) {
        // Older Windows builds of mpv do not quit solely on disconnection.
        let _ = client.write_all(b"{\"command\":[\"quit\"]}\n");
        let deadline = Instant::now() + EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return result;
            }
            let _ = read_pending(&mut client, &mut [0_u8; 4096]);
            thread::sleep(POLL);
        }
        if child.kill().is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
            return Err("Could not stop mpv.".into());
        }
        child
            .wait()
            .map_err(|_| "Could not confirm that mpv closed.")?;
    }
    result
}

fn player_args(source: &Source) -> impl Iterator<Item = &'static str> {
    let profile = match source {
        Source::Youtube(_) => [
            "--title=Astra Native Player - YouTube | ${height}p ${container-fps} fps | ${audio-codec-name} | ${time-pos}",
            "--force-media-title=YouTube",
            "--demuxer-max-bytes=8MiB",
            "--demuxer-max-back-bytes=1MiB",
            "--cache-secs=20",
        ],
        Source::Twitch(_) => [
            "--title=Astra Native Player - Twitch | ${height}p ${container-fps} fps | ${audio-codec-name} | ${time-pos}",
            "--force-media-title=Twitch",
            "--demuxer-max-bytes=2MiB",
            "--demuxer-max-back-bytes=0",
            "--cache-secs=2",
        ],
        Source::KickLive(_) => [
            "--title=Astra Native Player - Kick Live | ${height}p ${container-fps} fps | ${audio-codec-name} | ${time-pos}",
            "--force-media-title=Kick Live",
            "--demuxer-max-bytes=2MiB",
            "--demuxer-max-back-bytes=0",
            "--cache-secs=2",
        ],
        Source::KickVod(_) => [
            "--title=Astra Native Player - Kick VOD | ${height}p ${container-fps} fps | ${audio-codec-name} | ${time-pos}",
            "--force-media-title=Kick VOD",
            "--demuxer-max-bytes=8MiB",
            "--demuxer-max-back-bytes=1MiB",
            "--cache-secs=20",
        ],
    };
    [
        "--no-config",
        "--no-ytdl",
        "--terminal=no",
        "--input-ipc-client=fd://0",
        "--idle=once",
        "--input-cursor=yes",
        "--keep-open=yes",
        "--no-window-dragging",
        "--vo=gpu-next",
        "--gpu-api=d3d11",
        "--gpu-context=d3d11",
        "--hwdec=d3d11va",
        "--vd-lavc-threads=1",
        "--hwdec-extra-frames=3",
        "--swapchain-depth=1",
        "--cache-pause-wait=0.5",
        "--audio-buffer=0.1",
        "--volume-max=100",
        "--load-stats-overlay=no",
        "--load-console=no",
        "--load-select=no",
        "--load-auto-profiles=no",
        "--demuxer-lavf-probesize=512KiB",
        "--demuxer-lavf-analyzeduration=1",
        "--cache=yes",
        "--cache-on-disk=no",
        "--demuxer-donate-buffer=no",
    ]
    .into_iter()
    .chain(profile)
}

fn load_request(source: &Source, urls: &[String], position: f64) -> Result<Vec<u8>, String> {
    let mut options = serde_json::Map::new();
    let media = match (source, urls) {
        (_, [media]) => media,
        (Source::Youtube(_), [video, audio]) => {
            // An append operation treats the entire signed URL as one path.
            options.insert("audio-files-append".into(), json!(audio));
            video
        }
        _ => return Err("The resolver returned an unexpected set of media streams.".into()),
    };
    if matches!(source, Source::Youtube(_) | Source::KickVod(_)) && position > 0. {
        options.insert("start".into(), json!(position.to_string()));
    }
    let command = if options.is_empty() {
        json!(["loadfile", media])
    } else {
        json!(["loadfile", media, "replace", -1, options])
    };
    let mut request =
        serde_json::to_vec(&json!({"command": command, "request_id": LOAD_REQUEST_ID}))
            .map_err(|_| "Could not prepare the native player request.")?;
    // Keep both load and quit writes inside the pipe buffer even before mpv reads.
    if request.len() >= MAX_LOAD_BYTES {
        return Err("The resolver returned an oversized media address.".into());
    }
    request.push(b'\n');
    Ok(request)
}

// Hold the file read-shared only while mpv runs so another process cannot
// replace the embedded script between creation and the player's first read.
struct Controls {
    path: std::path::PathBuf,
    file: Option<File>,
}
impl Controls {
    fn create() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("astra-{:032x}.lua", random_id()?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(1)
            .open(&path)?;
        if let Err(error) = file.write_all(include_bytes!("controls.lua")) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        Ok(Self {
            path,
            file: Some(file),
        })
    }
}
impl Drop for Controls {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}
pub(super) fn random_id() -> io::Result<u128> {
    let mut random = 0_u128;
    // SAFETY: BCrypt writes exactly the specified number of bytes to random.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            (&mut random as *mut u128).cast(),
            size_of::<u128>() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other("Could not generate an IPC pipe name"));
    }
    Ok(random)
}
fn private_pipe() -> io::Result<(OwnedHandle, File)> {
    let random = random_id()?;
    let name = format!(r"\\.\pipe\AstraNativePlayer-{random:032x}");
    let wide_name: Vec<_> = name.encode_utf16().chain([0]).collect();
    // SAFETY: name is NUL-terminated. The default security descriptor is sufficient
    // because only a single local instance can connect, and we verify its client.
    let server = unsafe {
        CreateNamedPipeW(
            wide_name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            std::ptr::null(),
        )
    };
    if server == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateNamedPipeW transferred this handle to Astra on success.
    let server = unsafe { OwnedHandle::from_raw_handle(server) };
    let client = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name)?;
    let mut client_pid = 0;
    // SAFETY: server stays open and client_pid is valid writable storage.
    if unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut client_pid) } == 0
        || client_pid != process::id()
    {
        return Err(io::Error::other("Unexpected IPC client"));
    }
    // The child inherits only the already-connected server end as standard input.
    Ok((server, client))
}

fn read_pending(client: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut available = 0;
    // SAFETY: the pipe and output storage stay valid. Only this worker reads it.
    if unsafe {
        PeekNamedPipe(
            client.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let count = buffer.len().min(available as usize);
    if count == 0 {
        Ok(0)
    } else {
        client.read(&mut buffer[..count])
    }
}

struct Playback<'a> {
    source: &'a Source,
    urls: Vec<String>,
    options: std::collections::BTreeMap<u32, Vec<String>>,
    preview: Option<super::preview::Worker>,
    fps: f64,
    previous: Option<Vec<String>>,
    position: f64,
}
impl<'a> Playback<'a> {
    fn new(source: &'a Source, streams: super::resolver::Streams) -> Self {
        let fps = streams.previews.first().map_or(-1., |s| s.fps);
        Self {
            source,
            urls: streams.initial,
            options: streams.options,
            preview: super::preview::Worker::new(streams.previews),
            fps,
            previous: None,
            position: 0.,
        }
    }
    fn announce(&self, client: &mut File) -> Result<(), String> {
        let heights = self
            .options
            .keys()
            .rev()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        for (id, name) in [
            (3, "user-data/astra-quality"),
            (4, "user-data/astra-preview"),
            (5, "core-idle"),
            (6, "audio-out-params"),
            (7, "mute"),
        ] {
            writeln!(
                client,
                "{}",
                json!({"command":["observe_property",id,name]})
            )
            .map_err(|_| IPC_ERROR)?;
        }
        writeln!(
            client,
            "{}",
            json!({"command":["script-message","astra-catalog",heights,self.fps.to_string()]})
        )
        .map_err(|_| IPC_ERROR)?;
        Ok(())
    }
    fn reload(&self, client: &mut File) -> Result<(), String> {
        client
            .write_all(&load_request(self.source, &self.urls, self.position)?)
            .map_err(|_| IPC_ERROR.to_owned())
    }
    fn property(&mut self, msg: &Value, client: &mut File) -> Result<(), String> {
        let data = &msg["data"];
        if msg["name"] == "user-data/astra-quality" && self.previous.is_none() {
            if let Some(urls) = data["height"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .and_then(|h| self.options.get(&h))
            {
                self.position = data["position"].as_f64().unwrap_or(0.).clamp(0., 604800.);
                if *urls != self.urls {
                    self.previous = Some(std::mem::replace(&mut self.urls, urls.clone()));
                    self.reload(client)?;
                }
            }
        } else if msg["name"] == "user-data/astra-preview" {
            if data["clear"] == true {
                if let Some(worker) = &mut self.preview {
                    worker.displayed = None;
                }
            }
            if let (Some(worker), Some(key)) = (
                &self.preview,
                data["key"].as_u64().and_then(|v| u32::try_from(v).ok()),
            ) {
                let _ = worker.request.send(key);
            }
        }
        Ok(())
    }
    fn preview_ready(&mut self, client: &mut File) -> Result<(), String> {
        if let Some(worker) = &mut self.preview {
            if let Ok(tile) = worker.ready.try_recv() {
                writeln!(client,"{}",json!({"command":["script-message","astra-tile",tile.key.to_string(),tile.path.to_string_lossy()]})).map_err(|_|IPC_ERROR)?;
                worker.displayed = Some(tile);
            }
        }
        Ok(())
    }
}

fn monitor(
    child: &mut Child,
    client: &mut File,
    cancel: &AtomicBool,
    mut launch: Option<SyncSender<PlayerWindow>>,
    control: &super::Control,
    playback: &mut Playback,
    custom_controls: bool,
) -> Result<(), String> {
    let deadline = Instant::now() + IPC_START_TIMEOUT;
    let mut reply = Vec::new();
    let mut playing = false;
    // The initial value reflects the embedded window, not a user request.
    let mut fullscreen = None;
    let mut idle = true;
    let mut has_audio = false;
    let mut muted = true;
    let mut buffer = [0_u8; 4096];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(status) = child.try_wait().map_err(|_| IPC_ERROR)? {
            return exit_result(status);
        }
        playback.preview_ready(client)?;
        while let Ok(command) = control.commands.try_recv() {
            let args = match command {
                super::Command::Text(text) => {
                    json!(text.split_ascii_whitespace().collect::<Vec<_>>())
                }
                super::Command::TabVolume(percent) if custom_controls => {
                    json!(["script-message", "astra-volume", percent.to_string(), "tab"])
                }
                super::Command::TabVolume(percent) => json!(["add", "volume", percent]),
            };
            let line = json!({"command":args});
            writeln!(client, "{line}").map_err(|_| IPC_ERROR)?;
        }
        match read_pending(client, &mut buffer) {
            Ok(count) => {
                reply.extend_from_slice(&buffer[..count]);
                while let Some(end) = reply.iter().position(|&byte| byte == b'\n') {
                    let message = serde_json::from_slice::<Value>(&reply[..end]);
                    reply.drain(..=end);
                    if let Ok(message) = message {
                        if message["event"] == "property-change" {
                            playback.property(&message, client)?;
                            match message["name"].as_str() {
                                Some("core-idle") => {
                                    idle = message["data"].as_bool().unwrap_or(true)
                                }
                                Some("audio-out-params") => has_audio = message["data"].is_object(),
                                Some("mute") => muted = message["data"].as_bool().unwrap_or(true),
                                _ => {}
                            }
                            control
                                .audio
                                .store(!idle && has_audio && !muted, Ordering::Relaxed);
                        }
                        if message["event"] == "playback-restart" {
                            playback.previous = None;
                            if !playing {
                                playback.announce(client)?;
                            }
                        }
                        if (message["event"] == "end-file" && message["reason"] == "error")
                            || (message["request_id"] == LOAD_REQUEST_ID
                                && message["error"] != "success")
                        {
                            if let Some(previous) = playback.previous.take() {
                                playback.urls = previous;
                                playback.reload(client)?;
                                continue;
                            }
                        }
                        if message["event"] == "property-change" && message["name"] == "fullscreen"
                        {
                            if let Some(value) = message["data"].as_bool() {
                                if fullscreen.replace(value).is_some_and(|old| old != value) {
                                    control.fullscreen.store(true, Ordering::Relaxed);
                                }
                            }
                        }
                        if message["request_id"].as_u64() == Some(LOAD_REQUEST_ID)
                            && message["error"].as_str() != Some("success")
                        {
                            return Err("mpv rejected the media request.".into());
                        }
                        if message["event"] == "end-file" && message["reason"] == "error" {
                            return Err("mpv could not play this stream.".into());
                        }
                        // Only offer to release the source tab after actual playback starts.
                        if !playing && message["event"] == "playback-restart" {
                            control.playing.store(true, Ordering::Relaxed);
                            if let (Some(tx), Some(window)) =
                                (launch.take(), PlayerWindow::native(child))
                            {
                                let _ = tx.send(window);
                            }
                            playing = true;
                            client
                                .write_all(
                                    b"{\"command\":[\"observe_property\",2,\"fullscreen\"]}\n",
                                )
                                .map_err(|_| IPC_ERROR)?;
                        }
                    }
                }
                if reply.len() >= MAX_LOAD_BYTES {
                    return Err(IPC_ERROR.into());
                }
                if !playing && Instant::now() >= deadline {
                    return Err("mpv did not start playback in time.".into());
                }
            }
            Err(_) => {
                // mpv closes its side of the pipe just before process exit.
                let deadline = Instant::now() + EXIT_TIMEOUT;
                while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
                    if let Some(status) = child.try_wait().map_err(|_| IPC_ERROR)? {
                        return exit_result(status);
                    }
                    thread::sleep(POLL);
                }
                return if cancel.load(Ordering::Relaxed) {
                    Ok(())
                } else {
                    Err(IPC_ERROR.into())
                };
            }
        }
        thread::sleep(POLL);
    }
}

fn exit_result(status: ExitStatus) -> Result<(), String> {
    if status.success() {
        Ok(())
    } else {
        Err("mpv exited with a playback error.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_source_specific_arguments_without_media_addresses() {
        let youtube = Source::Youtube("https://example.test/video".into());
        let twitch = Source::Twitch("https://example.test/channel".into());
        let kick_live = Source::KickLive("https://example.test/channel".into());
        let kick_vod = Source::KickVod("https://example.test/video".into());
        let youtube_args: Vec<_> = player_args(&youtube).collect();
        let twitch_args: Vec<_> = player_args(&twitch).collect();
        let kick_live_args: Vec<_> = player_args(&kick_live).collect();
        let kick_vod_args: Vec<_> = player_args(&kick_vod).collect();
        for args in [&youtube_args, &twitch_args, &kick_live_args, &kick_vod_args] {
            for required in [
                "--no-config",
                "--no-ytdl",
                "--vo=gpu-next",
                "--gpu-api=d3d11",
                "--hwdec=d3d11va",
                "--input-ipc-client=fd://0",
                "--idle=once",
            ] {
                assert!(args.contains(&required));
            }
            assert!(args.iter().all(|arg| !arg.contains("example.test")));
        }
        for args in [&youtube_args, &kick_vod_args] {
            assert!(args.contains(&"--demuxer-max-bytes=8MiB"));
            assert!(args.contains(&"--demuxer-max-back-bytes=1MiB"));
            assert!(args.contains(&"--cache-secs=20"));
        }
        for args in [&twitch_args, &kick_live_args] {
            assert!(args.contains(&"--demuxer-max-bytes=2MiB"));
            assert!(args.contains(&"--demuxer-max-back-bytes=0"));
            assert!(args.contains(&"--cache-secs=2"));
        }
    }

    #[test]
    fn attaches_split_audio_as_a_single_per_file_option() {
        let video = "https://example.test/video?key=a&part=2";
        let audio = "https://example.test/audio?key=b;part=3,4";
        let urls = [video.to_owned(), audio.to_owned()];
        let request = load_request(&Source::Youtube(String::new()), &urls, 0.).unwrap();
        assert_eq!(request.last(), Some(&b'\n'));
        let parsed: Value = serde_json::from_slice(&request).unwrap();
        assert_eq!(parsed["command"][1], video);
        assert_eq!(parsed["command"][4]["audio-files-append"], audio);
        assert!(load_request(&Source::Twitch(String::new()), &urls, 0.).is_err());
    }

    #[test]
    fn kick_quality_reload_resumes_a_recording_and_loads_live_at_the_edge() {
        let urls = ["https://example.test/kick.m3u8".to_owned()];
        let vod = load_request(&Source::KickVod(String::new()), &urls, 123.5).unwrap();
        let live = load_request(&Source::KickLive(String::new()), &urls, 123.5).unwrap();
        let vod: Value = serde_json::from_slice(&vod).unwrap();
        let live: Value = serde_json::from_slice(&live).unwrap();
        assert_eq!(vod["command"][4]["start"], "123.5");
        assert_eq!(live["command"], json!(["loadfile", urls[0]]));
    }
}
