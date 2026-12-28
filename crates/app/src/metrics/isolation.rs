//! Read token properties and Windows mitigation flags for selected WebView2 processes.
//! Never ask for an identity, privileges, or access to modify the token.
use super::{processes, Process};
use std::{
    fmt::Write,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{addr_of_mut, null_mut},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use windows_sys::Win32::{
    Foundation::{CompareObjectHandles, HANDLE, WAIT_TIMEOUT},
    Security::{
        GetTokenInformation, TokenElevation, TokenHasRestrictions, TokenIntegrityLevel,
        TokenIsAppContainer, TokenIsLessPrivilegedAppContainer, TokenIsRestricted,
        TokenMandatoryPolicy, TokenUIAccess, SECURITY_MANDATORY_LABEL_AUTHORITY, SID,
        TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_MANDATORY_POLICY_NO_WRITE_UP,
        TOKEN_QUERY,
    },
    System::{
        JobObjects::IsProcessInJob,
        SystemServices::{
            SECURITY_MANDATORY_HIGH_RID, SECURITY_MANDATORY_LOW_RID, SECURITY_MANDATORY_MEDIUM_RID,
            SECURITY_MANDATORY_PROTECTED_PROCESS_RID, SECURITY_MANDATORY_SYSTEM_RID,
            SECURITY_MANDATORY_UNTRUSTED_RID, SID_REVISION,
        },
        Threading::{
            GetProcessId, GetProcessMitigationPolicy, OpenProcess, OpenProcessToken,
            ProcessChildProcessPolicy, ProcessControlFlowGuardPolicy, ProcessDynamicCodePolicy,
            ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy, ProcessSignaturePolicy,
            ProcessSystemCallDisablePolicy, WaitForSingleObject, PROCESS_MITIGATION_POLICY,
            PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    BrowserBroker,
    Renderer,
    Gpu,
    Utility,
}

impl Role {
    pub(super) fn from_label(label: &str) -> Option<Self> {
        match label {
            "Browser" => Some(Self::BrowserBroker),
            "Renderer" | "Extension renderer" => Some(Self::Renderer),
            "GPU" => Some(Self::Gpu),
            "Utility" | "Network service" => Some(Self::Utility),
            _ => None,
        }
    }

    fn runtime_label(self) -> &'static str {
        match self {
            Self::BrowserBroker => "Browser",
            Self::Renderer => "Renderer",
            Self::Gpu => "GPU",
            Self::Utility => "Utility",
        }
    }

    pub(super) fn unavailable(self) -> &'static str {
        match self {
            Self::BrowserBroker => "Browser isolation observations unavailable.",
            Self::Renderer => "Renderer token information unavailable.",
            Self::Gpu => "GPU isolation observations unavailable.",
            Self::Utility => "Utility isolation observations unavailable.",
        }
    }
}

pub(super) fn inspect(
    env: Option<&ICoreWebView2Environment>,
    pid: u32,
    started_at: u64,
    role: Role,
) -> Option<String> {
    // A display subtype does not establish identity or ownership. Require a
    // matching base role in the current WebView2 environment before opening it.
    if processes(env).get(&pid)?.description.0 != role.runtime_label() {
        return None;
    }
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return None;
    }
    let process = Process(handle);
    if process.times()?.start != started_at {
        return None;
    }
    let detail = observation(&process, role)?;
    // A zero-time wait distinguishes termination from a live process even if
    // its actual exit code is STILL_ACTIVE. Treat wait failure as unavailable.
    (unsafe { WaitForSingleObject(process.0, 0) } == WAIT_TIMEOUT).then_some(detail)
}

fn observation(process: &Process, role: Role) -> Option<String> {
    let name = role.runtime_label();
    let token = token_observation(process, role);
    let query = mitigation_process(process);
    let job = job_membership(query.as_ref().unwrap_or(process));
    let flags = |policy| mitigation_flags(query.as_ref()?, policy);
    let calls = flags(ProcessSystemCallDisablePolicy);
    let child_policy = flags(ProcessChildProcessPolicy);
    let control_flow = flags(ProcessControlFlowGuardPolicy);
    let extension_points = flags(ProcessExtensionPointDisablePolicy);
    let win32k = restriction(calls, 1, 2);
    let children = match child_policy {
        Some(bits) if bits & 0b101 == 0b101 => "on (secure processes exempt)",
        value => restriction(value, 1, 2),
    };
    let cfg = enabled(control_flow);
    let extensions = enabled(extension_points);
    // PROCESS_MITIGATION_IMAGE_LOAD_POLICY places the audit bits three
    // positions above their corresponding blocking bits.
    let images = flags(ProcessImageLoadPolicy);
    let remote = restriction(images, 1, 1 << 3);
    let low = restriction(images, 1 << 1, 1 << 4);
    let system32 = enabled(images.map(|bits| bits >> 2));
    let signature = flags(ProcessSignaturePolicy);
    let dynamic_code = flags(ProcessDynamicCodePolicy);
    if token.is_none()
        && job.is_none()
        && [
            calls,
            child_policy,
            control_flow,
            extension_points,
            images,
            signature,
            dynamic_code,
        ]
        .iter()
        .all(Option::is_none)
    {
        return None;
    }
    let (mut detail, token_check) =
        token.unwrap_or_else(|| (format!("{name} token unavailable"), None));
    // These policies can vary with runtime configuration, including JIT use.
    // Report them as observations outside the isolation checklist.
    let (microsoft, store, approved_signers) = binary_signing(signature);
    let dynamic_code = dynamic_code_blocking(dynamic_code);
    let (heading, summary) = if role == Role::Renderer {
        let check = match all_observed([
            token_check,
            job,
            mitigation_check(calls, child_policy, control_flow, extension_points, images),
        ]) {
            Some(true) => "observed token, job and mitigation checks met",
            Some(false) => "review required for one or more observed settings",
            None => "incomplete because required observations were unavailable",
        };
        ("Renderer isolation check", check)
    } else if role == Role::BrowserBroker {
        (
            "Browser broker observations",
            "WebView2 uses this process to manage renderer and service processes",
        )
    } else {
        // GPU and utility policies depend on the runtime and service subtype.
        (
            "Process isolation observations",
            "WebView2 selects policies by process role",
        )
    };
    let job = match job {
        Some(true) => "yes (limits unknown)",
        Some(false) if role == Role::Renderer => "no (review renderer isolation)",
        Some(false) => "no",
        None => "unavailable",
    };
    write!(
        detail,
        "\r\nWindows job membership {job}\r\n\
         Win32k lockdown {win32k} · Child process restriction {children}\r\n\
         Control Flow Guard {cfg} · Legacy extension point blocking {extensions}\r\n\
         Executable image blocking · Remote {remote} · Low integrity {low}\r\n\
         Prefer System32 for DLL loading {system32}\r\n\
         Binary signature policy · Microsoft-only {microsoft} · Store-only {store}\r\n\
         Microsoft, Store or WHQL signatures only {approved_signers}\r\n\
         Dynamic-code blocking {dynamic_code}\r\n\
         {heading} · {summary}\r\n\
         These observations alone cannot confirm sandbox enforcement."
    )
    .ok()?;
    Some(detail)
}

// A confirmed exception remains visible even when another check failed
// to return data. Unknowns never produce a positive result.
fn all_observed<const N: usize>(checks: [Option<bool>; N]) -> Option<bool> {
    if checks.contains(&Some(false)) {
        Some(false)
    } else if N == 0 || checks.contains(&None) {
        None
    } else {
        Some(true)
    }
}

fn mitigation_check(
    calls: Option<u32>,
    children: Option<u32>,
    control_flow: Option<u32>,
    extensions: Option<u32>,
    images: Option<u32>,
) -> Option<bool> {
    // Audit bits do not block operations. Flag secure-child exemptions
    // for review even when ordinary child creation is blocked.
    all_observed([
        calls.map(|bits| bits & 1 != 0),
        children.map(|bits| bits & 0b101 == 1),
        control_flow.map(|bits| bits & 1 != 0),
        extensions.map(|bits| bits & 1 != 0),
        images.map(|bits| bits & 0b111 == 0b111),
    ])
}

fn token_boundary(container: Option<u32>, restricted: Option<u32>) -> Option<bool> {
    match (container, restricted) {
        (Some(1..), _) | (_, Some(1..)) => Some(true),
        (Some(0), Some(0)) => Some(false),
        _ => None,
    }
}

// A null job asks about membership in any job. The launcher may have assigned
// its own job, so a positive result does not identify a WebView2 sandbox job.
fn job_membership(process: &Process) -> Option<bool> {
    let mut member = 0;
    let ok = unsafe { IsProcessInJob(process.0, null_mut(), &mut member) };
    (ok != 0).then_some(member != 0)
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

// Each queried policy structure is a single DWORD Flags union.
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

fn restriction(flags: Option<u32>, block: u32, audit: u32) -> &'static str {
    match flags {
        Some(bits) if bits & block != 0 => "on",
        Some(bits) if bits & audit != 0 => "audit only",
        Some(_) => "off",
        None => "unavailable",
    }
}

fn binary_signing(flags: Option<u32>) -> (&'static str, &'static str, &'static str) {
    // PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY has separate Microsoft and
    // Store audit bits. MitigationOptIn covers Microsoft, Store and WHQL.
    (
        restriction(flags, 1, 1 << 3),
        restriction(flags, 1 << 1, 1 << 4),
        enabled(flags.map(|bits| bits >> 2)),
    )
}

fn dynamic_code_blocking(flags: Option<u32>) -> &'static str {
    // PROCESS_MITIGATION_DYNAMIC_CODE_POLICY applies the exceptions below
    // only when ProhibitDynamicCode is enforced.
    const PROHIBIT: u32 = 1;
    const THREAD_OPT_OUT: u32 = 1 << 1;
    const REMOTE_DOWNGRADE: u32 = 1 << 2;
    const AUDIT: u32 = 1 << 3;
    match flags {
        Some(bits) if bits & PROHIBIT != 0 => {
            match (bits & THREAD_OPT_OUT != 0, bits & REMOTE_DOWNGRADE != 0) {
                (false, false) => "on",
                (true, false) => "on (thread opt-out allowed)",
                (false, true) => "on (remote downgrade allowed)",
                (true, true) => "on (thread opt-out and remote downgrade allowed)",
            }
        }
        _ => restriction(flags, PROHIBIT, AUDIT),
    }
}

fn token_observation(process: &Process, role: Role) -> Option<(String, Option<bool>)> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut raw) } == 0 || raw.is_null() {
        return None;
    }
    // OpenProcessToken returns a new handle owned by this call.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let rid = integrity_rid(token.as_raw_handle());
    let level = rid.map(integrity_level).unwrap_or("unavailable");
    let read = |class| token_dword(token.as_raw_handle(), class);
    let container = read(TokenIsAppContainer);
    let container_label = match container {
        Some(1..) => match read(TokenIsLessPrivilegedAppContainer) {
            Some(1..) => "yes (less privileged)",
            Some(0) => "yes (standard)",
            None => "yes (type unavailable)",
        },
        value => yes_no(value),
    };
    // TokenHasRestrictions records filtering history, not current sandbox status.
    let filtered = read(TokenHasRestrictions);
    let restricted = read(TokenIsRestricted);
    let elevated = read(TokenElevation);
    let ui_access = read(TokenUIAccess);
    let no_write_up =
        read(TokenMandatoryPolicy).map(|bits| bits & TOKEN_MANDATORY_POLICY_NO_WRITE_UP);
    if rid.is_none()
        && [
            container,
            filtered,
            restricted,
            elevated,
            ui_access,
            no_write_up,
        ]
        .iter()
        .all(Option::is_none)
    {
        return None;
    }
    let name = role.runtime_label();
    let mut detail = String::with_capacity(512);
    write!(
        detail,
        "{name} token · integrity {level} · AppContainer {container_label}\r\n\
         Filtered {} · Restricted token {} · \
         Elevated {} · UIAccess {} · No-write-up {}",
        yes_no(filtered),
        yes_no(restricted),
        yes_no(elevated),
        yes_no(ui_access),
        enabled(no_write_up),
    )
    .ok()?;
    if role != Role::Renderer {
        return Some((detail, None));
    }
    // A renderer can have multiple concerns at once, including medium
    // integrity without UAC elevation.
    let mut separator = "\r\nReview renderer isolation · ";
    for (observed, concern) in [
        (
            rid.is_some_and(|v| v >= SECURITY_MANDATORY_MEDIUM_RID),
            "medium or higher integrity",
        ),
        (elevated.is_some_and(|v| v != 0), "elevated token"),
        (ui_access.is_some_and(|v| v != 0), "UIAccess enabled"),
        (no_write_up == Some(0), "no-write-up disabled"),
        (
            container == Some(0) && restricted == Some(0),
            "neither AppContainer nor restricted token",
        ),
    ] {
        if observed {
            detail.push_str(separator);
            detail.push_str(concern);
            separator = " · ";
        }
    }
    let check = all_observed([
        rid.map(|level| level < SECURITY_MANDATORY_MEDIUM_RID),
        token_boundary(container, restricted),
        elevated.map(|flag| flag == 0),
        ui_access.map(|flag| flag == 0),
        no_write_up.map(|flag| flag != 0),
    ]);
    Some((detail, check))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_webview_roles_request_isolation_inspection() {
        for (label, runtime_role) in [
            ("Browser", "Browser"),
            ("Renderer", "Renderer"),
            ("Extension renderer", "Renderer"),
            ("GPU", "GPU"),
            ("Utility", "Utility"),
            ("Network service", "Utility"),
        ] {
            assert_eq!(
                Role::from_label(label).unwrap().runtime_label(),
                runtime_role
            );
        }
        for role in [
            "Browser UI",
            "Plugin broker",
            "Sandbox helper",
            "WebView2",
            "Plugin",
        ] {
            assert_eq!(Role::from_label(role), None);
        }
    }

    #[test]
    fn unsupported_runtime_or_wrong_runtime_kind_cannot_expose_isolation_details() {
        for role in [
            Role::BrowserBroker,
            Role::Renderer,
            Role::Gpu,
            Role::Utility,
        ] {
            let row = super::super::Row {
                pid: std::process::id(),
                started_at: Some(1),
                role: role.runtime_label().into(),
                detail: "Selected process".into(),
                ..Default::default()
            };
            assert_eq!(
                row.inspection_detail(None),
                format!("Selected process\r\n\r\n{}", role.unavailable())
            );
        }
    }

    #[test]
    fn incomplete_inspection_never_passes_or_hides_observed_gaps() {
        assert_eq!(all_observed([Some(true), None]), None);
        assert_eq!(all_observed([None, Some(false)]), Some(false));
        assert_eq!(all_observed([Some(true); 3]), Some(true));
        assert_eq!(token_boundary(Some(0), None), None);
        assert_eq!(token_boundary(Some(0), Some(0)), Some(false));
        assert_eq!(token_boundary(None, Some(1)), Some(true));
        assert_eq!(token_boundary(Some(1), None), Some(true));
    }

    #[test]
    fn audit_only_and_child_exceptions_require_review() {
        let check = |calls, children, images| {
            mitigation_check(calls, Some(children), Some(1), Some(1), Some(images))
        };
        assert_eq!(check(Some(1), 1, 7), Some(true));
        assert_eq!(check(Some(2), 1, 7), Some(false));
        assert_eq!(check(Some(1), 2, 7), Some(false));
        assert_eq!(check(Some(1), 5, 7), Some(false));
        assert_eq!(check(Some(1), 1, 0b11100), Some(false));
        assert_eq!(check(None, 1, 7), None);
    }

    #[test]
    fn binary_signing_distinguishes_enforcement_and_audit_by_signer() {
        assert_eq!(
            binary_signing(None),
            ("unavailable", "unavailable", "unavailable")
        );
        assert_eq!(binary_signing(Some(0)), ("off", "off", "off"));
        assert_eq!(
            binary_signing(Some(0b1_1000)),
            ("audit only", "audit only", "off")
        );
        assert_eq!(binary_signing(Some(0b1_1001)), ("on", "audit only", "off"));
        assert_eq!(binary_signing(Some(0b0_0010)), ("off", "on", "off"));
        assert_eq!(binary_signing(Some(0b0_0100)), ("off", "off", "on"));
    }

    #[test]
    fn dynamic_code_status_distinguishes_audit_and_enforcement_exceptions() {
        assert_eq!(dynamic_code_blocking(None), "unavailable");
        assert_eq!(dynamic_code_blocking(Some(0)), "off");
        assert_eq!(dynamic_code_blocking(Some(0b1110)), "audit only");
        assert_eq!(dynamic_code_blocking(Some(0b1001)), "on");
        assert_eq!(
            dynamic_code_blocking(Some(0b0011)),
            "on (thread opt-out allowed)"
        );
        assert_eq!(
            dynamic_code_blocking(Some(0b0101)),
            "on (remote downgrade allowed)"
        );
        assert_eq!(
            dynamic_code_blocking(Some(0b0111)),
            "on (thread opt-out and remote downgrade allowed)"
        );
    }
}
