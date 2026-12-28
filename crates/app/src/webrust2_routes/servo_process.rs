//! Start the pinned Servo executable and attest its launch policies while suspended.
use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    process::{Command, ExitStatus},
    ptr::{from_ref, null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
    System::StationsAndDesktops::{
        GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    },
    System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentThreadId, GetExitCodeProcess,
        GetProcessMitigationPolicy, InitializeProcThreadAttributeList, ProcessChildProcessPolicy,
        ProcessImageLoadPolicy, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROCESS_MITIGATION_POLICY, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
        PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, STARTUPINFOEXW,
    },
};

// PROCESS_CREATION_MITIGATION_POLICY_IMAGE_LOAD_*_ALWAYS_ON (winnt.h).
// These options do not prohibit local drivers, JIT or Win32 UI calls.
static IMAGE_POLICY: u64 = (1 << 52) | (1 << 56) | (1 << 60);
// PROCESS_MITIGATION_IMAGE_LOAD_POLICY uses different bit positions on query.
const REQUIRED_IMAGE_FLAGS: u32 = 0b111;
// PROCESS_CREATION_CHILD_PROCESS_RESTRICTED (winnt.h).
static CHILD_PROCESS_POLICY: u32 = 1;
// PROCESS_MITIGATION_CHILD_PROCESS_POLICY query flags (winnt.h).
const NO_CHILD_PROCESS_CREATION: u32 = 0b001;
const ALLOW_SECURE_PROCESS_CREATION: u32 = 0b100;

pub(super) struct Process {
    handle: OwnedHandle,
    pid: u32,
}

impl Process {
    /// The command must have been prepared by runtime::configure_command. The
    /// only environment supplied to Windows is the command's explicit entries.
    pub(super) fn spawn(command: &Command) -> io::Result<Self> {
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
        let mut attrs = Attributes::new()?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        startup.lpAttributeList = attrs.as_mut_ptr();
        let mut result = PROCESS_INFORMATION::default();
        // SAFETY: the Win32 inputs are initialized and remain in scope, including
        // the mutable command line and the double-NUL-terminated environment.
        // An explicit image and desktop avoid search and handle inheritance.
        unsafe {
            if CreateProcessW(
                program.as_ptr(),
                args.as_mut_ptr(),
                null(),
                null(),
                0,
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
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        // SAFETY: successful creation returned unique owned kernel handles.
        let process = unsafe { OwnedHandle::from_raw_handle(result.hProcess) };
        let thread = unsafe { OwnedHandle::from_raw_handle(result.hThread) };
        let handle = process.as_raw_handle();
        let started = attest_image_policy(handle).and_then(|()| {
            let flags = mitigation_flags(handle, ProcessChildProcessPolicy)?;
            if !child_creation_restricted(flags) {
                return Err(io::Error::other(
                    "Windows did not apply the Servo child process restriction",
                ));
            }
            // SAFETY: this handle owns the suspended primary thread.
            match unsafe { ResumeThread(thread.as_raw_handle()) } {
                1 => Ok(()),
                u32::MAX => Err(io::Error::last_os_error()),
                _ => Err(io::Error::other("Unexpected Servo thread suspend count")),
            }
        });
        if let Err(error) = started {
            // SAFETY: the new process handle includes terminate access. There is
            // no alternate launch with weaker settings if verification fails.
            unsafe { TerminateProcess(handle, 1) };
            return Err(error);
        }
        Ok(Self {
            handle: process,
            pid: result.dwProcessId,
        })
    }

    pub(super) fn lease(&self) -> Option<crate::metrics::players::Lease> {
        crate::metrics::players::Lease::new(self.pid, self.handle.as_raw_handle())
    }

    pub(super) fn wait(&self) -> io::Result<ExitStatus> {
        let handle = self.handle.as_raw_handle();
        let mut status = 0;
        // SAFETY: the owned handle stays open throughout the wait and query.
        unsafe {
            match WaitForSingleObject(handle, INFINITE) {
                WAIT_OBJECT_0 => (),
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                _ => return Err(io::Error::other("Unexpected Servo process wait result")),
            }
            if GetExitCodeProcess(handle, &mut status) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(ExitStatus::from_raw(status))
    }
}

fn attest_image_policy(process: HANDLE) -> io::Result<()> {
    let flags = mitigation_flags(process, ProcessImageLoadPolicy)?;
    if flags & REQUIRED_IMAGE_FLAGS != REQUIRED_IMAGE_FLAGS {
        return Err(io::Error::other(
            "Windows did not apply the Servo image load policy",
        ));
    }
    Ok(())
}

fn child_creation_restricted(flags: u32) -> bool {
    flags & (NO_CHILD_PROCESS_CREATION | ALLOW_SECURE_PROCESS_CREATION) == NO_CHILD_PROCESS_CREATION
}

fn mitigation_flags(process: HANDLE, policy: PROCESS_MITIGATION_POLICY) -> io::Result<u32> {
    let mut flags = 0_u32;
    // SAFETY: the newly created process is still suspended. The SDK image
    // and child-process policies each use one DWORD of flags.
    if unsafe {
        GetProcessMitigationPolicy(process, policy, (&raw mut flags).cast(), size_of::<u32>())
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

struct Attributes(Vec<u128>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let count = 2;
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
        let mut attrs = Self(storage);
        attrs.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &IMAGE_POLICY)?;
        attrs.set(
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
            &CHILD_PROCESS_POLICY,
        )?;
        Ok(attrs)
    }

    fn set<T>(&mut self, attribute: u32, value: &'static T) -> io::Result<()> {
        // SAFETY: the initialized list has space for the attribute and the
        // static value remains live while Windows uses the list.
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
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: this is an initialized list and its backing storage is live.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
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
        line.push(quote_argument(argument));
    }
    wide_z(&line)
}

fn quote_argument(argument: &OsStr) -> OsString {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    let mut result = vec![QUOTE];
    let mut slashes = 0;
    for unit in argument.encode_wide() {
        if unit == SLASH {
            slashes += 1;
            continue;
        }
        // Escape embedded quotes and the backslashes bordering them.
        let repeats = if unit == QUOTE {
            slashes * 2 + 1
        } else {
            slashes
        };
        result.extend(std::iter::repeat_n(SLASH, repeats));
        result.push(unit);
        slashes = 0;
    }
    result.extend(std::iter::repeat_n(SLASH, slashes * 2));
    result.push(QUOTE);
    OsString::from_wide(&result)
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
