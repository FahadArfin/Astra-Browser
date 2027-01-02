//! Start the pinned Servo executable in a private job and attest its policies while suspended.
use super::app_container;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    process::{Command, ExitStatus},
    ptr::{from_ref, null, null_mut},
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::{
        SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::SECURITY_CAPABILITIES,
    System::JobObjects::{
        CreateJobObjectW, IsProcessInJob, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    },
    System::Pipes::CreatePipe,
    System::StationsAndDesktops::{
        GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    },
    System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentThreadId, GetExitCodeProcess,
        GetProcessMitigationPolicy, InitializeProcThreadAttributeList, ProcessChildProcessPolicy,
        ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy, ResumeThread, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED,
        CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROCESS_MITIGATION_POLICY,
        PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESHOWWINDOW, STARTUPINFOEXW,
    },
    UI::WindowsAndMessaging::SW_HIDE,
};

// PROCESS_CREATION_MITIGATION_POLICY_*_ALWAYS_ON (WinBase.h).
// Disable legacy extension points such as AppInit DLLs and global hooks. Keep
// the existing image-load protections and allow the player's JIT and Win32 UI.
static MITIGATION_POLICY: u64 = (1 << 32) | (1 << 52) | (1 << 56) | (1 << 60);
// PROCESS_MITIGATION_IMAGE_LOAD_POLICY uses different bit positions on query.
const REQUIRED_IMAGE_FLAGS: u32 = 0b111;
// DisableExtensionPoints in PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY.
const DISABLE_EXTENSION_POINTS: u32 = 0b001;
// PROCESS_CREATION_CHILD_PROCESS_RESTRICTED (winnt.h).
static CHILD_PROCESS_POLICY: u32 = 1;
// PROCESS_MITIGATION_CHILD_PROCESS_POLICY query flags (winnt.h).
const NO_CHILD_PROCESS_CREATION: u32 = 0b001;
const ALLOW_SECURE_PROCESS_CREATION: u32 = 0b100;
const JOB_LIMITS: u32 = JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
const JOB_BREAKAWAY: u32 = JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
const TAB_PIPE_ENV: &str = "WEBRUST2_TAB_PIPE";
static TAB_PIPE_LAUNCH: Mutex<()> = Mutex::new(());

pub(super) struct Process {
    handle: OwnedHandle,
    pid: u32,
    app_container_attested: bool,
    // Standalone launches retain the job here. A docked tab takes the job
    // handle while its cleanup worker keeps the original process handle.
    job: Option<OwnedHandle>,
}

impl Process {
    /// The command must have been prepared by runtime::configure_command. The
    /// only environment supplied to Windows is the command's explicit entries.
    pub(super) fn spawn(
        command: &Command,
        sandbox: Option<&app_container::Session>,
        docked: bool,
    ) -> io::Result<Self> {
        Self::spawn_with_pipe(command, sandbox, docked, None)
    }

    /// Start a docked AppContainer host with a read-only tab command pipe.
    pub(super) fn spawn_shared(
        command: &mut Command,
        sandbox: &app_container::Session,
    ) -> io::Result<(Self, File)> {
        let mut read = null_mut();
        let mut write = null_mut();
        // SAFETY: both output slots are writable. Null security attributes
        // create two non-inheritable handles with the default security descriptor.
        if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: success returned a distinct owned handle for each endpoint.
        let reader = unsafe { OwnedHandle::from_raw_handle(read) };
        let writer = unsafe { File::from_raw_handle(write) };
        command.env(TAB_PIPE_ENV, (read as usize).to_string());
        let result = Self::spawn_with_pipe(command, Some(sandbox), true, Some(reader));
        command.env_remove(TAB_PIPE_ENV);
        result.map(|process| (process, writer))
    }

    fn spawn_with_pipe(
        command: &Command,
        sandbox: Option<&app_container::Session>,
        docked: bool,
        pipe_reader: Option<OwnedHandle>,
    ) -> io::Result<Self> {
        let program = wide_z(command.get_program())?;
        let mut args = command_line(command)?;
        let environment = environment_block(command)?;
        let directory = wide_z(
            command
                .get_current_dir()
                .ok_or_else(|| io::Error::other("Missing Servo working directory"))?
                .as_os_str(),
        )?;
        let mut desktop = current_desktop()?;
        let job = create_job()?;
        let job_list = [job.as_raw_handle()];
        let mut internet = sandbox.map(app_container::Session::internet);
        let capabilities = sandbox
            .zip(internet.as_mut())
            .map(|(session, internet)| session.security_capabilities(internet));
        let pipe_list = pipe_reader.as_ref().map(|reader| [reader.as_raw_handle()]);
        let mut attrs = Attributes::new(&job_list, capabilities.as_ref(), pipe_list.is_some())?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        if docked {
            startup.StartupInfo.dwFlags = STARTF_USESHOWWINDOW;
            startup.StartupInfo.wShowWindow = SW_HIDE as u16;
        }
        startup.lpAttributeList = attrs.as_mut_ptr();
        let mut result = PROCESS_INFORMATION::default();
        // Serialize shared launches and keep the read endpoint inheritable only
        // across the attribute update and process creation. Unrelated launchers
        // that broadly inherit handles do not participate in this lock.
        let inheritance = pipe_list
            .as_ref()
            .map(|_| TAB_PIPE_LAUNCH.lock())
            .transpose()
            .map_err(|_| io::Error::other("Servo tab pipe launch lock was poisoned"))?;
        // Drop the reader before releasing the lock, including on early returns.
        let pipe_reader = pipe_reader;
        if let Some(handles) = pipe_list.as_ref() {
            // SAFETY: the owned reader remains open through process creation.
            if unsafe { SetHandleInformation(handles[0], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles)?;
        }
        // SAFETY: the Win32 inputs are initialized and remain in scope, including
        // the mutable command line and the double-NUL-terminated environment.
        // The job list assigns the player before CreateProcessW returns.
        // The explicit image avoids search. Only a shared launch enables handle
        // inheritance, and Windows limits it to the listed pipe read handle.
        let created = unsafe {
            CreateProcessW(
                program.as_ptr(),
                args.as_mut_ptr(),
                null(),
                null(),
                i32::from(pipe_list.is_some()),
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_SUSPENDED
                    // Avoid a console host process even for console-subsystem
                    // Servo binaries. This host renders its own native window.
                    | DETACHED_PROCESS
                    | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                &startup.StartupInfo,
                &mut result,
            )
        };
        let launch_error = (created == 0).then(io::Error::last_os_error);
        drop(pipe_reader);
        drop(inheritance);
        if let Some(error) = launch_error {
            return Err(error);
        }
        // SAFETY: successful creation returned unique owned kernel handles.
        let process = unsafe { OwnedHandle::from_raw_handle(result.hProcess) };
        let thread = unsafe { OwnedHandle::from_raw_handle(result.hThread) };
        drop(attrs);
        let handle = process.as_raw_handle();
        let started = attest_launch(handle, job.as_raw_handle())
            .and_then(|()| sandbox.map_or(Ok(()), |session| session.attest(handle)))
            .and_then(|()| {
                // SAFETY: this handle owns the suspended primary thread.
                match unsafe { ResumeThread(thread.as_raw_handle()) } {
                    1 => Ok(()),
                    u32::MAX => Err(io::Error::last_os_error()),
                    _ => Err(io::Error::other("Unexpected Servo thread suspend count")),
                }
            });
        if let Err(error) = started {
            // SAFETY: this handle includes terminate access. Request direct
            // termination because this launch may have failed the membership check.
            unsafe { TerminateProcess(handle, 1) };
            // Close the private job before waiting so kill-on-close also takes effect.
            drop(job);
            return match wait_for_exit(&process, 5_000) {
                Ok(()) => Err(error),
                Err(wait_error) => Err(io::Error::other(format!(
                    "{error}. Could not confirm the rejected Servo host exited. {wait_error}"
                ))),
            };
        }
        Ok(Self {
            handle: process,
            pid: result.dwProcessId,
            // The suspended child passed Session::attest before it could run.
            app_container_attested: sandbox.is_some(),
            job: Some(job),
        })
    }

    pub(super) fn take_job(&mut self) -> Option<OwnedHandle> {
        self.job.take()
    }

    pub(super) fn tracking_handle(&self) -> io::Result<(u32, OwnedHandle)> {
        Ok((self.pid, self.handle.try_clone()?))
    }

    pub(super) fn lease(&self) -> Option<crate::metrics::players::Lease> {
        crate::metrics::players::Lease::new(
            self.pid,
            self.handle.as_raw_handle(),
            self.app_container_attested,
        )
    }

    pub(super) fn wait(&self) -> io::Result<ExitStatus> {
        wait_for_exit(&self.handle, INFINITE)?;
        let mut status = 0;
        // SAFETY: the process has exited and the owned handle is live.
        if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut status) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::from_raw(status))
    }
}

fn wait_for_exit(process: &OwnedHandle, timeout_ms: u32) -> io::Result<()> {
    // SAFETY: the borrowed process handle stays open throughout the wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), timeout_ms) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Timed out waiting for Servo to exit",
        )),
        _ => Err(io::Error::other("Unexpected Servo process wait result")),
    }
}

fn create_job() -> io::Result<OwnedHandle> {
    // SAFETY: null name and security attributes create a private,
    // non-inheritable job handle owned by Astra.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful creation returns a unique owned kernel handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_LIMITS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    // SAFETY: the job handle is live and limits describes the requested class.
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

fn attest_launch(process: HANDLE, job: HANDLE) -> io::Result<()> {
    let flags = mitigation_flags(process, ProcessImageLoadPolicy)?;
    if flags & REQUIRED_IMAGE_FLAGS != REQUIRED_IMAGE_FLAGS {
        return Err(io::Error::other(
            "Windows did not apply the Servo image load policy",
        ));
    }
    let flags = mitigation_flags(process, ProcessExtensionPointDisablePolicy)?;
    if flags & DISABLE_EXTENSION_POINTS == 0 {
        return Err(io::Error::other(
            "Windows did not disable legacy extension points for Servo",
        ));
    }
    let flags = mitigation_flags(process, ProcessChildProcessPolicy)?;
    if !child_creation_restricted(flags) {
        return Err(io::Error::other(
            "Windows did not apply the Servo child process restriction",
        ));
    }
    let mut member = 0;
    // SAFETY: both handles are live and member is a writable Win32 BOOL.
    if unsafe { IsProcessInJob(process, job, &mut member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if member == 0 {
        return Err(io::Error::other("Servo is not in Astra's private job"));
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: the live job handle and mutable structure match the query class.
    if unsafe {
        QueryInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of_val(&limits) as u32,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let limits = limits.BasicLimitInformation;
    if !job_restricted(limits.LimitFlags, limits.ActiveProcessLimit) {
        return Err(io::Error::other(
            "Windows did not apply the Servo job limits",
        ));
    }
    Ok(())
}

fn job_restricted(flags: u32, active_process_limit: u32) -> bool {
    flags & (JOB_LIMITS | JOB_BREAKAWAY) == JOB_LIMITS && active_process_limit == 1
}

fn child_creation_restricted(flags: u32) -> bool {
    flags & (NO_CHILD_PROCESS_CREATION | ALLOW_SECURE_PROCESS_CREATION) == NO_CHILD_PROCESS_CREATION
}

fn mitigation_flags(process: HANDLE, policy: PROCESS_MITIGATION_POLICY) -> io::Result<u32> {
    let mut flags = 0_u32;
    // SAFETY: the newly created process is still suspended. The SDK image,
    // extension-point and child-process policies each use one DWORD of flags.
    if unsafe {
        GetProcessMitigationPolicy(process, policy, (&raw mut flags).cast(), size_of::<u32>())
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

struct Attributes<'a> {
    storage: Vec<u128>,
    _job_list: &'a [HANDLE; 1],
}

impl<'a> Attributes<'a> {
    fn new(
        job_list: &'a [HANDLE; 1],
        capabilities: Option<&'a SECURITY_CAPABILITIES>,
        inherit_pipe: bool,
    ) -> io::Result<Self> {
        let count = 3 + u32::from(capabilities.is_some()) + u32::from(inherit_pipe);
        let mut bytes = 0;
        // SAFETY: a null list asks Windows for required storage only.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        // Heap storage has stable addresses and at least Win32 heap alignment.
        let mut storage = vec![0_u128; bytes.div_ceil(size_of::<u128>())];
        // SAFETY: Windows gave the required length for this attribute count.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attrs = Self {
            storage,
            _job_list: job_list,
        };
        attrs.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &MITIGATION_POLICY)?;
        attrs.set(
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
            &CHILD_PROCESS_POLICY,
        )?;
        attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, job_list)?;
        if let Some(capabilities) = capabilities {
            attrs.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, capabilities)?;
        }
        Ok(attrs)
    }

    fn set<T>(&mut self, attribute: u32, value: &'a T) -> io::Result<()> {
        // SAFETY: the initialized list has space for the attribute and the
        // borrowed value remains live while Windows uses the list.
        if unsafe {
            UpdateProcThreadAttribute(
                self.as_mut_ptr(),
                0,
                attribute as usize,
                from_ref(value).cast(),
                size_of::<T>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: this is an initialized list and its backing storage is live.
        unsafe { DeleteProcThreadAttributeList(self.storage.as_mut_ptr().cast()) };
    }
}

pub(super) fn noninteractive_trial() -> bool {
    current_desktop().is_ok_and(|name| {
        String::from_utf16_lossy(&name)
            .to_ascii_lowercase()
            .starts_with("service-")
            && String::from_utf16_lossy(&name).contains("\\AstraBench")
    })
}

fn current_desktop() -> io::Result<Vec<u16>> {
    // SAFETY: both functions return borrowed handles to this launch context.
    let station = unsafe { GetProcessWindowStation() };
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    let mut name = object_name(station)?;
    name.push(u16::from(b'\\'));
    name.extend(object_name(desktop)?);
    name.push(0);
    Ok(name)
}

fn object_name(object: HANDLE) -> io::Result<Vec<u16>> {
    if object.is_null() {
        return Err(io::Error::other("Missing Servo desktop or window station"));
    }
    let mut name = [0_u16; 256];
    // SAFETY: the borrowed handle is live and the API receives the buffer size in bytes.
    if unsafe {
        GetUserObjectInformationW(
            object,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let length = name
        .iter()
        .position(|&unit| unit == 0)
        .filter(|&count| count != 0)
        .ok_or_else(|| io::Error::other("Invalid Servo desktop or window station name"))?;
    Ok(name[..length].to_vec())
}

fn wide_z(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut chars: Vec<_> = value.encode_wide().collect();
    if chars.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in Servo launch input",
        ));
    }
    chars.push(0);
    Ok(chars)
}

fn command_line(command: &Command) -> io::Result<Vec<u16>> {
    // Windows executable names cannot contain quotes. argv[0] is parsed
    // separately by the Windows command-line reader.
    let mut line = OsString::from("\"");
    line.push(command.get_program());
    line.push("\"");
    for argument in command.get_args() {
        line.push(" ");
        line.push(crate::platform::quote_windows_argument(argument));
    }
    wide_z(&line)
}

fn environment_block(command: &Command) -> io::Result<Vec<u16>> {
    let mut entries: Vec<_> = command
        .get_envs()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect();
    // The supplied keys are fixed ASCII names. Windows expects case-insensitive sorting.
    entries.sort_unstable_by_key(|(key, _)| key.to_string_lossy().to_ascii_uppercase());
    let mut environment = Vec::new();
    for (key, value) in entries {
        let mut entry = key.to_owned();
        entry.push("=");
        entry.push(value);
        environment.extend(wide_z(&entry)?);
    }
    if environment.is_empty() {
        environment.push(0);
    }
    environment.push(0);
    Ok(environment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_attestation_requires_one_process_without_breakaway() {
        assert!(job_restricted(JOB_LIMITS, 1));
        assert!(!job_restricted(JOB_LIMITS, 0));
        assert!(!job_restricted(JOB_LIMITS, 2));
        assert!(!job_restricted(JOB_OBJECT_LIMIT_ACTIVE_PROCESS, 1));
        assert!(!job_restricted(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 1));
        assert!(!job_restricted(
            JOB_LIMITS | JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            1
        ));
        assert!(!job_restricted(
            JOB_LIMITS | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
            1,
        ));
    }

    #[test]
    fn child_process_attestation_requires_enforcement_without_secure_exception() {
        const AUDIT: u32 = 0b010;
        assert!(!child_creation_restricted(0));
        assert!(!child_creation_restricted(AUDIT));
        assert!(!child_creation_restricted(ALLOW_SECURE_PROCESS_CREATION));
        assert!(!child_creation_restricted(
            NO_CHILD_PROCESS_CREATION | ALLOW_SECURE_PROCESS_CREATION
        ));
        assert!(child_creation_restricted(NO_CHILD_PROCESS_CREATION));
        assert!(child_creation_restricted(NO_CHILD_PROCESS_CREATION | AUDIT));
    }

    #[test]
    fn command_line_matches_windows_argument_rules() {
        let mut command = Command::new(r"C:\Astra Browser\webrust2-mse.exe");
        command.args([
            "--lightweight",
            r##"https://example.com/q?hello="x"#"##,
            r#"A B\"#,
        ]);
        let escaped = command_line(&command).unwrap();
        assert_eq!(
            String::from_utf16(&escaped[..escaped.len() - 1]).unwrap(),
            r##""C:\Astra Browser\webrust2-mse.exe" "--lightweight" "https://example.com/q?hello=\"x\"#" "A B\\""##
        );
        command.arg("abc\0def");
        assert!(command_line(&command).is_err());
    }

    #[test]
    fn environment_contains_only_explicit_sorted_entries() {
        let mut command = Command::new("webrust2-mse.exe");
        command
            .env_clear()
            .env("WINDIR", "value")
            .env("Path", r"C:\Windows\System32");
        let expected = "Path=C:\\Windows\\System32\0WINDIR=value\0\0";
        assert_eq!(
            environment_block(&command).unwrap(),
            expected.encode_utf16().collect::<Vec<_>>()
        );
    }
}
