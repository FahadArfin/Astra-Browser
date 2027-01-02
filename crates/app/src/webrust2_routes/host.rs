#[path = "app_container.rs"]
mod app_container;
#[path = "runtime.rs"]
mod runtime;
#[path = "servo_process.rs"]
mod servo_process;

use super::{Engine, PlayerWindow, ServoChild};
use crate::hash::sha256;
use std::{
    env,
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::OwnedHandle,
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{mpsc, Arc, Mutex, Weak},
    thread,
};
use url::Url;
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    },
    System::Threading::CREATE_NO_WINDOW,
};

// Update the checksum, runtime inventory and setup instructions together
// after reviewing and testing the corresponding host release.
const MSE_SHA256: Option<[u8; 32]> = Some([
    0x5e, 0xcf, 0xe9, 0x54, 0x7e, 0xe6, 0x86, 0x13, 0x0a, 0xa0, 0xcc, 0xc3, 0x2a, 0xe4, 0xf6, 0xa9,
    0xa2, 0xa3, 0x3f, 0x3a, 0x1f, 0xb5, 0x5c, 0x63, 0xa2, 0x80, 0xca, 0x2e, 0xdd, 0x74, 0xe2, 0xa3,
]);
const MSE_RUNTIME: Option<&str> = Some(include_str!("mse-runtime.sha256"));
const MSE_SETUP: &str = concat!(
    "This Astra build requires WebRust2 MSE 0.1.8.\n",
    "https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.8\n\n",
    "If WebRust2\\mse already exists, close the Servo player and all Astra windows, ",
    "then move that folder outside the Astra installation as a backup. ",
    "Keep the rest of WebRust2 in place.\n\n",
    "Verify the release ZIP and extract it. In x64 PowerShell 7.3 or later, run ",
    "its install.ps1 with -AstraDirectory set to the folder containing astra.exe.",
);
const GECKO_SHA256: Option<[u8; 32]> = Some([
    0x96, 0x1c, 0x28, 0xc2, 0xde, 0x1f, 0xbb, 0x1d, 0xb8, 0x0f, 0x8b, 0xea, 0x10, 0xd8, 0xa3, 0xe2,
    0xba, 0xd6, 0x52, 0x1b, 0xce, 0xf0, 0x23, 0x2b, 0x74, 0x97, 0x22, 0x80, 0xe4, 0xc8, 0x1f, 0x4a,
]);

const GECKO_SETUP: &str = concat!(
    "This Astra build requires the WebRust2 Gecko 0.1.0 launcher and Firefox for Windows.\n",
    "https://github.com/FahadArfin/WebRust2/releases/tag/gecko-v0.1.0\n\n",
    "Verify the launcher from that release and place it at ",
    "WebRust2\\gecko\\webrust2-gecko.exe beside astra.exe.",
);

pub(super) struct HostProcess {
    _metrics: Option<crate::metrics::players::Lease>,
    child: Player,
    // Servo can load verified libraries and plugins after CreateProcess returns.
    runtime_locks: Vec<File>,
    sandbox: Option<app_container::Session>,
}

enum Player {
    Servo(servo_process::Process),
    Gecko(Child),
}

impl HostProcess {
    pub(super) fn window(&self) -> Option<super::PlayerWindow> {
        let Player::Servo(process) = &self.child else {
            return None;
        };
        let (pid, process) = process.tracking_handle().ok()?;
        Some(super::PlayerWindow {
            pid,
            process,
            playback_confirmed: false,
        })
    }

    pub(super) fn wait(self) -> (io::Result<ExitStatus>, io::Result<()>) {
        let Self {
            _metrics: metrics,
            mut child,
            runtime_locks,
            sandbox,
        } = self;
        let status = match &mut child {
            Player::Servo(process) => process.wait(),
            Player::Gecko(child) => child.wait(),
        };
        drop(metrics);
        drop(child);
        drop(runtime_locks);
        let cleanup = sandbox.map_or(Ok(()), app_container::Session::cleanup);
        (status, cleanup)
    }
}

pub(super) fn launch(engine: Engine, url: &str, muted: bool) -> Result<HostProcess, String> {
    launch_host(engine, url, muted)
}

const SHARED_TAB_LIMIT: usize = 8;
const LAST_SHARED_SLOT: u64 = 256;
const MAX_CONTROL_FRAME: usize = 8192;

pub(super) enum TabOwner {
    Isolated { _job: OwnedHandle },
    Shared(SharedTab),
}

pub(super) struct SharedTab {
    slot: u64,
    host: Arc<SharedHost>,
}

impl SharedTab {
    pub(super) fn slot(&self) -> u64 {
        self.slot
    }
}

impl Drop for SharedTab {
    fn drop(&mut self) {
        let mut state = self
            .host
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.slots.active -= 1;
        let last = state.slots.active == 0;
        let close_failed = !last
            && state.job.is_some()
            && self
                .host
                .commands
                .send(format!("CLOSE {}\n", self.slot))
                .is_err();
        if last || close_failed {
            // The last tab owns the job shutdown. The cleanup worker keeps the
            // stage and profile alive until Windows reports process exit.
            drop(state.job.take());
        }
    }
}

struct Slots {
    active: usize,
    next: u64,
}

impl Slots {
    fn new() -> Self {
        Self { active: 1, next: 2 }
    }

    fn reserve(&mut self) -> Option<u64> {
        if self.active == SHARED_TAB_LIMIT || self.next > LAST_SHARED_SLOT {
            return None;
        }
        let slot = self.next;
        self.next += 1;
        self.active += 1;
        Some(slot)
    }
}

struct SharedState {
    slots: Slots,
    job: Option<OwnedHandle>,
}

struct SharedHost {
    window: Arc<PlayerWindow>,
    commands: mpsc::Sender<String>,
    state: Mutex<SharedState>,
}

enum Reuse {
    Opened(ServoChild),
    Full,
    Ended,
}

impl SharedHost {
    fn tab(self: &Arc<Self>, slot: u64) -> ServoChild {
        ServoChild {
            owner: TabOwner::Shared(SharedTab {
                slot,
                host: Arc::clone(self),
            }),
            window: Arc::clone(&self.window),
        }
    }

    fn open(self: &Arc<Self>, url: &Url) -> Reuse {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if state.job.is_none() || !self.window.running() {
            return Reuse::Ended;
        }
        let Some(slot) = state.slots.reserve() else {
            return Reuse::Full;
        };
        // Close and open enter the same queue under this lock. The host sees a
        // close before any new open that relies on the released capacity.
        if self.commands.send(format!("OPEN {slot} {url}\n")).is_err() {
            state.slots.active -= 1;
            drop(state.job.take());
            return Reuse::Ended;
        }
        Reuse::Opened(self.tab(slot))
    }
}

fn shared_target(url: &Url) -> bool {
    // The caller has already applied the general credential and public URL
    // policy. Pool only request paths for signed-out X browsing.
    if url.scheme() != "https"
        || url.host_str() != Some("x.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.as_str().bytes().all(|byte| byte.is_ascii_graphic())
        || url.as_str().len() + "OPEN 256 \n".len() > MAX_CONTROL_FRAME
    {
        return false;
    }
    let path = url.path();
    if matches!(path, "/" | "/home" | "/explore" | "/search") {
        return true;
    }
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    let mut parts = path.strip_suffix('/').unwrap_or(path).split('/');
    let name = parts.next().unwrap_or_default();
    let route = parts.next();
    const RESERVED: &[&str] = &[
        "about",
        "account",
        "auth",
        "bookmarks",
        "compose",
        "download",
        "explore",
        "hashtag",
        "help",
        "home",
        "i",
        "intent",
        "login",
        "logout",
        "messages",
        "notifications",
        "oauth",
        "password",
        "privacy",
        "search",
        "settings",
        "share",
        "signup",
        "tos",
    ];
    let profile = (1..=15).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !RESERVED
            .iter()
            .any(|section| name.eq_ignore_ascii_case(section));
    match route {
        None | Some("media" | "with_replies") => profile && parts.next().is_none(),
        Some("status") if profile || name == "i" => {
            let numbered = |value: &str| {
                (1..=20).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
            };
            parts.next().is_some_and(numbered)
                && match parts.next() {
                    None => true,
                    Some("photo" | "video") => {
                        parts.next().is_some_and(numbered) && parts.next().is_none()
                    }
                    _ => false,
                }
        }
        _ => false,
    }
}

pub(super) fn launch_tab(url: &Url) -> Result<ServoChild, String> {
    let result = if shared_target(url)
        && env::var_os("ASTRA_SERVO_ISOLATE").as_deref() != Some(OsStr::new("1"))
    {
        launch_shared(url)
    } else {
        launch_docked(url, false).map(DockedProcess::isolated)
    };
    result.map_err(|error| format!("Could not launch Servo tab. {error}"))
}

fn launch_shared(url: &Url) -> io::Result<ServoChild> {
    // Astra creates one App and opens one browser profile per process. The
    // pool keeps no strong reference so the tabs control the host's lifetime.
    static CURRENT_HOST: Mutex<Weak<SharedHost>> = Mutex::new(Weak::new());
    let mut current = CURRENT_HOST
        .lock()
        .map_err(|_| io::Error::other("The shared Servo host could not be locked"))?;
    if let Some(host) = current.upgrade() {
        match host.open(url) {
            Reuse::Opened(child) => return Ok(child),
            Reuse::Full => {
                drop(current);
                return launch_docked(url, false).map(DockedProcess::isolated);
            }
            Reuse::Ended => {}
        }
    }

    let mut docked = launch_docked(url, true)?;
    let Some(mut pipe) = docked.controls.take() else {
        return Ok(docked.isolated());
    };
    let (commands, work) = mpsc::channel::<String>();
    let host = Arc::new(SharedHost {
        commands,
        window: docked.window,
        state: Mutex::new(SharedState {
            slots: Slots::new(),
            job: Some(docked.job),
        }),
    });
    let weak = Arc::downgrade(&host);
    let pending = crate::servo_tabs::Lease::new();
    thread::Builder::new()
        .name("Servo tab controls".into())
        .spawn(move || {
            let _pending = pending;
            for frame in work {
                if pipe.write_all(frame.as_bytes()).is_err() {
                    if let Some(host) = weak.upgrade() {
                        let mut state = host.state.lock().unwrap_or_else(|err| err.into_inner());
                        drop(state.job.take());
                    }
                    break;
                }
            }
        })?;
    *current = Arc::downgrade(&host);
    Ok(host.tab(1))
}

// The full-page runtime is optional. An installed but unverified runtime
// must fail closed. Never redirect a failed tab to a standalone process.
// WebRust2 0.1.15, cf9ac15, Windows x64 ANGLE build 53265407157.
const PREVIOUS_TAB_SHA256: Option<[u8; 32]> = Some([
    0x14, 0xe4, 0x6c, 0x81, 0xd8, 0xb6, 0xde, 0x94, 0x97, 0xa8, 0x92, 0x14, 0x5e, 0xf6, 0x6b, 0x18,
    0xc1, 0x95, 0x7f, 0x70, 0x49, 0x0b, 0xb7, 0xfb, 0x74, 0x65, 0x95, 0xa2, 0xec, 0xb2, 0xa0, 0xbe,
]);

// Only the multi-view host understands the inherited read endpoint.
// WebRust2 0.1.16, bf8f01b, Windows x64 ANGLE build 53269236193.
const SHARED_TAB_SHA256: Option<[u8; 32]> = Some([
    0x12, 0x81, 0x88, 0x13, 0xf4, 0xd4, 0x93, 0x02, 0xe4, 0xc2, 0x3e, 0xfb, 0xb4, 0x3e, 0x21, 0x2d,
    0xd0, 0x0f, 0xa6, 0xa3, 0x5f, 0xbb, 0x32, 0x6e, 0x39, 0xdd, 0xfc, 0x64, 0x55, 0xd6, 0x4b, 0x92,
]);

// WebRust2 0.1.17, 592efbf, Windows x64 ANGLE build 53271700767.
const COMPACT_TAB_SHA256: Option<[u8; 32]> = Some([
    0x39, 0x5d, 0xb1, 0x86, 0xa1, 0xf9, 0x9f, 0xbb, 0x0e, 0xfb, 0x6b, 0x57, 0x7e, 0x61, 0x45, 0xb4,
    0xb9, 0x8b, 0xe8, 0x17, 0x6b, 0xc1, 0xc7, 0x8b, 0x31, 0x12, 0x0c, 0x8e, 0xc8, 0xa3, 0x0c, 0xf7,
]);

// WebRust2 0.1.18, a502e0e, Windows x64 ANGLE build 53274442287.
const TRIM_TAB_SHA256: Option<[u8; 32]> = Some([
    0xb8, 0x8e, 0x31, 0x12, 0x29, 0xbd, 0xa6, 0xbd, 0x76, 0xab, 0x17, 0x19, 0x9a, 0xe3, 0xcb, 0x63,
    0xbd, 0xd7, 0x84, 0xf8, 0xfc, 0xcf, 0x36, 0x25, 0xc0, 0xc2, 0x79, 0x3b, 0x08, 0x2e, 0x16, 0x9a,
]);

// WebRust2 0.1.19, 78282b7, Windows x64 ANGLE build 53276934778.
const POOL_TAB_SHA256: Option<[u8; 32]> = Some([
    0xf0, 0xf3, 0x4e, 0x8b, 0x92, 0x0c, 0x05, 0xc1, 0xe2, 0x1c, 0x1a, 0x1a, 0x1f, 0x43, 0x98, 0x78,
    0xe0, 0xad, 0xe1, 0x31, 0xd0, 0xeb, 0xc9, 0x25, 0x4b, 0xb3, 0x2a, 0x25, 0xf7, 0x19, 0x79, 0xf2,
]);

// WebRust2 0.1.22, 7c629d5, Windows x64 ANGLE build 53284066173.
const TAB_SHA256: Option<[u8; 32]> = Some([
    0x28, 0x3f, 0x95, 0x72, 0x95, 0x71, 0xbb, 0x9c, 0x3c, 0xcd, 0xb1, 0x97, 0x18, 0x2a, 0x90, 0xc2,
    0x32, 0xe1, 0x46, 0x32, 0xe7, 0x00, 0xe7, 0x31, 0xa3, 0x4c, 0xa3, 0x89, 0x64, 0xce, 0x1e, 0x57,
]);

fn prepare_tab_stage(stage: &Path) -> io::Result<(Vec<File>, [u8; 32])> {
    let astra = env::current_exe()?.canonicalize()?;
    let install = astra
        .parent()
        .ok_or_else(|| io::Error::other("Missing Astra folder"))?;
    let mut source = runtime::lock_installation(install)?;
    let root = install.join("WebRust2");
    source.push(open_locked(&root, true)?);
    let optional = root.join("tabs").try_exists()?;
    let folder = root.join(if optional { "tabs" } else { "mse" });
    let inventory = MSE_RUNTIME.ok_or_else(|| io::Error::other("Missing Servo inventory"))?;
    source.push(open_locked(&folder, true)?);
    let executable = "webrust2-mse.exe";
    let mut binary = open_locked(&folder.join(executable), false)?;
    let pin = sha256(&mut binary)?;
    let approved = if optional {
        [
            TAB_SHA256,
            POOL_TAB_SHA256,
            TRIM_TAB_SHA256,
            COMPACT_TAB_SHA256,
            SHARED_TAB_SHA256,
            PREVIOUS_TAB_SHA256,
        ]
        .contains(&Some(pin))
    } else {
        MSE_SHA256 == Some(pin)
    };
    if !approved {
        return Err(io::Error::other("Unexpected Servo tab host checksum"));
    }
    let locks = runtime::stage_docked(&folder, executable, &mut binary, pin, inventory, stage)?;
    Ok((locks, pin))
}

struct DockedProcess {
    job: OwnedHandle,
    window: Arc<PlayerWindow>,
    controls: Option<File>,
}

impl DockedProcess {
    fn isolated(self) -> ServoChild {
        ServoChild {
            owner: TabOwner::Isolated { _job: self.job },
            window: self.window,
        }
    }
}

fn launch_docked(url: &Url, share: bool) -> io::Result<DockedProcess> {
    // Keep stage cleanup and process waiting off the browser's UI thread.
    let (reap, work) = mpsc::sync_channel::<HostProcess>(1);
    let pending = crate::servo_tabs::Lease::new();
    thread::Builder::new()
        .name("Servo tab cleanup".into())
        .spawn(move || {
            let _pending = pending;
            if let Ok(host) = work.recv() {
                let _ = host.wait();
            }
        })?;

    let sandbox = app_container::Session::create_docked()?;
    let stage = sandbox.stage();
    let host_pin = sandbox.initialize_stage(|| prepare_tab_stage(stage))?;
    let mut command = Command::new(stage.join("webrust2-mse.exe"));
    runtime::configure_command(&mut command, stage)?;
    sandbox.configure(&mut command);
    command
        .env("WEBRUST2_COMPACT_CACHE", "1")
        .env("WEBRUST2_STREAM_UNCACHED", "1")
        .env("WEBRUST2_COMPACT_MEDIA_CACHE", "1")
        .env("WEBRUST2_D3D11_INTEROP", "1")
        .env("WEBRUST2_COMPACT_JS", "1")
        .arg(url.as_str());
    // The reviewed MSE fallback predates the shared window protocol.
    let (mut process, controls) = if share
        && [
            TAB_SHA256,
            POOL_TAB_SHA256,
            TRIM_TAB_SHA256,
            COMPACT_TAB_SHA256,
            SHARED_TAB_SHA256,
        ]
        .contains(&Some(host_pin))
    {
        if [
            TAB_SHA256,
            POOL_TAB_SHA256,
            TRIM_TAB_SHA256,
            COMPACT_TAB_SHA256,
        ]
        .contains(&Some(host_pin))
        {
            let trial = env::var("ASTRA_X_TAB_TRIAL").as_deref() == Ok("servo")
                && env::var("ASTRA_SERVO_BENCH_ALL").as_deref() == Ok("1");
            let policy = match env::var("ASTRA_SERVO_TAB_MEMORY").as_deref() {
                Ok("baseline") if trial => "baseline",
                Ok("lean") if trial => "lean",
                Ok("balanced") if trial => "balanced",
                _ => "balanced",
            };
            command.env("WEBRUST2_TAB_MEMORY", policy);
            // Only reviewed pooling hosts support explicit resource sharing.
            command.env_remove("WEBRUST2_TAB_POOL");
            command
                .env_remove("WEBRUST2_NONINTERACTIVE")
                .env_remove("WEBRUST2_VERIFY_SLOTS");
            if trial
                && Some(host_pin) == TAB_SHA256
                && env::var("ASTRA_SERVO_NONINTERACTIVE").as_deref() == Ok("1")
                && servo_process::noninteractive_trial()
            {
                command.env("WEBRUST2_NONINTERACTIVE", "1");
                if env::var("ASTRA_SERVO_VERIFY_SLOTS").as_deref() == Ok("1") {
                    command.env("WEBRUST2_VERIFY_SLOTS", "1");
                }
            }
            if [TAB_SHA256, POOL_TAB_SHA256].contains(&Some(host_pin)) {
                if let Ok(pool @ ("script" | "gpu" | "both")) =
                    env::var("ASTRA_SERVO_TAB_POOL").as_deref()
                {
                    command.env("WEBRUST2_TAB_POOL", pool);
                }
            }
            if trial && env::var("ASTRA_SERVO_TAB_REPORT").as_deref() == Ok("1") {
                command.env("WEBRUST2_TAB_REPORT", "1");
            }
        }
        let (process, controls) = servo_process::Process::spawn_shared(&mut command, &sandbox)?;
        (process, Some(controls))
    } else {
        (
            servo_process::Process::spawn(&command, Some(&sandbox), true)?,
            None,
        )
    };
    let job = process.take_job();
    let host = HostProcess {
        _metrics: process.lease(),
        child: Player::Servo(process),
        // The shared stage owns the locks until the last tab exits.
        runtime_locks: Vec::new(),
        sandbox: Some(sandbox),
    };
    let child = job.zip(host.window()).map(|(job, window)| DockedProcess {
        job,
        window: Arc::new(window),
        controls,
    });
    if let Err(error) = reap.send(host) {
        drop(child);
        let _ = error.0.wait();
        return Err(io::Error::other("Could not schedule Servo tab cleanup."));
    }
    child.ok_or_else(|| io::Error::other("Could not track the verified Servo tab process."))
}

fn launch_host(engine: Engine, url: &str, muted: bool) -> Result<HostProcess, String> {
    let (label, subfolder, executable, pin, setup) = match engine {
        Engine::Mse | Engine::MseSandboxed => (
            "Servo MSE",
            "mse",
            "webrust2-mse.exe",
            MSE_SHA256,
            MSE_SETUP,
        ),
        Engine::Gecko => (
            "Gecko",
            "gecko",
            "webrust2-gecko.exe",
            GECKO_SHA256,
            GECKO_SETUP,
        ),
    };
    let unverified = || format!("This Astra build has no verified WebRust2 {label} host.");
    let pin = pin.ok_or_else(unverified)?;
    let inventory = match engine {
        Engine::Mse | Engine::MseSandboxed => Some(MSE_RUNTIME.ok_or_else(unverified)?),
        Engine::Gecko => None,
    };
    let astra = env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|err| format!("Could not locate the Astra installation. {err}"))?;
    let install = astra
        .parent()
        .ok_or("Could not locate the folder containing astra.exe.")?;
    let mut runtime_locks = match inventory {
        Some(_) => runtime::lock_installation(install)
            .map_err(|err| format!("Could not verify the Astra installation path. {err}"))?,
        None => Vec::new(),
    };
    let root = install.join("WebRust2");
    let folder = root.join(subfolder);
    let binary = folder.join(executable);

    // Keep each bundle directory and the executable open without write or
    // delete sharing until Windows has started the process.
    let open_bundle = |path: &Path, directory| {
        open_locked(path, directory).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                format!("The WebRust2 {label} bundle is missing or incomplete.\n\n{setup}")
            } else {
                format!("Could not open the WebRust2 {label} bundle. {err}\n\n{setup}")
            }
        })
    };
    let root_lock = open_bundle(&root, true)?;
    let folder_lock = open_bundle(&folder, true)?;
    let mut file = open_bundle(&binary, false)?;
    let digest = sha256(&mut file)
        .map_err(|err| format!("Could not verify the WebRust2 {label} host. {err}"))?;
    if digest != pin {
        return Err(format!(
            "The installed WebRust2 {label} host checksum does not match this Astra build.\n\n{setup}"
        ));
    }

    let sandbox = (engine == Engine::MseSandboxed)
        .then(app_container::Session::create)
        .transpose()
        .map_err(|err| format!("Could not set up the Servo AppContainer. {err}"))?;
    let stage = sandbox.as_ref().map(app_container::Session::stage);
    let program = stage.map_or_else(|| binary.clone(), |stage| stage.join(executable));
    let mut command = Command::new(&program);
    if let Some(inventory) = inventory {
        runtime::configure_command(&mut command, stage.unwrap_or(&folder))
            .map_err(|err| format!("Could not configure the WebRust2 {label} runtime. {err}"))?;
        runtime::verify(&folder, executable, inventory, &mut runtime_locks, stage)
            .and_then(|()| {
                if let Some(sandbox) = &sandbox {
                    runtime::copy_verified(&mut file, &program)?;
                    sandbox.configure(&mut command);
                }
                Ok(())
            })
            .map_err(|err| {
                format!("Could not verify the WebRust2 {label} runtime. {err}\n\n{setup}")
            })?;
    } else {
        command.current_dir(&folder);
    }
    let player = super::policy::lightweight_target(engine, url);
    if player.is_some() {
        command.arg("--lightweight");
        // Moving a muted source tab must never start a second audio stream.
        if muted {
            command.arg("--muted");
        }
        // The verified Servo host staggers one shrinking collection per
        // eligible JS runtime after playback starts. Forward no arbitrary
        // environment values to the isolated player.
        if env::var_os("WEBRUST2_STARTUP_GC").as_deref() != Some(std::ffi::OsStr::new("0")) {
            command.env("WEBRUST2_STARTUP_GC", "1");
        }
        // Share an eligible D3D11 converter texture with ANGLE. The verified
        // player falls back to its owned texture when sharing is unavailable.
        if env::var_os("WEBRUST2_ANGLE_CONVERTER_SHARE").as_deref()
            != Some(std::ffi::OsStr::new("0"))
        {
            command.env("WEBRUST2_ANGLE_CONVERTER_SHARE", "1");
        }
    }
    command.arg(player.as_deref().unwrap_or(url));
    let child = match engine {
        Engine::Mse | Engine::MseSandboxed => {
            servo_process::Process::spawn(&command, sandbox.as_ref(), false).map(Player::Servo)
        }
        Engine::Gecko => command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Player::Gecko),
    }
    .map_err(|err| format!("Could not start the WebRust2 {label} host. {err}"))?;
    if inventory.is_some() {
        runtime_locks.extend([root_lock, folder_lock, file]);
    }
    // Gecko's launcher process does not own the Firefox renderers.
    let metrics = match &child {
        Player::Servo(process) => process.lease(),
        Player::Gecko(_) => None,
    };
    Ok(HostProcess {
        _metrics: metrics,
        child,
        runtime_locks,
        sandbox,
    })
}

fn open_locked(path: &Path, directory: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
    if directory {
        flags |= FILE_FLAG_BACKUP_SEMANTICS;
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(flags)
        .open(path)?;
    let metadata = file.metadata()?;
    let expected_type = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !expected_type || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid WebRust2 bundle path",
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::{sha256, shared_target, Slots, LAST_SHARED_SLOT, SHARED_TAB_LIMIT};
    use std::io::Read;

    #[test]
    fn shared_tabs_use_public_x_paths_on_the_exact_https_origin() {
        let eligible = |raw| {
            super::super::policy::approved_tab_url(raw)
                .as_ref()
                .is_some_and(shared_target)
        };
        for url in [
            "https://x.com/",
            "https://x.com/home",
            "https://x.com:443/explore",
            "https://x.com/search",
            "https://x.com/NASA",
            "https://x.com/NASA/media",
            "https://x.com/NASA/status/123456/photo/1",
            "https://x.com/i/status/12345",
        ] {
            assert!(eligible(url), "{url}");
        }
        for url in [
            "http://x.com/home",
            "https://x.com:444/home",
            "https://x.com./home",
            "https://www.x.com/home",
            "https://twitter.com/home",
            "https://x.com.example.com/home",
            "https://user:password@x.com/home",
            "https://x.com/home?token=secret",
            "https://x.com/home#private",
            "https://x.com/home\nCLOSE%201",
            "https://x.com/i/flow/login",
            "https://x.com/SETTINGS",
            "https://x.com/messages",
            "https://x.com/i/bookmarks",
            "https://x.com/i/lists/123",
            "https://x.com/NASA/private",
            "https://x.com/NASA/status/%0A12345",
        ] {
            assert!(!eligible(url), "{url}");
        }
    }

    #[test]
    fn shared_slots_limit_live_tabs_and_never_reuse_closed_numbers() {
        let mut slots = Slots::new();
        for expected in 2..=SHARED_TAB_LIMIT as u64 {
            assert_eq!(slots.reserve(), Some(expected));
        }
        assert_eq!(slots.reserve(), None);
        for expected in SHARED_TAB_LIMIT as u64 + 1..=LAST_SHARED_SLOT {
            slots.active -= 1;
            assert_eq!(slots.reserve(), Some(expected));
        }
        slots.active = 1;
        assert_eq!(slots.reserve(), None);
    }

    #[test]
    fn hashes_input_across_multiple_reads() {
        let input = (&b"a"[..]).chain(&b"bc"[..]);
        assert_eq!(
            sha256(input).unwrap(),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad,
            ]
        );
    }
}
