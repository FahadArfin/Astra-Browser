#[path = "app_container.rs"]
mod app_container;
#[path = "runtime.rs"]
mod runtime;
#[path = "servo_process.rs"]
mod servo_process;

use super::Engine;
use std::{
    env,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Security::Cryptography::{
        BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
        BCRYPT_SHA256_ALG_HANDLE,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    },
    System::Threading::CREATE_NO_WINDOW,
};

// Set a pin only after reviewing and testing the corresponding host release.
const MSE_SHA256: Option<[u8; 32]> = Some([
    0x5e, 0xcf, 0xe9, 0x54, 0x7e, 0xe6, 0x86, 0x13, 0x0a, 0xa0, 0xcc, 0xc3, 0x2a, 0xe4, 0xf6, 0xa9,
    0xa2, 0xa3, 0x3f, 0x3a, 0x1f, 0xb5, 0x5c, 0x63, 0xa2, 0x80, 0xca, 0x2e, 0xdd, 0x74, 0xe2, 0xa3,
]);
const MSE_RUNTIME: Option<&str> = Some(include_str!("mse-runtime.sha256"));
const GECKO_SHA256: Option<[u8; 32]> = Some([
    0x96, 0x1c, 0x28, 0xc2, 0xde, 0x1f, 0xbb, 0x1d, 0xb8, 0x0f, 0x8b, 0xea, 0x10, 0xd8, 0xa3, 0xe2,
    0xba, 0xd6, 0x52, 0x1b, 0xce, 0xf0, 0x23, 0x2b, 0x74, 0x97, 0x22, 0x80, 0xe4, 0xc8, 0x1f, 0x4a,
]);

pub(super) struct HostProcess {
    _metrics: Option<crate::metrics::players::Lease>,
    child: Player,
    // Servo can load verified libraries and plugins after CreateProcess returns.
    _runtime_locks: Vec<File>,
    _sandbox: Option<app_container::Session>,
}

enum Player {
    Servo(servo_process::Process),
    Gecko(Child),
}

impl HostProcess {
    pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
        match &mut self.child {
            Player::Servo(process) => process.wait(),
            Player::Gecko(child) => child.wait(),
        }
    }
}

pub(super) fn launch(engine: Engine, url: &str) -> Result<HostProcess, String> {
    let (label, subfolder, executable, pin) = match engine {
        Engine::Mse | Engine::MseSandboxed => ("Servo MSE", "mse", "webrust2-mse.exe", MSE_SHA256),
        Engine::Gecko => ("Gecko", "gecko", "webrust2-gecko.exe", GECKO_SHA256),
    };
    let unverified = || format!("This Astra build has no verified WebRust2 {label} host.");
    let pin = pin.ok_or_else(unverified)?;
    let inventory = match engine {
        Engine::Mse | Engine::MseSandboxed => Some(MSE_RUNTIME.ok_or_else(unverified)?),
        Engine::Gecko => None,
    };
    let setup = || {
        format!(
            "Install the matching WebRust2 {label} bundle with WebRust2\\{subfolder}\\{executable} next to astra.exe."
        )
    };
    let astra = env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|_| setup())?;
    let install = astra.parent().ok_or_else(setup)?;
    let mut runtime_locks = match inventory {
        Some(_) => runtime::lock_installation(install).map_err(|_| setup())?,
        None => Vec::new(),
    };
    let root = install.join("WebRust2");
    let folder = root.join(subfolder);
    let binary = folder.join(executable);

    // Keep each bundle directory and the executable open without write or
    // delete sharing until Windows has started the process.
    let root_lock = open_locked(&root, true).map_err(|_| setup())?;
    let folder_lock = open_locked(&folder, true).map_err(|_| setup())?;
    let mut file = open_locked(&binary, false).map_err(|_| setup())?;
    let digest = sha256(&mut file)
        .map_err(|err| format!("Could not verify the WebRust2 {label} host. {err}"))?;
    if digest != pin {
        return Err(format!(
            "The installed WebRust2 {label} host does not match this Astra build. {}",
            setup()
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
            .and_then(|()| {
                runtime::verify(&folder, executable, inventory, &mut runtime_locks, stage)
            })
            .and_then(|()| {
                if let Some(sandbox) = &sandbox {
                    runtime::copy_verified(&mut file, &program)?;
                    sandbox.configure(&mut command);
                }
                Ok(())
            })
            .map_err(|err| {
                format!(
                    "Could not verify the WebRust2 {label} runtime. {err} {}",
                    setup()
                )
            })?;
    } else {
        command.current_dir(&folder);
    }
    // Preserve normal Servo navigation for arbitrary public pages. Only
    // strictly canonical direct media URLs enter the official embed path.
    let player = super::policy::lightweight_target(engine, url);
    if player.is_some() {
        command.arg("--lightweight");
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
            servo_process::Process::spawn(&command, sandbox.as_ref()).map(Player::Servo)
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
        _runtime_locks: runtime_locks,
        _sandbox: sandbox,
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

struct HashHandle(BCRYPT_HASH_HANDLE);

impl Drop for HashHandle {
    fn drop(&mut self) {
        // SAFETY: this handle was created successfully and is owned here.
        unsafe { BCryptDestroyHash(self.0) };
    }
}

fn sha256(mut data: impl Read) -> io::Result<[u8; 32]> {
    let mut handle = null_mut();
    // SAFETY: handle is a writable output and CNG manages the hash storage.
    check_status(unsafe {
        BCryptCreateHash(
            BCRYPT_SHA256_ALG_HANDLE,
            &mut handle,
            null_mut(),
            0,
            null(),
            0,
            0,
        )
    })?;
    let handle = HashHandle(handle);

    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = data.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let chunk = &buffer[..count];
        // SAFETY: CNG reads only the initialized bytes in this chunk.
        check_status(unsafe { BCryptHashData(handle.0, chunk.as_ptr(), chunk.len() as u32, 0) })?;
    }

    let mut digest = [0_u8; 32];
    // SAFETY: SHA-256 writes exactly 32 bytes to this buffer.
    check_status(unsafe {
        BCryptFinishHash(handle.0, digest.as_mut_ptr(), digest.len() as u32, 0)
    })?;
    Ok(digest)
}

fn check_status(status: i32) -> io::Result<()> {
    if status < 0 {
        return Err(io::Error::other(format!(
            "Windows CNG status {status:#010x}"
        )));
    }
    Ok(())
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
