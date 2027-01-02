//! Disposable AppContainer for the reviewed single-process Servo MSE player.
use super::runtime;
use std::{
    fs::{self, File},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    sync::{Arc, Mutex, Weak},
    thread,
    time::Duration,
};
use windows::core::PWSTR;
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, HANDLE},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        CreateWellKnownSid,
        Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
        EqualSid, FreeSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile,
            DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
        },
        TokenAppContainerSid, TokenCapabilities, TokenElevation, TokenIntegrityLevel,
        TokenIsAppContainer, TokenMandatoryPolicy, TokenUIAccess, TokenUser,
        WinCapabilityInternetClientSid, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
        SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_APPCONTAINER_INFORMATION, TOKEN_GROUPS,
        TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_MANDATORY_POLICY_NO_WRITE_UP,
        TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{CreateDirectoryW, GetVolumeInformationByHandleW},
    System::{
        Com::CoTaskMemFree,
        SystemServices::FILE_PERSISTENT_ACLS,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

const SE_GROUP_ENABLED: u32 = 0x4;
const SECURITY_MANDATORY_LOW_RID: u32 = 0x1000;
const SID_WORDS: usize = (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>());
const DOCKED_STAGE_CAPACITY: usize = 16;

pub(super) struct Session {
    stage: SessionStage,
    profile: Profile,
    local_app_data: PathBuf,
    capability: Box<[usize; SID_WORDS]>,
}

impl Session {
    pub(super) fn create() -> io::Result<Self> {
        Self::create_with_stage(false)
    }

    pub(super) fn create_docked() -> io::Result<Self> {
        Self::create_with_stage(true)
    }

    fn create_with_stage(docked: bool) -> io::Result<Self> {
        let mut capability = Box::new([0_usize; SID_WORDS]);
        let mut bytes = SECURITY_MAX_SID_SIZE;
        // SAFETY: the aligned SID buffer is writable and is at least `bytes` long.
        if unsafe {
            CreateWellKnownSid(
                WinCapabilityInternetClientSid,
                null_mut(),
                capability.as_mut_ptr().cast(),
                &mut bytes,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let internet = SID_AND_ATTRIBUTES {
            Sid: capability.as_mut_ptr().cast(),
            Attributes: SE_GROUP_ENABLED,
        };
        let stage_parent = runtime::local_temp()
            .ok_or_else(|| io::Error::other("Missing local temporary folder for Servo"))?;
        let local_app_data = stage_parent
            .parent()
            .ok_or_else(|| io::Error::other("Missing local application data folder for Servo"))?;
        let (profile, stage) = if docked {
            let (stage, identity) = DockedStage::lease(&stage_parent)?;
            let profile = Profile::create(&identity.name, &internet)?;
            if sid_string(profile.sid)? != identity.sid {
                return Err(io::Error::other(
                    "Windows returned an unexpected Servo AppContainer SID",
                ));
            }
            fs::create_dir_all(profile.data_path(&identity.sid)?.join("Temp"))?;
            (profile, SessionStage::Docked(stage))
        } else {
            let name = random_name("Astra.Servo")?;
            let profile = Profile::create(&name, &internet)?;
            let sid = sid_string(profile.sid)?;
            fs::create_dir_all(profile.data_path(&sid)?.join("Temp"))?;
            let stage = Stage::create(&stage_parent, &name, [sid.as_str()])?;
            (profile, SessionStage::Standalone(stage))
        };
        Ok(Self {
            stage,
            profile,
            local_app_data: local_app_data.to_owned(),
            capability,
        })
    }

    pub(super) fn stage(&self) -> &Path {
        match &self.stage {
            SessionStage::Standalone(stage) => &stage.path,
            SessionStage::Docked(stage) => &stage.stage.path,
        }
    }

    pub(super) fn initialize_stage(
        &self,
        init: impl FnOnce() -> io::Result<(Vec<File>, [u8; 32])>,
    ) -> io::Result<[u8; 32]> {
        let SessionStage::Docked(stage) = &self.stage else {
            return Err(io::Error::other(
                "Servo stage initialization requires a docked session",
            ));
        };
        stage.initialize(init)
    }

    pub(super) fn cleanup(self) -> io::Result<()> {
        let Self {
            stage, mut profile, ..
        } = self;
        let stage = match stage {
            SessionStage::Standalone(mut stage) => stage.remove(),
            SessionStage::Docked(stage) => {
                Arc::into_inner(stage).map_or(Ok(()), DockedStage::remove)
            }
        };
        let profile = profile.delete();
        match (stage, profile) {
            (Ok(()), result) | (result, Ok(())) => result,
            (Err(stage), Err(profile)) => Err(io::Error::other(format!("{stage}\n{profile}"))),
        }
    }

    pub(super) fn configure(&self, command: &mut Command) {
        // CreateProcess redirects these values under this AppContainer's AC
        // directory. Supply trusted, ordinary paths so Windows scopes them once.
        let temp = self.local_app_data.join("Temp");
        command
            .env("LOCALAPPDATA", &self.local_app_data)
            .env("TMP", &temp)
            .env("TEMP", &temp);
    }

    pub(super) fn internet(&self) -> SID_AND_ATTRIBUTES {
        SID_AND_ATTRIBUTES {
            Sid: self.capability.as_ptr().cast_mut().cast(),
            Attributes: SE_GROUP_ENABLED,
        }
    }

    pub(super) fn security_capabilities(
        &self,
        internet: &mut SID_AND_ATTRIBUTES,
    ) -> SECURITY_CAPABILITIES {
        SECURITY_CAPABILITIES {
            AppContainerSid: self.profile.sid,
            Capabilities: internet,
            CapabilityCount: 1,
            Reserved: 0,
        }
    }

    pub(super) fn attest(&self, process: HANDLE) -> io::Result<()> {
        let token = process_token(process)?;
        let token = token.as_raw_handle();
        if token_dword(token, TokenIsAppContainer)? == 0
            || token_dword(token, TokenElevation)? != 0
            || token_dword(token, TokenUIAccess)? != 0
            || token_dword(token, TokenMandatoryPolicy)? & TOKEN_MANDATORY_POLICY_NO_WRITE_UP == 0
        {
            return Err(io::Error::other(
                "Windows did not apply the Servo AppContainer token policy",
            ));
        }
        let package = TokenBuffer::read(token, TokenAppContainerSid)?;
        let package_sid = package
            .field::<TOKEN_APPCONTAINER_INFORMATION>()?
            .TokenAppContainer;
        // SAFETY: the token buffer and expected package SID are live.
        if package_sid.is_null() || unsafe { EqualSid(package_sid, self.profile.sid) } == 0 {
            return Err(io::Error::other(
                "Windows did not apply the Servo AppContainer identity",
            ));
        }
        let integrity = TokenBuffer::read(token, TokenIntegrityLevel)?;
        let sid = integrity.field::<TOKEN_MANDATORY_LABEL>()?.Label.Sid;
        if sid.is_null() {
            return Err(io::Error::other(
                "Windows returned an empty Servo integrity SID",
            ));
        }
        // SAFETY: Windows supplied a validated integrity SID in this token buffer.
        let rid = unsafe {
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return Err(io::Error::other(
                    "Windows returned an empty Servo integrity SID",
                ));
            }
            *GetSidSubAuthority(sid, u32::from(count - 1))
        };
        if rid > SECURITY_MANDATORY_LOW_RID {
            return Err(io::Error::other(
                "Windows did not apply low integrity to Servo",
            ));
        }
        let capabilities = TokenBuffer::read(token, TokenCapabilities)?;
        let groups = capabilities.field::<TOKEN_GROUPS>()?;
        let capability = groups.Groups[0];
        // SAFETY: the token groups and the expected capability SID are live.
        if groups.GroupCount != 1
            || capability.Attributes & SE_GROUP_ENABLED == 0
            || capability.Sid.is_null()
            || unsafe { EqualSid(capability.Sid, self.internet().Sid) } == 0
        {
            return Err(io::Error::other(
                "Windows did not apply the Servo Internet-only capability policy",
            ));
        }
        Ok(())
    }
}

fn random_name(prefix: &str) -> io::Result<String> {
    let mut nonce = [0_u8; 16];
    // SAFETY: the fixed buffer is writable and the OS owns RNG state.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            nonce.as_mut_ptr(),
            nonce.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "Could not allocate a Servo session identity ({status:#010x})"
        )));
    }
    Ok(format!("{prefix}.{:032x}", u128::from_be_bytes(nonce)))
}

struct StageIdentity {
    name: String,
    sid: String,
}

impl StageIdentity {
    fn reserve() -> io::Result<Self> {
        let name = random_name("Astra.Servo")?;
        let wide_name = wide(&name);
        let mut sid = null_mut();
        // SAFETY: the name is NUL terminated and the SID output is writable.
        let status =
            unsafe { DeriveAppContainerSidFromAppContainerName(wide_name.as_ptr(), &mut sid) };
        hresult(status, "Could not derive a Servo AppContainer SID")?;
        if sid.is_null() {
            return Err(io::Error::other(
                "Windows returned an empty Servo AppContainer SID",
            ));
        }
        let value = sid_string(sid);
        // SAFETY: Windows allocated this SID on success and it is no longer needed.
        unsafe { FreeSid(sid) };
        Ok(Self { name, sid: value? })
    }
}

enum SessionStage {
    Standalone(Stage),
    Docked(Arc<DockedStage>),
}

struct DockedStage {
    // Drop the file locks before removal, including when startup returns early.
    state: Mutex<DockedStageState>,
    stage: Stage,
}

struct DockedStageState {
    available: Vec<StageIdentity>,
    initialization: StageInitialization,
}

enum StageInitialization {
    Pending,
    Ready {
        _locks: Vec<File>,
        host_pin: [u8; 32],
    },
    Failed(String),
}

impl DockedStage {
    fn lease(parent: &Path) -> io::Result<(Arc<Self>, StageIdentity)> {
        static CURRENT_STAGE: Mutex<Weak<DockedStage>> = Mutex::new(Weak::new());
        let mut current = CURRENT_STAGE
            .lock()
            .map_err(|_| io::Error::other("The Servo staging pool could not be locked"))?;
        if let Some(stage) = current.upgrade() {
            let identity = stage
                .state
                .lock()
                .map_err(|_| io::Error::other("The Servo runtime stage could not be locked"))?
                .available
                .pop();
            if let Some(identity) = identity {
                return Ok((stage, identity));
            }
        }

        let mut identities: Vec<StageIdentity> = Vec::with_capacity(DOCKED_STAGE_CAPACITY);
        for _ in 0..DOCKED_STAGE_CAPACITY {
            let identity = StageIdentity::reserve()?;
            if identities.iter().any(|other| other.sid == identity.sid) {
                return Err(io::Error::other(
                    "Windows returned a duplicate Servo AppContainer SID",
                ));
            }
            identities.push(identity);
        }
        let name = random_name("Astra.Servo.Stage")?;
        let stage = Stage::create(
            parent,
            &name,
            identities.iter().map(|identity| identity.sid.as_str()),
        )?;
        // Consuming an identity prevents tabs from inheriting an earlier profile.
        let identity = identities
            .pop()
            .expect("a docked stage has at least one identity");
        let stage = Arc::new(Self {
            state: Mutex::new(DockedStageState {
                available: identities,
                initialization: StageInitialization::Pending,
            }),
            stage,
        });
        *current = Arc::downgrade(&stage);
        Ok((stage, identity))
    }

    fn initialize(
        &self,
        init: impl FnOnce() -> io::Result<(Vec<File>, [u8; 32])>,
    ) -> io::Result<[u8; 32]> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("The Servo runtime stage could not be locked"))?;
        match &state.initialization {
            StageInitialization::Pending => {}
            StageInitialization::Ready { host_pin, .. } => return Ok(*host_pin),
            StageInitialization::Failed(message) => return Err(io::Error::other(message.clone())),
        }
        match init() {
            Ok((locks, host_pin)) => {
                state.initialization = StageInitialization::Ready {
                    _locks: locks,
                    host_pin,
                };
                Ok(host_pin)
            }
            Err(error) => {
                state.available.clear();
                state.initialization = StageInitialization::Failed(error.to_string());
                Err(error)
            }
        }
    }

    fn remove(self) -> io::Result<()> {
        let Self { state, mut stage } = self;
        drop(state);
        stage.remove()
    }
}

struct Profile {
    name: Option<Vec<u16>>,
    sid: PSID,
}

// SAFETY: the SID is an owned, unshared Windows heap allocation. Windows
// permits FreeSid and deletion of the named profile on any thread.
unsafe impl Send for Profile {}

impl Profile {
    fn create(name: &str, internet: &SID_AND_ATTRIBUTES) -> io::Result<Self> {
        let name = wide(name);
        let description = wide("Disposable Astra Servo content session");
        let mut sid = null_mut();
        // SAFETY: strings and SID are live and the SID output is writable.
        let status = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                description.as_ptr(),
                internet,
                1,
                &mut sid,
            )
        };
        // A collision fails startup. There is no reuse of an existing profile.
        hresult(status, "Could not create a Servo AppContainer profile")?;
        let profile = Self {
            name: Some(name),
            sid,
        };
        if profile.sid.is_null() {
            return Err(io::Error::other(
                "Windows returned an empty Servo AppContainer SID",
            ));
        }
        Ok(profile)
    }

    fn data_path(&self, sid: &str) -> io::Result<PathBuf> {
        let sid = wide(sid);
        let mut value = null_mut();
        // SAFETY: the SID is a terminated string and value is a writable output pointer.
        let status = unsafe { GetAppContainerFolderPath(sid.as_ptr(), &mut value) };
        // SAFETY: on success the API returns a terminated COM-allocated string.
        let path = (status >= 0 && !value.is_null()).then(|| unsafe {
            PathBuf::from(std::ffi::OsString::from_wide(
                PWSTR::from_raw(value).as_wide(),
            ))
        });
        unsafe { CoTaskMemFree(value.cast()) };
        hresult(
            status,
            "Could not locate the Servo AppContainer data folder",
        )?;
        path.filter(|path| path.is_absolute()).ok_or_else(|| {
            io::Error::other("Windows returned an invalid Servo AppContainer data folder")
        })
    }

    fn delete(&mut self) -> io::Result<()> {
        let Some(name) = self.name.as_ref() else {
            return Ok(());
        };
        // SAFETY: the name identifies the profile this instance just created.
        let status = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
        hresult(status, "Could not delete the Servo AppContainer profile")?;
        self.name = None;
        Ok(())
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = self.delete();
        // SAFETY: this instance owns the SID allocation returned by Windows.
        if !self.sid.is_null() {
            unsafe { FreeSid(self.sid) };
        }
    }
}

struct Stage {
    path: PathBuf,
    cleanup_pending: bool,
}

impl Stage {
    fn create<'a>(
        parent: &Path,
        name: &str,
        package_sids: impl IntoIterator<Item = &'a str>,
    ) -> io::Result<Self> {
        let parents = runtime::lock_installation(parent)?;
        let directory = parents
            .last()
            .ok_or_else(|| io::Error::other("Missing Servo staging parent"))?;
        let mut flags = 0;
        // SAFETY: the directory handle and the file-system flags output are live.
        if unsafe {
            GetVolumeInformationByHandleW(
                directory.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if flags & FILE_PERSISTENT_ACLS == 0 {
            return Err(io::Error::other(
                "Servo staging requires a file system with persistent ACLs",
            ));
        }
        let path = parent.join(name);
        // Only the launcher and SYSTEM can modify these copies. OWNER RIGHTS
        // suppresses implicit owner WRITE_DAC. Each admitted package SID gets RX only.
        let current = process_token(unsafe { GetCurrentProcess() })?;
        let token = TokenBuffer::read(current.as_raw_handle(), TokenUser)?;
        let user_sid = sid_string(token.field::<TOKEN_USER>()?.User.Sid)?;
        let mut sddl = format!("D:P(A;OICI;FA;;;{user_sid})(A;OICI;FA;;;SY)(A;OICI;RC;;;OW)");
        for package_sid in package_sids {
            sddl.push_str(&format!("(A;OICI;FRFX;;;{package_sid})"));
        }
        let sddl = wide(&sddl);
        let mut descriptor = null_mut();
        // SAFETY: the descriptor output is writable and sddl is NUL terminated.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the name and explicit, private DACL stay live until the call returns.
        let result = if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self {
                path,
                cleanup_pending: true,
            })
        };
        unsafe { LocalFree(descriptor) };
        result
    }

    fn remove(&mut self) -> io::Result<()> {
        if !self.cleanup_pending {
            return Ok(());
        }
        let mut result = fs::remove_dir_all(&self.path);
        // A filesystem scanner can briefly hold a staged image open after Servo exits.
        if matches!(
            result.as_ref().err().and_then(io::Error::raw_os_error),
            Some(code) if code == ERROR_SHARING_VIOLATION as i32 || code == ERROR_LOCK_VIOLATION as i32
        ) {
            thread::sleep(Duration::from_millis(100));
            result = fs::remove_dir_all(&self.path);
        }
        match result {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(io::Error::other(
                format!("Could not remove the Servo runtime stage. {error}"),
            )),
            _ => {
                self.cleanup_pending = false;
                Ok(())
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut value = null_mut();
    // SAFETY: callers pass a live, Windows-generated SID and writable output.
    if unsafe { ConvertSidToStringSidW(sid, &mut value) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: success returns a NUL-terminated Windows SID string.
    let result = unsafe { PWSTR::from_raw(value).to_string() };
    unsafe { LocalFree(value.cast()) };
    result.map_err(io::Error::other)
}

fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut raw = null_mut();
    // SAFETY: process is live and raw is writable. Only query access is needed.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn token_dword(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<u32> {
    let mut value = 0_u32;
    let mut bytes = 0;
    // SAFETY: callers use only DWORD information classes.
    if unsafe {
        GetTokenInformation(
            token,
            class,
            (&raw mut value).cast(),
            size_of::<u32>() as u32,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

struct TokenBuffer {
    storage: Vec<usize>,
    bytes: usize,
}

impl TokenBuffer {
    fn read(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: null data with zero size asks Windows how much storage it needs.
        unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut bytes) };
        if bytes == 0 || bytes > 4096 {
            return Err(io::Error::other(
                "Unexpected Windows token information size",
            ));
        }
        let mut storage = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
        // SAFETY: the aligned, writable backing storage is at least `bytes` long.
        if unsafe {
            GetTokenInformation(token, class, storage.as_mut_ptr().cast(), bytes, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            storage,
            bytes: bytes as usize,
        })
    }

    fn field<T>(&self) -> io::Result<&T> {
        if self.bytes < size_of::<T>() {
            return Err(io::Error::other("Incomplete Windows token information"));
        }
        // SAFETY: callers match T to the class passed to read. All requested
        // layouts are DWORD- or pointer-aligned. Embedded pointers stay live.
        Ok(unsafe { &*self.storage.as_ptr().cast::<T>() })
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn hresult(status: i32, message: &str) -> io::Result<()> {
    if status < 0 {
        Err(io::Error::other(format!("{message} ({status:#010x})")))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn docked_leases_share_one_immutable_stage_and_never_reuse_identities() {
        let temp = runtime::local_temp().expect("local temporary directory");
        let mut leases = Vec::new();
        let mut names = HashSet::new();
        let mut sids = HashSet::new();
        for _ in 0..DOCKED_STAGE_CAPACITY {
            let (stage, identity) = DockedStage::lease(&temp).unwrap();
            assert!(names.insert(identity.name));
            assert!(sids.insert(identity.sid));
            if let Some(first) = leases.first() {
                assert!(Arc::ptr_eq(first, &stage));
            }
            leases.push(stage);
        }
        let path = leases[0].stage.path.clone();
        let (other, _) = DockedStage::lease(&temp).unwrap();
        assert_ne!(other.stage.path, path);
        let other_path = other.stage.path.clone();
        let error = other.initialize(|| Err(io::Error::other("verification failed")));
        assert!(error.is_err());
        assert!(other
            .initialize(|| panic!("failed stage was reused"))
            .is_err());
        drop(other);
        assert!(!other_path.exists());

        let file = path.join("runtime");
        leases[0]
            .initialize(|| {
                fs::write(&file, b"test")?;
                Ok((vec![super::super::open_locked(&file, false)?], [42; 32]))
            })
            .unwrap();
        leases.truncate(1);
        let pin = leases[0]
            .initialize(|| panic!("repeated verification"))
            .unwrap();
        assert_eq!(pin, [42; 32]);
        assert!(fs::write(&file, b"overwritten").is_err());
        drop(leases);
        assert!(!path.exists());
    }
}
