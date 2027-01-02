use super::{open_locked, sha256};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, File},
    io::{self, Seek},
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf, Prefix},
    process::Command,
    ptr::null_mut,
};
use windows::core::PWSTR;
use windows_sys::Win32::{
    Foundation::{GetLastError, SetLastError, ERROR_SUCCESS},
    Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT},
    System::{
        Com::CoTaskMemFree,
        LibraryLoader::GetDllDirectoryW,
        SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW},
    },
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT},
};

const GST: &str = "gst";
const LIB: &str = "lib";
const PLUGINS: &str = "gstreamer-1.0";
const DOCUMENTS: &[&str] = &[
    "copying",
    "copying.lgpl-2.1",
    "license",
    "license.md",
    "license.txt",
    "readme.md",
    "readme.txt",
    "rust-standard-library-copyright.html",
    "sha256sums",
    "sha256sums.txt",
    "third_party.md",
    "third_party_notices.txt",
];

pub(super) fn lock_installation(folder: &Path) -> io::Result<Vec<File>> {
    let Some(Component::Prefix(prefix)) = folder.components().next() else {
        return Err(invalid("The runtime requires a local Windows drive."));
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return Err(invalid("The runtime requires a local Windows drive.")),
    };
    let drive = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: drive is a NUL-terminated absolute drive root.
    // Win32 DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_CDROM, DRIVE_RAMDISK.
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 5 | 6) {
        return Err(invalid("The runtime requires a local Windows drive."));
    }

    // Lock ancestors from the top down so a rename cannot redirect later opens.
    let parents: Vec<_> = folder
        .ancestors()
        .filter(|path| path.file_name().is_some())
        .collect();
    parents
        .into_iter()
        .rev()
        .map(|path| open_locked(path, true))
        .collect()
}

pub(super) fn configure_command(command: &mut Command, folder: &Path) -> io::Result<()> {
    check_dll_directory()?;
    let windows = system_path(GetSystemWindowsDirectoryW)?;
    let system = system_path(GetSystemDirectoryW)?;
    if system.to_str().is_none_or(|path| path.contains(';')) {
        return Err(invalid(
            "The Windows system directory needs a single Unicode path.",
        ));
    }
    let plugins = folder.join(GST).join(LIB).join(PLUGINS);
    let plugins = plugins
        .to_str()
        .filter(|path| !path.contains(';'))
        .ok_or_else(|| invalid("The GStreamer plugin directory needs a single Unicode path."))?;

    // Keep startup search confined to the checked application and OS directories.
    // Start with a clean environment to exclude configuration and credentials
    // from Astra's parent process, including GStreamer plugin overrides.
    command
        .env_clear()
        .current_dir(&system)
        .env("SystemRoot", &windows)
        .env("WINDIR", &windows)
        .env("PATH", &system)
        .env("GST_PLUGIN_SYSTEM_PATH", plugins)
        .env("GST_PLUGIN_SYSTEM_PATH_1_0", plugins)
        .env("GST_REGISTRY_DISABLE", "yes")
        .env("GST_REGISTRY_FORK", "no");
    if let Some(temp) = local_temp() {
        command.env("TEMP", &temp).env("TMP", &temp);
    }
    Ok(())
}

fn check_dll_directory() -> io::Result<()> {
    // The legacy per-process directory can reach child processes even when the
    // environment is cleared. An empty result means no extra search directory.
    let mut buffer = [0; 1];
    // SAFETY: the buffer is writable and GetLastError is thread-local.
    let (length, error) = unsafe {
        SetLastError(ERROR_SUCCESS);
        let length = GetDllDirectoryW(buffer.len() as u32, buffer.as_mut_ptr());
        (length, GetLastError())
    };
    if length != 0 {
        return Err(invalid("A legacy Windows DLL search directory is active."));
    }
    if error != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    Ok(())
}

fn system_path(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    // SAFETY: the Win32 path API receives a writable buffer of the stated size.
    let count = unsafe { get(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if count == 0 {
        return Err(io::Error::last_os_error());
    }
    if count >= buffer.len() {
        return Err(invalid("The Windows system directory path is too long."));
    }
    let path = PathBuf::from(OsString::from_wide(&buffer[..count]));
    if !path.is_absolute() {
        return Err(invalid("The Windows system directory path is invalid."));
    }
    Ok(path)
}

pub(super) fn local_temp() -> Option<PathBuf> {
    let mut value = null_mut();
    // SAFETY: the default token selects the current user's shell-known folder.
    // The output pointer is writable and initialized to null for error handling.
    let status = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            KF_FLAG_DEFAULT as u32,
            null_mut(),
            &mut value,
        )
    };
    let folder = PWSTR::from_raw(value);
    // SAFETY: the successful shell call returned a terminated string.
    let path = (status >= 0 && !folder.is_null())
        .then(|| unsafe { OsString::from_wide(folder.as_wide()) });
    // SAFETY: the output is either null or an allocation from the COM allocator.
    unsafe { CoTaskMemFree(value.cast()) };
    let temp = PathBuf::from(path?).join("Temp");
    (temp.is_absolute() && temp.is_dir()).then_some(temp)
}

pub(super) fn verify(
    folder: &Path,
    executable: &str,
    inventory: &str,
    locks: &mut Vec<File>,
    stage: Option<&Path>,
) -> io::Result<()> {
    verify_bundle(folder, executable, inventory, locks, stage, false)
}

fn verify_bundle(
    folder: &Path,
    executable: &str,
    inventory: &str,
    locks: &mut Vec<File>,
    stage: Option<&Path>,
    docked: bool,
) -> io::Result<()> {
    let inventory = Inventory::parse(inventory)?;
    let gst = folder.join(GST);
    let lib = gst.join(LIB);
    let plugins = lib.join(PLUGINS);
    for directory in [&gst, &lib, &plugins] {
        locks.push(open_locked(directory, true)?);
    }

    let stage_plugins = stage.map(|path| path.join(GST).join(LIB).join(PLUGINS));
    if let Some(path) = &stage_plugins {
        fs::create_dir_all(path)?;
    }
    let subset = docked.then(|| DOCKED_LIBS.lines().collect::<HashSet<_>>());
    if let Some(names) = &subset {
        if names
            .iter()
            .any(|name| !inventory.binaries.contains_key(*name))
        {
            return Err(invalid("Unknown docked runtime library"));
        }
    }
    verify_libraries(folder, &inventory.binaries, locks, stage, subset.as_ref())?;
    verify_libraries(
        &plugins,
        &inventory.plugins,
        locks,
        stage_plugins.as_deref(),
        None,
    )?;

    // Inspect the namespace after hashing to catch extra loadable files and
    // redirection paths. Directory handles pin the verified paths, so the
    // installation must also remain protected from untrusted writers.
    check_listing(&gst, [LIB].into_iter(), false)?;
    check_listing(&lib, [PLUGINS].into_iter(), false)?;
    check_listing(
        &plugins,
        inventory.plugins.keys().map(String::as_str),
        false,
    )?;
    check_listing(
        folder,
        inventory
            .binaries
            .keys()
            .map(String::as_str)
            .chain([executable, GST]),
        true,
    )
}

// Full source inventory is still verified. For the pinned hosts, stage
// imports (including delay loads) of the EXE, ANGLE and all 47 plugins, plus
// dynamically loaded libraries observed in the full-page X run. Re-audit this
// list when repinning the host. Standalone players retain their full bundle.
const DOCKED_LIBS: &str = include_str!("docked-libs.txt");

pub(super) fn stage_docked(
    folder: &Path,
    executable: &str,
    binary: &mut File,
    expected_host: [u8; 32],
    inventory: &str,
    stage: &Path,
) -> io::Result<Vec<File>> {
    let mut locks = lock_installation(stage)?;
    let mut source = Vec::new();
    verify_bundle(
        folder,
        executable,
        inventory,
        &mut source,
        Some(stage),
        true,
    )?;
    copy_verified(binary, &stage.join(executable))?;
    let plugins = stage.join(GST).join(LIB).join(PLUGINS);
    for sub in [stage.join(GST), stage.join(GST).join(LIB), plugins.clone()] {
        locks.push(open_locked(&sub, true)?);
    }
    // Pin the reduced namespace for every lease. The staged image may load
    // another codec long after the first tab has finished loading.
    let inventory = Inventory::parse(inventory)?;
    let pin = |path: &Path, expected: [u8; 32]| -> io::Result<File> {
        let mut file = open_locked(path, false)?;
        if sha256(&mut file)? != expected {
            return Err(invalid("Staged Servo file has an unexpected checksum"));
        }
        Ok(file)
    };
    locks.push(pin(&stage.join(executable), expected_host)?);
    for name in DOCKED_LIBS.lines() {
        let item = &inventory.binaries[name];
        locks.push(pin(&stage.join(item.name), item.digest)?);
    }
    for item in inventory.plugins.values() {
        locks.push(pin(&plugins.join(item.name), item.digest)?);
    }
    check_listing(stage, DOCKED_LIBS.lines().chain([executable, GST]), false)?;
    check_listing(&stage.join(GST), [LIB].into_iter(), false)?;
    check_listing(&stage.join(GST).join(LIB), [PLUGINS].into_iter(), false)?;
    check_listing(
        &plugins,
        inventory.plugins.keys().map(String::as_str),
        false,
    )?;
    Ok(locks)
}

struct Library<'a> {
    name: &'a str,
    digest: [u8; 32],
}

type Libraries<'a> = HashMap<String, Library<'a>>;

#[derive(Default)]
struct Inventory<'a> {
    binaries: Libraries<'a>,
    plugins: Libraries<'a>,
}

impl<'a> Inventory<'a> {
    fn parse(contents: &'a str) -> io::Result<Self> {
        let error = || invalid("This build has an invalid GStreamer runtime inventory.");
        let mut inventory = Self::default();
        for line in contents.lines() {
            let (hash, path) = line.split_once("  ").ok_or_else(error)?;
            let (directory, name) = path.rsplit_once('/').ok_or_else(error)?;
            let libraries = match directory {
                "bin" => &mut inventory.binaries,
                "lib/gstreamer-1.0" => &mut inventory.plugins,
                _ => return Err(error()),
            };
            let Some(stem) = name.strip_suffix(".dll") else {
                return Err(error());
            };
            if stem.is_empty()
                || !stem
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'.' | b'-'))
                || hash.len() != 64
                || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(error());
            }
            let mut digest = [0; 32];
            for (index, byte) in digest.iter_mut().enumerate() {
                *byte =
                    u8::from_str_radix(&hash[index * 2..index * 2 + 2], 16).map_err(|_| error())?;
            }
            if libraries
                .insert(name.to_ascii_lowercase(), Library { name, digest })
                .is_some()
            {
                return Err(error());
            }
        }
        if inventory.binaries.is_empty() || inventory.plugins.is_empty() {
            return Err(error());
        }
        Ok(inventory)
    }
}

fn verify_libraries(
    folder: &Path,
    libraries: &Libraries<'_>,
    locks: &mut Vec<File>,
    stage: Option<&Path>,
    subset: Option<&HashSet<&str>>,
) -> io::Result<()> {
    for (name, entry) in libraries {
        let mut file = open_locked(&folder.join(entry.name), false)?;
        if sha256(&mut file)? != entry.digest {
            return Err(invalid(format!(
                "The bundled {} has an unexpected checksum.",
                entry.name
            )));
        }
        if let Some(path) = stage.filter(|_| subset.is_none_or(|set| set.contains(name.as_str()))) {
            copy_verified(&mut file, &path.join(entry.name))?;
        }
        locks.push(file);
    }
    Ok(())
}

pub(super) fn copy_verified(file: &mut File, path: &Path) -> io::Result<()> {
    // The original handle retains its deny-write/delete sharing from hashing.
    // Do not reopen the input by name or copy its ACL or alternate data streams.
    file.rewind()?;
    io::copy(file, &mut File::create_new(path)?)?;
    Ok(())
}

fn check_listing<'a>(
    folder: &Path,
    expected: impl Iterator<Item = &'a str>,
    allow_documents: bool,
) -> io::Result<()> {
    let mut missing: HashSet<_> = expected.collect();
    let mut documents = HashSet::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .to_str()
            .ok_or_else(|| invalid("The bundle contains an unexpected filename."))?
            .to_ascii_lowercase();
        let metadata = entry.metadata()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid("The bundle contains a reparse point."));
        }
        if missing.remove(name.as_str()) {
            continue;
        }
        if !allow_documents
            || !DOCUMENTS.contains(&name.as_str())
            || !metadata.is_file()
            || !documents.insert(name)
        {
            return Err(invalid(
                "The bundle contains an unexpected file or directory.",
            ));
        }
    }
    if !missing.is_empty() {
        return Err(invalid(
            "The bundle is missing a verified file or directory.",
        ));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "webrust2-mse.exe";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn inventory() -> String {
        format!("{ABC}  bin/Core.dll\r\n{ABC}  lib/gstreamer-1.0/gstplugin.dll\r\n")
    }

    #[test]
    fn docked_runtime_keeps_the_pinned_graphics_and_media_runtime() {
        let inventory = Inventory::parse(include_str!("mse-runtime.sha256")).unwrap();
        let libs: HashSet<_> = DOCKED_LIBS.lines().collect();
        assert_eq!(libs.len(), DOCKED_LIBS.lines().count());
        assert!(libs
            .iter()
            .all(|name| inventory.binaries.contains_key(*name)));
        assert!(libs.len() < inventory.binaries.len());
        for required in [
            "libegl.dll",
            "libglesv2.dll",
            "gstd3d11-1.0-0.dll",
            "gstreamer-1.0-0.dll",
        ] {
            assert!(libs.contains(required));
        }
        for plugin in ["gstd3d11.dll", "gstlibav.dll", "gstmse.dll", "gstdav1d.dll"] {
            assert!(inventory.plugins.contains_key(plugin));
        }
    }

    #[test]
    fn inventory_accepts_only_reviewed_layout_and_unique_windows_names() {
        let contents = inventory();
        let parsed = Inventory::parse(&contents).unwrap();
        assert_eq!(parsed.binaries["core.dll"].name, "Core.dll");
        assert_eq!(
            parsed.plugins["gstplugin.dll"].digest,
            sha256(&b"abc"[..]).unwrap()
        );

        for path in [
            "bin/core.dll",
            "bin/../extra.dll",
            r"bin/lib\extra.dll",
            "bin/extra.dll:stream",
            "bin/extra.exe",
            "gst/lib/gstreamer-1.0/extra.dll",
            "lib/gstreamer-1.0/nested/extra.dll",
        ] {
            assert!(
                Inventory::parse(&format!("{contents}{ABC}  {path}\n")).is_err(),
                "{path}"
            );
        }
        assert!(Inventory::parse(&format!("{contents}not-a-hash  bin/extra.dll")).is_err());
        assert!(Inventory::parse(&format!("{ABC}  bin/Core.dll\n")).is_err());
    }

    #[test]
    fn launch_environment_replaces_overrides_and_rejects_plugin_path_lists() {
        let folder = Path::new(r"C:\Astra\WebRust2\mse");
        let expected_plugins = folder.join(GST).join(LIB).join(PLUGINS);
        let mut command = Command::new(EXE);
        command.env("GST_PLUGIN_PATH", "elsewhere");
        command.env("GST_PLUGIN_SCANNER", "elsewhere");
        command.env("PATH", "elsewhere");
        configure_command(&mut command, folder).unwrap();

        let environment: HashMap<_, _> = command.get_envs().collect();
        assert!(!environment.contains_key(std::ffi::OsStr::new("GST_PLUGIN_PATH")));
        assert!(!environment.contains_key(std::ffi::OsStr::new("GST_PLUGIN_SCANNER")));
        assert_eq!(
            environment[std::ffi::OsStr::new("GST_PLUGIN_SYSTEM_PATH_1_0")],
            Some(expected_plugins.as_os_str()),
        );
        assert_eq!(
            environment[std::ffi::OsStr::new("PATH")],
            command.get_current_dir().map(Path::as_os_str),
        );
        assert!(configure_command(&mut command, Path::new(r"C:\Astra;other")).is_err());
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let folder = std::env::temp_dir()
                .join(format!("astra-mse-runtime-{}-{stamp}", std::process::id()));
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn docked_stage_checks_excluded_files_and_pins_reduced_copies() {
        let source = Fixture::new();
        let target = Fixture::new();
        let plugins = source.0.join(GST).join(LIB).join(PLUGINS);
        fs::create_dir_all(&plugins).unwrap();
        let mut contents = inventory();
        for name in DOCKED_LIBS.lines() {
            contents.push_str(&format!("{ABC}  bin/{name}\n"));
            fs::write(source.0.join(name), b"abc").unwrap();
        }
        fs::write(plugins.join("gstplugin.dll"), b"abc").unwrap();
        fs::write(source.0.join(EXE), b"abc").unwrap();
        let mut binary = open_locked(&source.0.join(EXE), false).unwrap();
        let host = sha256(&b"abc"[..]).unwrap();
        let excluded = source.0.join("Core.dll");
        fs::write(&excluded, b"abc").unwrap();
        let pins = stage_docked(&source.0, EXE, &mut binary, host, &contents, &target.0).unwrap();
        assert!(!target.0.join("Core.dll").exists());
        let copied = target.0.join("libegl.dll");
        assert_eq!(fs::read(&copied).unwrap(), b"abc");
        assert!(fs::write(&copied, b"changed").is_err());
        drop(pins);
        fs::write(&excluded, b"unexpected").unwrap();
        let invalid = Fixture::new();
        assert!(stage_docked(&source.0, EXE, &mut binary, host, &contents, &invalid.0).is_err());
        assert!(!invalid.0.join(EXE).exists());
    }

    #[test]
    fn verifies_full_runtime_and_keeps_existing_libraries_locked() {
        let fixture = Fixture::new();
        let folder = &fixture.0;
        let plugins = folder.join(GST).join(LIB).join(PLUGINS);
        fs::create_dir_all(&plugins).unwrap();
        let dependency = folder.join("Core.dll");
        let plugin = plugins.join("gstplugin.dll");
        fs::write(folder.join(EXE), b"host verified separately").unwrap();
        fs::write(
            folder.join("RUST-STANDARD-LIBRARY-COPYRIGHT.html"),
            b"copyright",
        )
        .unwrap();
        fs::write(&dependency, b"abc").unwrap();
        fs::write(&plugin, b"abc").unwrap();

        let contents = inventory();
        let mut locks = Vec::new();
        verify(folder, EXE, &contents, &mut locks, None).unwrap();
        assert!(fs::write(&dependency, b"changed while locked").is_err());
        drop(locks);

        for unexpected in [
            folder.join("unknown.exe"),
            folder.join("webrust2-mse.exe.manifest"),
            plugins.join("unknown.dll"),
        ] {
            fs::write(&unexpected, b"extra").unwrap();
            assert!(verify(folder, EXE, &contents, &mut Vec::new(), None).is_err());
            fs::remove_file(unexpected).unwrap();
        }

        fs::remove_file(&plugin).unwrap();
        assert!(verify(folder, EXE, &contents, &mut Vec::new(), None).is_err());
        fs::write(&plugin, b"changed").unwrap();
        assert!(verify(folder, EXE, &contents, &mut Vec::new(), None).is_err());
    }
}
