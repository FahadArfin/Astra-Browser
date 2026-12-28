//! Read token properties and Windows mitigation flags for the selected renderer.
//! Never ask for an identity, privileges, or access to modify the token.
use super::Process;
use std::{
    fmt::Write,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{addr_of_mut, null_mut},
};
use windows_sys::Win32::{
    Foundation::{CompareObjectHandles, HANDLE},
    Security::{
        GetTokenInformation, TokenElevation, TokenHasRestrictions, TokenIntegrityLevel,
        TokenIsAppContainer, TokenMandatoryPolicy, TokenUIAccess,
        SECURITY_MANDATORY_LABEL_AUTHORITY, SID, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL,
        TOKEN_MANDATORY_POLICY_NO_WRITE_UP, TOKEN_QUERY,
    },
    System::{
        SystemServices::{
            SECURITY_MANDATORY_HIGH_RID, SECURITY_MANDATORY_LOW_RID, SECURITY_MANDATORY_MEDIUM_RID,
            SECURITY_MANDATORY_PROTECTED_PROCESS_RID, SECURITY_MANDATORY_SYSTEM_RID,
            SECURITY_MANDATORY_UNTRUSTED_RID, SID_REVISION,
        },
        Threading::{
            GetProcessId, GetProcessMitigationPolicy, OpenProcess, OpenProcessToken,
            ProcessChildProcessPolicy, ProcessControlFlowGuardPolicy,
            ProcessExtensionPointDisablePolicy, ProcessSystemCallDisablePolicy,
            PROCESS_MITIGATION_POLICY, PROCESS_QUERY_INFORMATION,
        },
    },
};

pub(super) fn observation(process: &Process) -> Option<String> {
    let token = renderer_token(process);
    let query = mitigation_process(process);
    if token.is_none() && query.is_none() {
        return None;
    }
    let mut detail = token.unwrap_or_else(|| "Renderer token unavailable".to_owned());
    let flags = |policy| mitigation_flags(query.as_ref()?, policy);
    let win32k = restriction(flags(ProcessSystemCallDisablePolicy));
    let children = match flags(ProcessChildProcessPolicy) {
        Some(bits) if bits & 0b101 == 0b101 => "on (secure processes exempt)",
        value => restriction(value),
    };
    let cfg = enabled(flags(ProcessControlFlowGuardPolicy));
    let extensions = enabled(flags(ProcessExtensionPointDisablePolicy));
    write!(
        detail,
        "\r\nWin32k lockdown {win32k} · Child process restriction {children}\r\n\
         Control Flow Guard {cfg} · Legacy extension point blocking {extensions}\r\n\
         These observations alone cannot confirm sandbox enforcement."
    )
    .ok()?;
    Some(detail)
}

// The normal sampler uses limited query access. Request full query access
// only for this inspection and compare kernel objects before reading policy.
fn mitigation_process(process: &Process) -> Option<Process> {
    let pid = unsafe { GetProcessId(process.0) };
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let query = Process(handle);
    (unsafe { CompareObjectHandles(process.0, query.0) } != 0).then_some(query)
}

// Each of the four queried policy structures is a single DWORD Flags union.
fn mitigation_flags(process: &Process, policy: PROCESS_MITIGATION_POLICY) -> Option<u32> {
    let mut bits = 0u32;
    let ok = unsafe {
        GetProcessMitigationPolicy(
            process.0,
            policy,
            addr_of_mut!(bits).cast(),
            size_of::<u32>(),
        )
    };
    (ok != 0).then_some(bits)
}

fn enabled(flags: Option<u32>) -> &'static str {
    match flags {
        Some(bits) if bits & 1 != 0 => "on",
        Some(_) => "off",
        None => "unavailable",
    }
}

// Win32k and child process policies distinguish audit-only from enforcement.
fn restriction(flags: Option<u32>) -> &'static str {
    match flags {
        Some(bits) if bits & 0b11 == 0b10 => "audit only",
        value => enabled(value),
    }
}

fn renderer_token(process: &Process) -> Option<String> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut raw) } == 0 || raw.is_null() {
        return None;
    }
    // OpenProcessToken returns a new handle owned by this call.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let rid = integrity_rid(token.as_raw_handle());
    let level = rid.map(integrity_level).unwrap_or("unavailable");
    let read = |class| token_dword(token.as_raw_handle(), class);
    let container = yes_no(read(TokenIsAppContainer));
    // TokenHasRestrictions records filtering history, not current sandbox status.
    let filtered = yes_no(read(TokenHasRestrictions));
    let elevated = read(TokenElevation);
    let ui_access = read(TokenUIAccess);
    let no_write_up =
        read(TokenMandatoryPolicy).map(|bits| bits & TOKEN_MANDATORY_POLICY_NO_WRITE_UP);
    // Append mitigations to the same buffer. A renderer can have multiple
    // concerns at once, including medium integrity without UAC elevation.
    let mut detail = String::with_capacity(512);
    write!(
        detail,
        "Renderer token · integrity {level} · AppContainer {container} · filtered {filtered}\r\n\
         Elevated {} · UIAccess {} · No-write-up {}",
        yes_no(elevated),
        yes_no(ui_access),
        enabled(no_write_up),
    )
    .ok()?;
    let mut separator = "\r\nReview renderer isolation · ";
    for (observed, concern) in [
        (
            rid.is_some_and(|v| v >= SECURITY_MANDATORY_MEDIUM_RID),
            "medium or higher integrity",
        ),
        (elevated.is_some_and(|v| v != 0), "elevated token"),
        (ui_access.is_some_and(|v| v != 0), "UIAccess enabled"),
        (no_write_up == Some(0), "no-write-up disabled"),
    ] {
        if observed {
            detail.push_str(separator);
            detail.push_str(concern);
            separator = " · ";
        }
    }
    Some(detail)
}

fn yes_no(value: Option<u32>) -> &'static str {
    match value {
        Some(0) => "no",
        Some(_) => "yes",
        None => "unavailable",
    }
}

// Only fixed DWORD results, including the one-field elevation and mandatory
// policy structures. Unsupported queries must not be displayed as a negative.
fn token_dword(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<u32> {
    let mut flag = 0u32;
    let mut bytes = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            class,
            addr_of_mut!(flag).cast(),
            size_of::<u32>() as u32,
            &mut bytes,
        )
    };
    (ok != 0 && bytes as usize == size_of::<u32>()).then_some(flag)
}

// A mandatory label is a TOKEN_MANDATORY_LABEL followed by an S-1-16-RID
// SID. The bindings' SID includes space for exactly one subauthority.
#[repr(C)]
#[derive(Default)]
struct Label {
    header: TOKEN_MANDATORY_LABEL,
    sid: SID,
}

fn integrity_rid(token: HANDLE) -> Option<i32> {
    let mut label = Label::default();
    let mut bytes = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            addr_of_mut!(label).cast(),
            size_of::<Label>() as u32,
            &mut bytes,
        )
    };
    // Read only the inline SID. Never follow an unexpected pointer.
    if ok == 0
        || (bytes as usize) < size_of::<TOKEN_MANDATORY_LABEL>() + size_of::<SID>()
        || label.header.Label.Sid != addr_of_mut!(label.sid).cast()
        || u32::from(label.sid.Revision) != SID_REVISION
        || label.sid.SubAuthorityCount != 1
        || label.sid.IdentifierAuthority.Value != SECURITY_MANDATORY_LABEL_AUTHORITY.Value
    {
        return None;
    }
    i32::try_from(label.sid.SubAuthority[0]).ok()
}

fn integrity_level(rid: i32) -> &'static str {
    match rid {
        SECURITY_MANDATORY_UNTRUSTED_RID..SECURITY_MANDATORY_LOW_RID => "untrusted",
        SECURITY_MANDATORY_LOW_RID..SECURITY_MANDATORY_MEDIUM_RID => "low",
        SECURITY_MANDATORY_MEDIUM_RID..SECURITY_MANDATORY_HIGH_RID => "medium",
        SECURITY_MANDATORY_HIGH_RID..SECURITY_MANDATORY_SYSTEM_RID => "high",
        SECURITY_MANDATORY_SYSTEM_RID..SECURITY_MANDATORY_PROTECTED_PROCESS_RID => "system",
        SECURITY_MANDATORY_PROTECTED_PROCESS_RID => "protected process",
        _ => "other",
    }
}
