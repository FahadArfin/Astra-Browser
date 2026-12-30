use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::{Child, Command},
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

/// Keep the returned job handle alive for the duration of the child process.
/// Windows terminates the job even if Astra exits before its worker can clean up.
pub(super) fn spawn(mut command: Command) -> io::Result<(Child, OwnedHandle)> {
    // SAFETY: Null attributes and name create a private, non-inheritable job.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Successful creation transfers ownership of the handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The size and pointer match the job information class.
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut child = command.spawn()?;
    // SAFETY: The child and job handles stay live throughout the call.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let error = io::Error::last_os_error();
        if child.kill().is_ok() {
            let _ = child.wait();
        }
        return Err(error);
    }
    Ok((child, job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::windows::process::CommandExt, path::PathBuf, process::Stdio};
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{WaitForSingleObject, CREATE_NO_WINDOW},
    };

    #[test]
    fn dropping_job_ends_child_with_stdin_open() {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let mut command = Command::new(system.join("System32").join("cmd.exe"));
        command
            .args(["/d", "/c", "set /p input="])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (mut child, job) = spawn(command).unwrap();
        // SAFETY: The child owns a live process handle.
        let running = unsafe { WaitForSingleObject(child.as_raw_handle(), 0) };
        drop(job);
        // SAFETY: The child still owns the handle. Waiting on it keeps stdin open.
        let exited = unsafe { WaitForSingleObject(child.as_raw_handle(), 5_000) };
        if exited != WAIT_OBJECT_0 {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert_eq!(running, WAIT_TIMEOUT);
        assert_eq!(exited, WAIT_OBJECT_0);
    }
}
