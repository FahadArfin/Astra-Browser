//! Astra owns only freshly initialized roots and the profiles it creates inside them.
use std::env;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ROOT_MARKER: &str = ".astra-data-v1";
const PROFILE_MARKER: &str = ".astra-profile-v1";
const PASSWORD_SAVING_MARKER: &str = ".astra-webview2-password-saving-v1";
const GENERAL_AUTOFILL_MARKER: &str = ".astra-webview2-general-autofill-v1";
const ENGINE: &str = "WebView2";

#[derive(Clone, Debug)]
pub struct Profile {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub name: String,
    pub private: bool,
    pub(super) require_unelevated: bool,
    // Keep the cleanup target separate from editable public fields. Only the
    // final owner may clean up, after the app has shut down its controllers.
    _session: Option<Arc<PrivateDir>>,
}

pub(crate) fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || name.trim() != name
        || name.starts_with('-')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
    {
        return Err("Use 1–64 English letters, digits, spaces, hyphens or underscores. Avoid surrounding spaces and a leading hyphen.".into());
    }
    let upper = name.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
        )
    {
        return Err("This name is reserved by Windows.".into());
    }
    Ok(())
}

fn io_error(err: io::Error) -> String {
    format!("Cannot access the Astra data folder ({err}).")
}

#[cfg(windows)]
fn redirected(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn redirected(meta: &Metadata) -> bool {
    meta.is_symlink()
}

pub(crate) fn reading_bundle(profile: &Path) -> Result<PathBuf, String> {
    use std::io::Write;
    let folder = profile.join("reading-time-v1");
    let files = [
        (
            "manifest.json",
            include_bytes!("../../../extensions/reading-time/manifest.json").as_slice(),
        ),
        (
            "reading.js",
            include_bytes!("../../../extensions/reading-time/reading.js").as_slice(),
        ),
    ];
    match fs::create_dir(&folder) {
        Ok(()) => {
            for (name, data) in files {
                fs::File::create_new(folder.join(name))
                    .and_then(|mut f| f.write_all(data))
                    .map_err(io_error)?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && directory(&folder) => {
            for (name, data) in files {
                let p = folder.join(name);
                let meta = fs::symlink_metadata(&p).map_err(io_error)?;
                if redirected(&meta)
                    || !meta.is_file()
                    || meta.len() != data.len() as u64
                    || fs::read(&p).map_err(io_error)? != data
                {
                    return Err("Reading Time files have changed. Installation stopped.".into());
                }
            }
        }
        Err(e) => return Err(io_error(e)),
    }
    Ok(folder)
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && !redirected(&m))
}

fn marked(path: &Path, marker: &str) -> bool {
    path.join(marker)
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && !redirected(&m) && m.len() == 0)
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && directory(path) => Ok(()),
        Err(e) => Err(io_error(e)),
    }
}

fn data_root(root: Option<PathBuf>) -> Result<PathBuf, String> {
    let path = match root {
        Some(path) => path,
        None => {
            let local = env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .ok_or("Cannot locate the local application data directory.")?;
            local.join("Astra")
        }
    };
    let root = std::path::absolute(path).map_err(io_error)?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(root.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        {
            return Err("Choose a local drive for Astra data.".into());
        }
    }
    if root.parent().is_none() {
        return Err("Choose a dedicated Astra data folder.".into());
    }
    // Check every existing ancestor before creating children. Refuse nested
    // data roots, common browser profile trees and junctions even for CLI input.
    for ancestor in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if ancestor.parent().is_none() {
            continue;
        }
        let name = ancestor
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Invalid data folder.")?;
        if name.ends_with(['.', ' '])
            || name.contains(':')
            || name.eq_ignore_ascii_case("User Data")
        {
            return Err("Choose a dedicated Astra data folder outside other browsers.".into());
        }
        if !directory(ancestor) {
            ensure_directory(ancestor)?;
        }
        if (ancestor != root && marked(ancestor, ROOT_MARKER))
            || ["Local State", "Preferences", "profiles.ini", "prefs.js"]
                .iter()
                .any(|file| ancestor.join(file).symlink_metadata().is_ok())
        {
            return Err("Choose a dedicated Astra data folder outside other browsers.".into());
        }
    }
    if !marked(&root, ROOT_MARKER) {
        if root.read_dir().map_err(io_error)?.next().is_some() {
            return Err("Choose an empty folder or an existing Astra data folder.".into());
        }
        File::create_new(root.join(ROOT_MARKER)).map_err(io_error)?;
    }
    Ok(root)
}

fn owned_profile(dir: &Path) -> bool {
    directory(dir) && marked(dir, PROFILE_MARKER) && directory(&dir.join(ENGINE))
}

fn persistent(root: &Path, name: &str, exclusive: bool) -> Result<PathBuf, String> {
    let profiles = root.join("profiles");
    ensure_directory(&profiles)?;
    let dir = profiles.join(name);
    match fs::create_dir(&dir) {
        Ok(()) => {
            fs::create_dir(dir.join(ENGINE)).map_err(io_error)?;
            File::create_new(dir.join(PROFILE_MARKER)).map_err(io_error)?;
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            if exclusive {
                return Err("A profile with that name already exists.".into());
            }
            if !owned_profile(&dir) {
                return Err("This folder is not a valid Astra profile.".into());
            }
            // Include the database, backup, lock and SQLite sidecars.
            for child in dir.read_dir().map_err(io_error)? {
                if redirected(&child.map_err(io_error)?.metadata().map_err(io_error)?) {
                    return Err("A redirected file was found in the Astra profile.".into());
                }
            }
        }
        Err(e) => return Err(io_error(e)),
    }
    Ok(dir)
}

fn available_profile_name(destination: &Path) -> Result<(), String> {
    match destination.symlink_metadata() {
        Ok(_) => Err("A profile with that name already exists. Choose a different name.".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

struct ImportStaging {
    path: PathBuf,
    published: bool,
}

impl ImportStaging {
    fn create(profiles: &Path) -> Result<Self, String> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for index in 0..64 {
            let path = profiles.join(format!(".import-{}-{stamp}-{index}", process::id()));
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        published: false,
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(io_error(error)),
            }
        }
        Err("Cannot allocate a temporary import profile.".into())
    }

    fn publish(mut self, destination: &Path) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;

        // Both paths are on the same local drive. MoveFileW fails if the new name is occupied.
        let extended = |path: &Path| -> Vec<u16> {
            r"\\?\"
                .encode_utf16()
                .chain(path.as_os_str().encode_wide())
                .chain([0])
                .collect()
        };
        let source = extended(&self.path);
        let target = extended(destination);
        if unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) } != 0 {
            self.published = true;
            return Ok(());
        }
        let error = io::Error::last_os_error();
        available_profile_name(destination)?;
        Err(io_error(error))
    }
}

impl Drop for ImportStaging {
    fn drop(&mut self) {
        if self.published || !self.path.ancestors().all(directory) {
            return;
        }
        // The engine has not started. Remove the empty engine folder and flat store files.
        let _ = fs::remove_dir(self.path.join(ENGINE));
        if let Ok(entries) = self.path.read_dir() {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && !redirected(&m))
                {
                    let _ = fs::remove_file(path);
                }
            }
        }
        let _ = fs::remove_dir(&self.path);
    }
}

#[derive(Debug)]
struct PrivateDir {
    path: PathBuf,
    marker: String,
    // Keep the newly created directory from being renamed or replaced
    // underneath us until cleanup has finished touching the engine folder.
    #[cfg(windows)]
    guard: Option<File>,
}

impl PrivateDir {
    fn create(root: &Path) -> Result<Self, String> {
        let base = root.join("private");
        ensure_directory(&base)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for index in 0..64 {
            let dir = base.join(format!("session-{}-{stamp}-{index}", process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    #[cfg(windows)]
                    let guard = {
                        use std::os::windows::fs::OpenOptionsExt;
                        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
                        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
                        const FILE_SHARE_READ_WRITE: u32 = 3;
                        let guard = File::options()
                            .read(true)
                            .share_mode(FILE_SHARE_READ_WRITE)
                            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                            .open(&dir)
                            .map_err(io_error)?;
                        if redirected(&guard.metadata().map_err(io_error)?) {
                            return Err("Cannot open a redirected private directory.".into());
                        }
                        Some(guard)
                    };
                    let marker = format!(".astra-private-{stamp}-{index}");
                    return Self::finish_create(
                        dir,
                        marker,
                        #[cfg(windows)]
                        guard,
                    );
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io_error(e)),
            }
        }
        Err("Cannot allocate a fresh private session.".into())
    }

    fn finish_create(
        path: PathBuf,
        marker: String,
        #[cfg(windows)] guard: Option<File>,
    ) -> Result<Self, String> {
        let engine = path.join(ENGINE);
        let initialized = fs::create_dir(&engine).and_then(|()| {
            File::create_new(engine.join(&marker)).inspect_err(|_| {
                if engine.ancestors().all(directory) {
                    let _ = fs::remove_dir(&engine);
                }
            })
        });

        match initialized {
            Ok(_) => Ok(Self {
                path,
                marker,
                #[cfg(windows)]
                guard,
            }),
            Err(error) => {
                // Setup has not started WebView2. Roll back only empty directories.
                #[cfg(windows)]
                drop(guard);
                if path.ancestors().all(directory) {
                    let _ = fs::remove_dir(&path);
                }
                Err(io_error(error))
            }
        }
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        // Never sweep old sessions or delete an entire data root. InPrivate
        // mode must be set in the engine even if cleanup cannot run (crash).
        let engine = self.path.join(ENGINE);
        if !engine.ancestors().all(directory) || !marked(&engine, &self.marker) {
            return;
        }
        for attempt in 0..10 {
            if !self.path.ancestors().all(directory) {
                return;
            }
            if !directory(&engine) || fs::remove_dir_all(&engine).is_ok() {
                #[cfg(windows)]
                drop(self.guard.take());
                let _ = fs::remove_dir(&self.path);
                return;
            }
            // WebView2 processes can briefly retain handles after shutdown.
            if attempt < 9 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

pub fn open(root: Option<PathBuf>, name: &str, private: bool) -> Result<Profile, String> {
    validate_name(name)?;
    let root = data_root(root)?;
    let session = if private {
        Some(Arc::new(PrivateDir::create(&root)?))
    } else {
        None
    };
    let dir = match &session {
        Some(session) => session.path.clone(),
        None => persistent(&root, name, false)?,
    };
    Ok(Profile {
        root,
        dir,
        name: name.into(),
        private,
        require_unelevated: false,
        _session: session,
    })
}

impl Profile {
    pub(super) fn site_app_engine(&self, origin: &str) -> Result<PathBuf, String> {
        if self.private || !self.dir.ancestors().skip(1).all(directory) || !owned_profile(&self.dir)
        {
            return Err("Website apps require a regular Astra profile.".into());
        }
        let digest = crate::hash::sha256(origin.as_bytes()).map_err(io_error)?;
        let base = self.dir.join("site-apps");
        let key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let app = base.join(key);
        let engine = app.join(ENGINE);
        for folder in [&base, &app, &engine] {
            ensure_directory(folder)?;
        }
        Ok(engine)
    }

    fn owns_autofill_preferences(&self) -> bool {
        // The profile may have moved since it was opened. Refuse to follow
        // redirected directories when reading or changing consent.
        !self.private && self.dir.ancestors().skip(1).all(directory) && owned_profile(&self.dir)
    }

    // Keep consent outside session backups and browser imports. The marker
    // carries no credential data, and private sessions do not consult it.
    pub(super) fn password_saving(&self) -> bool {
        self.owns_autofill_preferences() && marked(&self.dir, PASSWORD_SAVING_MARKER)
    }

    pub(super) fn set_password_saving(&self, enabled: bool) -> Result<(), String> {
        self.set_autofill_marker(PASSWORD_SAVING_MARKER, "Password saving", enabled)
    }

    pub(super) fn general_autofill(&self) -> bool {
        self.owns_autofill_preferences() && marked(&self.dir, GENERAL_AUTOFILL_MARKER)
    }

    pub(super) fn set_general_autofill(&self, enabled: bool) -> Result<(), String> {
        self.set_autofill_marker(GENERAL_AUTOFILL_MARKER, "General autofill", enabled)
    }

    fn set_autofill_marker(&self, marker: &str, label: &str, enabled: bool) -> Result<(), String> {
        if !self.owns_autofill_preferences() {
            return Err(format!("{label} requires a regular Astra profile."));
        }
        let path = self.dir.join(marker);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() && !redirected(&metadata) && metadata.len() == 0 => {
                if !enabled {
                    fs::remove_file(path).map_err(io_error)?;
                }
            }
            Ok(_) => {
                return Err(format!(
                    "Astra could not verify the {} preference file.",
                    label.to_lowercase()
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if enabled {
                    File::create_new(path).map_err(io_error)?;
                }
            }
            Err(error) => return Err(io_error(error)),
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<String> {
        let base = self.root.join("profiles");
        if !directory(&base) {
            return vec![];
        }
        let Ok(entries) = fs::read_dir(base) else {
            return vec![];
        };
        let mut names: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                (validate_name(&name).is_ok() && owned_profile(&entry.path())).then_some(name)
            })
            .collect();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        names
    }

    /// Reserve a fresh destination for an empty profile.
    pub fn create(&self, name: &str) -> Result<PathBuf, String> {
        validate_name(name)?;
        persistent(&data_root(Some(self.root.clone()))?, name, true)
    }

    pub fn check_import_name(&self, name: &str) -> Result<(), String> {
        validate_name(name)?;
        available_profile_name(&self.root.join("profiles").join(name))
    }

    /// Publish the name only after its session store has closed successfully.
    pub fn create_import(
        &self,
        name: &str,
        write: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), String> {
        validate_name(name)?;
        let root = data_root(Some(self.root.clone()))?;
        let profiles = root.join("profiles");
        ensure_directory(&profiles)?;
        let destination = profiles.join(name);
        available_profile_name(&destination)?;
        let staging = ImportStaging::create(&profiles)?;
        fs::create_dir(staging.path.join(ENGINE)).map_err(io_error)?;
        write(&staging.path)?;
        File::create_new(staging.path.join(PROFILE_MARKER)).map_err(io_error)?;
        staging.publish(&destination)
    }

    pub(super) fn launch_command(&self, name: &str, private: bool) -> Result<Command, String> {
        validate_name(name)?;
        let mut child = Command::new(env::current_exe().map_err(io_error)?);
        child
            .arg("--data-dir")
            .arg(&self.root)
            .arg("--profile")
            .arg(name);
        if private {
            child.arg("--private");
        }
        if self.require_unelevated {
            child.arg("--require-unelevated");
        }
        Ok(child)
    }

    pub fn spawn(&self, name: &str, private: bool) -> Result<(), String> {
        self.launch_command(name, private)?
            .spawn()
            .map(drop)
            .map_err(|e| format!("Cannot launch Astra ({e})."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let path = env::temp_dir().join(format!(
                "astra profile test {}-{}-{}",
                process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn one_safe_component_only() {
        for invalid in [
            "",
            " ",
            ".",
            "..",
            "../Work",
            r"..\Work",
            "Work.",
            "Work ",
            " Work",
            "--private",
            "C:Work",
            "work:stream",
            "work\n",
            "NUL",
            "aux",
            "Con",
            "prn",
            "lPt1",
            "COM9",
            "Foo~1",
            &"x".repeat(65),
        ] {
            assert!(validate_name(invalid).is_err(), "accepted {invalid:?}");
        }
        assert!(validate_name("Work Profile_2-A").is_ok());
        assert!(validate_name(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn exclusive_import_and_reopen_preserve_existing_profile() {
        let temp = Scratch::new();
        let profile = open(Some(temp.0.clone()), "Default", false).unwrap();
        let new = profile.create("Business 2").unwrap();
        assert_eq!(new, temp.0.join("profiles/Business 2"));
        let db = new.join("session.sqlite3");
        fs::write(&db, b"existing").unwrap();
        assert!(profile.create("Business 2").is_err());
        #[cfg(windows)]
        assert!(profile.create("business 2").is_err());
        assert_eq!(fs::read(db).unwrap(), b"existing");
        assert_eq!(
            open(Some(temp.0.clone()), "Business 2", false).unwrap().dir,
            new
        );
        let foreign = temp.0.join("profiles/Unrelated");
        fs::create_dir(&foreign).unwrap();
        assert!(open(Some(temp.0.clone()), "Unrelated", false).is_err());
        assert!(foreign.read_dir().unwrap().next().is_none());
        assert_eq!(profile.list(), ["Business 2", "Default"]);
    }

    #[test]
    fn staged_import_publishes_only_after_the_write_and_preserves_name_collisions() {
        let temp = Scratch::new();
        let profile = open(Some(temp.0.clone()), "Default", false).unwrap();
        let profiles = temp.0.join("profiles");
        let destination = profiles.join("Import");
        let error = profile.create_import("Import", |staging| {
            assert_eq!(profile.list(), ["Default"]);
            fs::write(staging.join("session.lock"), b"temporary").unwrap();
            Err("Interrupted write".into())
        });
        assert_eq!(error, Err("Interrupted write".into()));
        assert_eq!(profiles.read_dir().unwrap().count(), 1);

        let race = profile.create_import("Import", |staging| {
            assert_eq!(profile.list(), ["Default"]);
            fs::write(staging.join("session.sqlite3"), b"staged").unwrap();
            fs::create_dir(&destination).unwrap();
            Ok(())
        });
        assert!(race.is_err());
        assert!(destination.read_dir().unwrap().next().is_none());
        fs::remove_dir(&destination).unwrap();

        profile
            .create_import("Import", |staging| {
                fs::write(staging.join("session.sqlite3"), b"staged").map_err(io_error)
            })
            .unwrap();
        assert_eq!(
            fs::read(destination.join("session.sqlite3")).unwrap(),
            b"staged"
        );
        assert_eq!(profile.list(), ["Default", "Import"]);
        assert_eq!(profiles.read_dir().unwrap().count(), 2);
    }

    #[test]
    fn password_saving_consent_stays_with_its_regular_profile() {
        let temp = Scratch::new();
        let regular = open(Some(temp.0.clone()), "Default", false).unwrap();
        let other = open(Some(temp.0.clone()), "Other", false).unwrap();
        let private = open(Some(temp.0.clone()), "Default", true).unwrap();

        assert!(!regular.password_saving());
        regular.set_password_saving(true).unwrap();
        let reopened = open(Some(temp.0.clone()), "Default", false).unwrap();
        assert!(reopened.password_saving());
        assert!(!other.password_saving());
        assert!(!private.password_saving());
        assert!(private.set_password_saving(true).is_err());

        reopened.set_password_saving(false).unwrap();
        assert!(!regular.password_saving());
    }

    #[test]
    fn general_autofill_consent_is_profile_local_and_independent_of_password_saving() {
        let temp = Scratch::new();
        let regular = open(Some(temp.0.clone()), "Default", false).unwrap();
        let other = open(Some(temp.0.clone()), "Other", false).unwrap();
        let private = open(Some(temp.0.clone()), "Default", true).unwrap();

        assert!(!regular.general_autofill());
        regular.set_general_autofill(true).unwrap();
        let reopened = open(Some(temp.0.clone()), "Default", false).unwrap();
        assert!(reopened.general_autofill());
        assert!(!reopened.password_saving());
        assert!(!other.general_autofill());
        assert!(!private.general_autofill());
        assert!(private.set_general_autofill(true).is_err());

        reopened.set_password_saving(true).unwrap();
        reopened.set_general_autofill(false).unwrap();
        assert!(!regular.general_autofill());
        assert!(regular.password_saving());
    }

    #[test]
    fn private_sessions_never_open_or_delete_regular_profiles() {
        let temp = Scratch::new();
        let first = open(Some(temp.0.clone()), "Default", true).unwrap();
        let keep = first.clone();
        let second = open(Some(temp.0.clone()), "Default", true).unwrap();
        assert!(!temp.0.join("profiles").exists());
        assert_ne!(first.dir, second.dir);
        let regular = open(Some(temp.0.clone()), "Default", false).unwrap();
        fs::write(regular.dir.join("session.sqlite3"), b"existing").unwrap();
        let session = first.dir.clone();
        fs::write(session.join(ENGINE).join("transient"), b"test").unwrap();
        drop(first);
        assert!(session.is_dir());
        drop(keep);
        assert!(!session.exists());
        assert!(second.dir.join(ENGINE).is_dir());
        assert_eq!(regular.list(), ["Default"]);
        assert_eq!(
            fs::read(regular.dir.join("session.sqlite3")).unwrap(),
            b"existing"
        );
    }

    #[test]
    fn private_setup_failure_removes_empty_session_directories() {
        let temp = Scratch::new();
        let session = temp.0.join("session");
        fs::create_dir(&session).unwrap();

        // A missing marker parent forces failure after the engine directory is created.
        assert!(PrivateDir::finish_create(
            session.clone(),
            "missing-parent/marker".into(),
            #[cfg(windows)]
            None,
        )
        .is_err());
        assert!(!session.exists());
    }

    #[test]
    fn cleanup_leaves_unrelated_replacement_untouched() {
        let temp = Scratch::new();
        let profile = open(Some(temp.0.clone()), "Default", true).unwrap();
        let engine = profile.dir.join(ENGINE);
        fs::rename(&engine, profile.dir.join("moved")).unwrap();
        fs::create_dir(&engine).unwrap();
        let unrelated = engine.join("unrelated");
        fs::write(&unrelated, b"keep").unwrap();
        drop(profile);
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
    }

    #[test]
    fn refuse_foreign_or_nested_roots_before_writing() {
        let temp = Scratch::new();
        fs::write(temp.0.join("Local State"), b"foreign").unwrap();
        assert!(open(Some(temp.0.clone()), "Default", false).is_err());
        assert!(open(Some(temp.0.join("Default/Astra")), "Default", true).is_err());
        assert_eq!(temp.0.read_dir().unwrap().count(), 1);
        let other = Scratch::new();
        fs::write(other.0.join("notes"), b"foreign").unwrap();
        assert!(open(Some(other.0.clone()), "Default", false).is_err());
        assert!(!other.0.join(ROOT_MARKER).exists());
        let fresh = Scratch::new();
        let profile = open(Some(fresh.0.clone()), "Default", false).unwrap();
        assert!(open(Some(profile.dir.join("nested")), "Default", true).is_err());
        assert!(!profile.dir.join("nested").exists());
    }

    #[cfg(windows)]
    #[test]
    fn redirected_paths_cannot_receive_profile_writes_or_cleanup() {
        use std::os::windows::fs::symlink_dir;
        let foreign = Scratch::new();
        let temp = Scratch::new();
        let alias = temp.0.join("alias");
        if let Err(error) = symlink_dir(&foreign.0, &alias) {
            if error.raw_os_error() == Some(1314) {
                // Windows requires developer mode or symlink privileges.
                return;
            }
            panic!("{error}");
        }
        assert!(open(Some(alias.join("child")), "Default", false).is_err());
        let root = temp.0.join("Astra");
        let profile = open(Some(root.clone()), "Default", false).unwrap();
        symlink_dir(&foreign.0, root.join("profiles/Work")).unwrap();
        assert!(profile.create("Work").is_err());
        assert!(open(Some(root.clone()), "Work", false).is_err());
        assert_eq!(profile.list(), ["Default"]);
        let private = open(Some(root.clone()), "Default", true).unwrap();
        let engine = private.dir.join(ENGINE);
        fs::rename(&engine, private.dir.join("moved")).unwrap();
        symlink_dir(&foreign.0, &engine).unwrap();
        drop(private);
        assert!(foreign.0.is_dir());
        assert!(foreign.0.read_dir().unwrap().next().is_none());
        let db = profile.dir.join("session.sqlite3");
        std::os::windows::fs::symlink_file(foreign.0.join("database"), &db).unwrap();
        assert!(open(Some(root.clone()), "Default", false).is_err());
        fs::remove_file(db).unwrap();
        fs::remove_dir(profile.dir.join(ENGINE)).unwrap();
        symlink_dir(&foreign.0, profile.dir.join(ENGINE)).unwrap();
        assert!(open(Some(root), "Default", false).is_err());
    }

    #[test]
    fn child_arguments_remain_separate_and_explicit() {
        use std::ffi::OsStr;
        let temp = Scratch::new();
        let profile = open(Some(temp.0.clone()), "Default", false).unwrap();
        assert!(profile.launch_command("--help", false).is_err());
        let child = profile.launch_command("Work 1", true).unwrap();
        assert_eq!(
            child.get_args().collect::<Vec<_>>(),
            [
                OsStr::new("--data-dir"),
                temp.0.as_os_str(),
                OsStr::new("--profile"),
                OsStr::new("Work 1"),
                OsStr::new("--private"),
            ]
        );
        assert_eq!(
            profile
                .launch_command("Work 1", false)
                .unwrap()
                .get_args()
                .len(),
            4
        );
    }
}
