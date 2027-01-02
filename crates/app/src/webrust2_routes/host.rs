#[path = "app_container.rs"]
mod app_container;
#[path = "runtime.rs"]
mod runtime;
#[path = "servo_process.rs"]
mod servo_process;

use super::{Engine, ServoChild};
use crate::hash::sha256;
use std::{
    env,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
};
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

pub(super) fn launch_tab(url: &str) -> Result<ServoChild, String> {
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
        })
        .map_err(|error| format!("Could not start Servo tab cleanup. {error}"))?;

    let mut host = launch_docked(url).map_err(|e| format!("Could not launch Servo tab. {e}"))?;
    let window = host.window();
    let child = match &mut host.child {
        Player::Servo(process) => process
            .take_job()
            .zip(window)
            .map(|(_job, window)| ServoChild { _job, window }),
        Player::Gecko(_) => None,
    };
    if let Err(error) = reap.send(host) {
        drop(child);
        let _ = error.0.wait();
        return Err("Could not schedule Servo tab cleanup.".into());
    }
    child.ok_or_else(|| "Could not track the verified Servo tab process.".into())
}

// The full-page runtime is optional. An installed but unverified runtime
// must fail closed. Never redirect a failed tab to a standalone process.
// WebRust2 0.1.15, cf9ac15, Windows x64 ANGLE build 53265407157.
const TAB_SHA256: Option<[u8; 32]> = Some([
    0x14, 0xe4, 0x6c, 0x81, 0xd8, 0xb6, 0xde, 0x94, 0x97, 0xa8, 0x92, 0x14, 0x5e, 0xf6, 0x6b, 0x18,
    0xc1, 0x95, 0x7f, 0x70, 0x49, 0x0b, 0xb7, 0xfb, 0x74, 0x65, 0x95, 0xa2, 0xec, 0xb2, 0xa0, 0xbe,
]);

fn prepare_tab_stage(stage: &Path) -> io::Result<Vec<File>> {
    let astra = env::current_exe()?.canonicalize()?;
    let install = astra
        .parent()
        .ok_or_else(|| io::Error::other("Missing Astra folder"))?;
    let mut source = runtime::lock_installation(install)?;
    let root = install.join("WebRust2");
    source.push(open_locked(&root, true)?);
    let (folder, pin) = if root.join("tabs").try_exists()? {
        (root.join("tabs"), TAB_SHA256)
    } else {
        (root.join("mse"), MSE_SHA256)
    };
    let pin = pin.ok_or_else(|| io::Error::other("Missing Servo tab pin"))?;
    let inventory = MSE_RUNTIME.ok_or_else(|| io::Error::other("Missing Servo inventory"))?;
    source.push(open_locked(&folder, true)?);
    let executable = "webrust2-mse.exe";
    let mut binary = open_locked(&folder.join(executable), false)?;
    if sha256(&mut binary)? != pin {
        return Err(io::Error::other("Unexpected Servo tab host checksum"));
    }
    runtime::stage_docked(&folder, executable, &mut binary, pin, inventory, stage)
}

fn launch_docked(url: &str) -> io::Result<HostProcess> {
    let sandbox = app_container::Session::create_docked()?;
    let stage = sandbox.stage();
    sandbox.initialize_stage(|| prepare_tab_stage(stage))?;
    let mut command = Command::new(stage.join("webrust2-mse.exe"));
    runtime::configure_command(&mut command, stage)?;
    sandbox.configure(&mut command);
    command
        .env("WEBRUST2_COMPACT_CACHE", "1")
        .env("WEBRUST2_STREAM_UNCACHED", "1")
        .env("WEBRUST2_COMPACT_MEDIA_CACHE", "1")
        .env("WEBRUST2_D3D11_INTEROP", "1")
        .env("WEBRUST2_COMPACT_JS", "1")
        .arg(url);
    let process = servo_process::Process::spawn(&command, Some(&sandbox), true)?;
    Ok(HostProcess {
        _metrics: process.lease(),
        child: Player::Servo(process),
        // The shared stage owns the locks until the last tab exits.
        runtime_locks: Vec::new(),
        sandbox: Some(sandbox),
    })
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
    use super::sha256;
    use std::io::Read;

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
