//! Harden the native host and screen inherited options before starting the WebView2 broker.
//! Never rewrite the environment or WebView2's managed policies.
mod process_boundary;

use super::{Error, ICoreWebView2, Result, E_ACCESSDENIED};
use std::{env, ffi::OsString, os::windows::ffi::OsStringExt, path::Path};
use windows::core::{Owned, PWSTR};
use windows::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, MAX_PATH, WAIT_TIMEOUT},
    Security::{
        EqualSid, GetTokenInformation, TokenElevation, TokenIntegrityLevel, TokenMandatoryPolicy,
        TokenRestrictedSids, TokenSessionId, TokenUIAccess, TokenUser,
        SECURITY_MANDATORY_LABEL_AUTHORITY, SID, TOKEN_MANDATORY_LABEL,
        TOKEN_MANDATORY_POLICY_NO_WRITE_UP, TOKEN_QUERY,
    },
    System::{
        LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS},
        SystemServices::{SECURITY_MANDATORY_MEDIUM_RID, SE_TOKEN_USER, SID_REVISION},
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, GetProcessMitigationPolicy, OpenProcess,
            OpenProcessToken, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
            QueryFullProcessImageNameW, SetProcessMitigationPolicy, WaitForSingleObject,
            PROCESS_MITIGATION_POLICY, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        },
    },
};

const ARGUMENTS: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
const MEDIA_KEYS: &str = "--enable-features=HardwareMediaKeyHandling";
pub(super) const COMPACT_JS: &str = webrust2_media::COMPACT;

// Check each hidden controller before its first navigation. The runtime may
// restart the browser process between controller creations. Never cache a PID.
pub(super) fn check_broker(core: &ICoreWebView2) -> Result<()> {
    let mut pid = 0;
    // SAFETY: The live controller belongs to this apartment. OpenProcess
    // returns a new owned handle and the zero-time wait never blocks the UI.
    unsafe {
        core.BrowserProcessId(&mut pid)?;
        if pid == 0 || pid == GetCurrentProcessId() {
            return Err(Error::new(
                E_ACCESSDENIED,
                "Expected a separate WebView2 browser process",
            ));
        }
        let process = Owned::new(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )?);
        if !broker_has_expected_image(*process)? {
            return Err(Error::new(
                E_ACCESSDENIED,
                "Unexpected WebView2 browser executable name",
            ));
        }
        if !broker_matches_host(*process)? {
            return Err(Error::new(
                E_ACCESSDENIED,
                "Unexpected WebView2 browser account, session or privileges",
            ));
        }
        // Re-read the controller's PID while still holding the inspected process.
        let mut current_pid = 0;
        core.BrowserProcessId(&mut current_pid)?;
        if current_pid != pid || WaitForSingleObject(*process, 0) != WAIT_TIMEOUT {
            return Err(Error::new(
                E_ACCESSDENIED,
                "WebView2 browser process is unavailable",
            ));
        }
    }
    Ok(())
}

fn broker_has_expected_image(process: HANDLE) -> Result<bool> {
    const MAX_WINDOWS_PATH: usize = 32_768;

    let check = |buffer: &mut [u16]| -> Result<bool> {
        let mut length = buffer.len() as u32;
        // SAFETY: The caller holds the process open for queries. The output
        // buffer has room for the specified number of UTF-16 code units.
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )?;
        }
        let path = OsString::from_wide(buffer.get(..length as usize).ok_or(E_ACCESSDENIED)?);
        Ok(Path::new(&path)
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("msedgewebview2.exe")))
    };

    let mut path = [0; MAX_PATH as usize];
    match check(&mut path) {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
            check(&mut vec![0; MAX_WINDOWS_PATH])
        }
        result => result,
    }
}

#[derive(Clone, Copy)]
struct TokenRights {
    session: u32,
    integrity: u32,
    elevated: bool,
    ui_access: bool,
    restricted: bool,
    no_write_up: bool,
}

impl TokenRights {
    fn permits_broker(self, broker: Self, same_user: bool) -> bool {
        same_user
            && self.session == broker.session
            && broker.integrity <= self.integrity
            && !broker.ui_access
            && (self.elevated || !broker.elevated)
            && (!self.restricted || broker.restricted)
            && (!self.no_write_up || broker.no_write_up)
    }
}

fn broker_matches_host(process: HANDLE) -> Result<bool> {
    // TokenUser returns pointers into these buffers. Keep both in place for
    // EqualSid and discard them immediately. Never log or persist account data.
    let mut host_user = SE_TOKEN_USER::default();
    let mut broker_user = SE_TOKEN_USER::default();
    // SAFETY: GetCurrentProcess supplies a borrowed pseudo-handle. Successful
    // queries fill the TOKEN_USER headers and their variable-length SIDs.
    unsafe {
        let host = token_rights(GetCurrentProcess(), &mut host_user)?;
        let broker = token_rights(process, &mut broker_user)?;
        let same_user = EqualSid(
            host_user.Anonymous1.User.Sid,
            broker_user.Anonymous1.User.Sid,
        );
        Ok(host.permits_broker(broker, same_user.is_ok()))
    }
}

fn token_rights(process: HANDLE, user: &mut SE_TOKEN_USER) -> Result<TokenRights> {
    let mut handle = HANDLE::default();
    // SAFETY: The token is query-only and closed on every return path.
    // SE_TOKEN_USER holds the largest user SID. Each scalar is one DWORD.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut handle)?;
        let token = Owned::new(handle);
        let mut returned = 0;
        GetTokenInformation(
            *token,
            TokenUser,
            Some(std::ptr::from_mut(user).cast()),
            std::mem::size_of::<SE_TOKEN_USER>() as u32,
            &mut returned,
        )?;
        let read = |class| -> Result<u32> {
            let mut value = 0u32;
            let mut bytes = 0;
            GetTokenInformation(
                *token,
                class,
                Some((&raw mut value).cast()),
                std::mem::size_of::<u32>() as u32,
                &mut bytes,
            )?;
            if bytes != std::mem::size_of::<u32>() as u32 {
                return Err(E_ACCESSDENIED.into());
            }
            Ok(value)
        };
        Ok(TokenRights {
            session: read(TokenSessionId)?,
            integrity: token_integrity(*token)?,
            elevated: read(TokenElevation)? != 0,
            ui_access: read(TokenUIAccess)? != 0,
            restricted: token_has_restricting_sids(*token)?,
            no_write_up: read(TokenMandatoryPolicy)? & TOKEN_MANDATORY_POLICY_NO_WRITE_UP.0 != 0,
        })
    }
}

// TokenRestrictedSids returns TOKEN_GROUPS followed by variable-length SID data.
// Only the first DWORD, GroupCount, is needed to detect loss of the restriction.
fn token_has_restricting_sids(token: HANDLE) -> Result<bool> {
    let mut bytes = 0;
    // SAFETY: The caller holds a query-only token. The first call supplies no
    // output buffer. The second receives a pointer-aligned allocation.
    unsafe {
        match GetTokenInformation(token, TokenRestrictedSids, None, 0, &mut bytes) {
            Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
            Err(error) => return Err(error),
            Ok(()) => return Err(E_ACCESSDENIED.into()),
        }
        if (bytes as usize) < std::mem::size_of::<u32>() {
            return Err(E_ACCESSDENIED.into());
        }
        let mut groups = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
        let mut returned = 0;
        GetTokenInformation(
            token,
            TokenRestrictedSids,
            Some(groups.as_mut_ptr().cast()),
            bytes,
            &mut returned,
        )?;
        if !(std::mem::size_of::<u32>()..=bytes as usize).contains(&(returned as usize)) {
            return Err(E_ACCESSDENIED.into());
        }
        Ok(groups.as_ptr().cast::<u32>().read() != 0)
    }
}

// A Windows mandatory label contains one S-1-16-RID SID. Its inline SID
// lets us check the header and value without following an arbitrary pointer.
#[repr(C)]
#[derive(Default)]
struct IntegrityLabel {
    header: TOKEN_MANDATORY_LABEL,
    sid: SID,
}

fn token_integrity(token: HANDLE) -> Result<u32> {
    let mut label = IntegrityLabel::default();
    let capacity = std::mem::size_of_val(&label);
    let mut returned = 0;
    // SAFETY: The caller holds the query-only token. The aligned label has
    // room for the SDK header and its one-subauthority SID.
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some((&raw mut label).cast()),
            capacity as u32,
            &mut returned,
        )?;
    }
    let minimum = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() + std::mem::size_of::<SID>();
    if !(minimum..=capacity).contains(&(returned as usize))
        || !std::ptr::eq(label.header.Label.Sid.0.cast(), &raw const label.sid)
        || u32::from(label.sid.Revision) != SID_REVISION
        || label.sid.SubAuthorityCount != 1
        || label.sid.IdentifierAuthority.Value != SECURITY_MANDATORY_LABEL_AUTHORITY.Value
    {
        return Err(Error::new(
            E_ACCESSDENIED,
            "Could not verify Windows token integrity for WebView2 startup",
        ));
    }
    Ok(label.sid.SubAuthority[0])
}

/// Require a medium-or-lower, unelevated primary token without UIAccess.
pub fn require_unelevated_browser_process() -> Result<()> {
    let mut user = SE_TOKEN_USER::default();
    // SAFETY: GetCurrentProcess supplies a borrowed pseudo-handle.
    let token = token_rights(unsafe { GetCurrentProcess() }, &mut user).map_err(|err| {
        Error::new(
            err.code(),
            format!("Astra could not verify its Windows launch token ({err})"),
        )
    })?;
    if token.elevated || token.ui_access || token.integrity > SECURITY_MANDATORY_MEDIUM_RID as u32 {
        return Err(Error::new(
            E_ACCESSDENIED,
            "Astra requires an unelevated Windows launch. Reopen it without administrator privileges or UIAccess.",
        ));
    }
    Ok(())
}

/// Protect Astra's process and primary-token objects from lower-integrity
/// callers and constrain subsequent native module loading.
pub fn harden_browser_process() -> Result<()> {
    process_boundary::harden().map_err(|err| {
        Error::new(
            err.code(),
            format!("Astra could not protect the native process and token ({err})"),
        )
    })?;
    harden_host_loader().map_err(|err| {
        Error::new(
            err.code(),
            format!("Astra could not secure native module loading ({err})"),
        )
    })
}

fn harden_host_loader() -> Result<()> {
    // PROCESS_MITIGATION_IMAGE_LOAD_POLICY bitfields in winnt.h.
    const NO_REMOTE_IMAGES: u32 = 1;
    const NO_LOW_MANDATORY_LABEL_IMAGES: u32 = 1 << 1;
    const PREFER_SYSTEM32_IMAGES: u32 = 1 << 2;
    const IMAGE_FLAGS: u32 =
        NO_REMOTE_IMAGES | NO_LOW_MANDATORY_LABEL_IMAGES | PREFER_SYSTEM32_IMAGES;
    // PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY.DisableExtensionPoints.
    const DISABLE_EXTENSION_POINTS: u32 = 1;

    // SAFETY: The flag limits subsequent default DLL searches in this process.
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)?;
    }
    require_host_mitigation(ProcessImageLoadPolicy, IMAGE_FLAGS)?;
    require_host_mitigation(ProcessExtensionPointDisablePolicy, DISABLE_EXTENSION_POINTS)
}

fn require_host_mitigation(policy: PROCESS_MITIGATION_POLICY, required: u32) -> Result<()> {
    // The two caller policies contain a single DWORD Flags union in winnt.h.
    let mut flags = 0u32;
    let size = std::mem::size_of_val(&flags);
    // SAFETY: The pseudo-handle needs no cleanup. The pointer and size
    // describe the aligned DWORD required by both caller policies.
    unsafe {
        GetProcessMitigationPolicy(GetCurrentProcess(), policy, (&raw mut flags).cast(), size)?;
        if flags & required != required {
            let requested = flags | required;
            SetProcessMitigationPolicy(policy, (&raw const requested).cast(), size)?;
            GetProcessMitigationPolicy(GetCurrentProcess(), policy, (&raw mut flags).cast(), size)?;
        }
    }
    if flags & required != required {
        return Err(Error::new(
            E_ACCESSDENIED,
            "Windows did not enforce the required process mitigation",
        ));
    }
    Ok(())
}

pub(super) fn check_inherited_options(dir: &Path) -> Result<()> {
    harden_browser_process()?;
    // The host requests stable Evergreen without a fixed executable path.
    // Do not let a parent process substitute a different broker before the
    // first environment exists. Leave administrator policy to the loader.
    for name in [
        "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
        "WEBVIEW2_RELEASE_CHANNELS",
    ] {
        if env::var_os(name).is_some_and(|value| !value.is_empty()) {
            return Err(Error::new(
                E_ACCESSDENIED,
                format!("Astra requires stable WebView2 Evergreen. Clear {name} and restart."),
            ));
        }
    }
    for name in [
        "WEBVIEW2_PIPE_FOR_SCRIPT_DEBUGGER",
        "WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER",
    ] {
        if env::var_os(name).is_some_and(|value| !value.is_empty()) {
            return Err(Error::new(
                E_ACCESSDENIED,
                format!(
                    "Astra blocked an inherited WebView2 debugger setting. Clear {name} and restart."
                ),
            ));
        }
    }
    let Some(raw) = env::var_os(ARGUMENTS).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    // Invalid UTF-16 fails closed. Arguments may contain
    // credentials or local paths, so never echo them into an error or log.
    if raw
        .to_str()
        .is_some_and(|args| allowed(args) || fixture_options(dir, args))
    {
        return Ok(());
    }
    Err(Error::new(
        E_ACCESSDENIED,
        "Astra blocked inherited browser switches. Clear WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS and restart.",
    ))
}

// Keep the inherited grammar independent of Chromium's growing switch and
// feature registry. Only these complete switch forms may reach a normal
// profile. Do not normalize quoted switches or accept arbitrary values.
fn allowed(args: &str) -> bool {
    if args == COMPACT_JS {
        return true;
    }
    args.split([' ', '\t'])
        .filter(|arg| !arg.is_empty())
        .all(|arg| {
            if matches!(
                arg,
                "--use-angle=d3d11"
                    | "--use-angle=vulkan"
                    | "--disable-accelerated-video-decode"
                    | "--mse-video-buffer-size-limit-mb=24"
                    | MEDIA_KEYS
            ) {
                return true;
            }
            if let Some(tag) = arg.strip_prefix("--lang=") {
                return tag.split('-').all(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
                });
            }
            if let Some(scale) = arg.strip_prefix("--force-device-scale-factor=") {
                return scale
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
                    && scale
                        .parse::<f32>()
                        .is_ok_and(|value| value.is_finite() && value > 0.0);
            }
            false
        })
}

fn fixture_options(dir: &Path, args: &str) -> bool {
    // The smoke harness passes its own data root first. Match the actual
    // environment path so an extra option cannot redirect the exception to
    // another profile or a private session.
    let mut cli = env::args_os().skip(1);
    if !cli.next().is_some_and(|arg| arg == "--data-dir") {
        return false;
    }
    let Some(root) = cli.next().and_then(|path| std::path::absolute(path).ok()) else {
        return false;
    };
    if dir != root.join("profiles").join("Default").join("WebView2") {
        return false;
    }
    if loopback_proxy(args) {
        return true;
    }
    // A debugging endpoint can control an entire profile. Only the disposable
    // benchmark and decoder directories directly under TEMP may request one.
    let Some(name) = root.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let publisher = name.starts_with("astra-publisher-extension-")
        && cli
            .next()
            .is_some_and(|arg| arg == "--publisher-extension-worker")
        && publisher_proxy(args);
    let benchmark = local_diagnostics(args)
        && (name.starts_with("astra-benchmark-") || name.starts_with("astra-decoder-"));
    if !publisher && !benchmark {
        return false;
    }
    let Ok(temp) = env::temp_dir().canonicalize() else {
        return false;
    };
    let Ok(actual_root) = root.canonicalize() else {
        return false;
    };
    if actual_root.parent() != Some(temp.as_path()) || actual_root.file_name() != root.file_name() {
        return false;
    }
    // The session store already opened the profile. Check its resolved path
    // too, so a junction below the disposable root cannot select a live
    // profile. The WebView2 subdirectory may be absent on the first launch.
    let expected = actual_root.join("profiles").join("Default");
    if !dir
        .parent()
        .is_some_and(|profile| profile.canonicalize().is_ok_and(|path| path == expected))
    {
        return false;
    }
    match dir.symlink_metadata() {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(_) => dir
            .canonicalize()
            .is_ok_and(|path| path == expected.join("WebView2")),
    }
}

// Exceptions require the complete known string. Reject extra switches and
// ambiguous quoting even when the first argument looks like a local fixture.
fn loopback_proxy(args: &str) -> bool {
    args.strip_prefix("--disable-background-networking")
        .map(|tail| {
            tail.strip_suffix(" --proxy-bypass-list=127.0.0.1")
                .unwrap_or(tail)
        })
        .or_else(|| args.strip_prefix(MEDIA_KEYS))
        .and_then(|tail| tail.strip_prefix(" --proxy-server=http://127.0.0.1:"))
        .is_some_and(port)
}

// Only the disposable publisher worker may request that loopback traffic
// also be denied through its proxy. Never accept arbitrary bypass rules.
fn publisher_proxy(args: &str) -> bool {
    args.strip_suffix(" --proxy-bypass-list=<-loopback>")
        .and_then(|arg| {
            arg.strip_prefix("--disable-background-networking --proxy-server=http://127.0.0.1:")
        })
        .is_some_and(port)
}

fn local_diagnostics(args: &str) -> bool {
    let Some(tail) = args.strip_prefix("--remote-debugging-port=") else {
        return false;
    };
    let (number, suffix) = tail.split_once(' ').unwrap_or((tail, ""));
    port(number)
        && matches!(
            suffix,
            "" | "--remote-debugging-address=127.0.0.1"
                | "--remote-debugging-address=127.0.0.1 --disable-accelerated-video-decode"
        )
}

fn port(value: &str) -> bool {
    value.len() <= 5
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u16>().is_ok_and(|number| number != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_must_match_account_and_session_even_with_lower_privileges() {
        let normal = TokenRights {
            session: 3,
            integrity: 0x2000,
            elevated: false,
            ui_access: false,
            restricted: false,
            no_write_up: true,
        };
        let admin = TokenRights {
            integrity: 0x3000,
            elevated: true,
            ..normal
        };
        let medium_plus = TokenRights {
            integrity: 0x2100,
            ..normal
        };
        let elevated = TokenRights {
            elevated: true,
            ..normal
        };
        let other_session = TokenRights {
            session: 4,
            ..normal
        };
        let ui_access = TokenRights {
            ui_access: true,
            ..normal
        };
        let restricted = TokenRights {
            integrity: 0x1000,
            restricted: true,
            ..normal
        };
        let low = TokenRights {
            restricted: false,
            ..restricted
        };
        let no_mandatory_policy = TokenRights {
            no_write_up: false,
            ..restricted
        };
        assert!(restricted.permits_broker(restricted, true));
        assert!(!restricted.permits_broker(no_mandatory_policy, true));
        assert!(!restricted.permits_broker(low, true));
        assert!(normal.permits_broker(restricted, true));
        assert!(normal.permits_broker(normal, true));
        assert!(admin.permits_broker(normal, true));
        assert!(!normal.permits_broker(admin, true));
        assert!(!normal.permits_broker(medium_plus, true));
        assert!(!normal.permits_broker(elevated, true));
        assert!(!admin.permits_broker(normal, false));
        assert!(!admin.permits_broker(other_session, true));
        assert!(!admin.permits_broker(ui_access, true));
    }

    #[test]
    fn current_process_token_can_be_compared_without_retaining_sids() {
        // Exercise the real Windows query path independently of WebView2.
        let process = unsafe { GetCurrentProcess() };
        let mut user = SE_TOKEN_USER::default();
        let rights = token_rights(process, &mut user).unwrap();
        assert_eq!(broker_matches_host(process).unwrap(), !rights.ui_access);
    }

    #[test]
    fn proxy_scope_is_exact() {
        let proxy = "--disable-background-networking --proxy-server=http://127.0.0.1:49232";
        assert!(loopback_proxy(proxy));
        assert!(loopback_proxy(&format!(
            "{proxy} --proxy-bypass-list=127.0.0.1"
        )));
        let publisher = format!("{proxy} --proxy-bypass-list=<-loopback>");
        assert!(publisher_proxy(&publisher));
        assert!(!loopback_proxy(&publisher));
        assert!(!publisher_proxy(&format!("{publisher} --extra")));
        assert!(!publisher_proxy(&publisher.replace("<-loopback>", "*")));
        assert!(!publisher_proxy(proxy));
        assert!(!loopback_proxy(&format!("{proxy} --extra")));
        assert!(!loopback_proxy(&proxy.replace("127.0.0.1", "example.org")));

        let media = format!("{MEDIA_KEYS} --proxy-server=http://127.0.0.1:49232");
        assert!(loopback_proxy(&media));
        assert!(!loopback_proxy(
            &media.replace(MEDIA_KEYS, "--enable-features=ExampleUI")
        ));
        assert!(!loopback_proxy(&format!("{media} --extra")));
        assert!(!loopback_proxy(&format!(
            "{media} --proxy-bypass-list=127.0.0.1"
        )));
        assert!(!allowed(&media));
    }

    #[test]
    fn diagnostics_require_a_port_and_known_suffix() {
        let arg = "--remote-debugging-port=48125";
        assert!(local_diagnostics(arg));
        assert!(local_diagnostics(&format!(
            "{arg} --remote-debugging-address=127.0.0.1 --disable-accelerated-video-decode"
        )));
        for value in ["0", "+1", "65536", "12\"34", "32\t--extra"] {
            assert!(!local_diagnostics(&format!(
                "--remote-debugging-port={value}"
            )));
        }
    }

    #[test]
    fn runtime_controls_child_bootstrap_and_ipc_protections() {
        for args in [
            "--lang=en-US --allow-sandbox-debugging",
            "/SANDBOX-TESTING-PATH=example",
            "--allow-third-party-modules",
            "--disable-kill-after-bad-ipc",
            "--disable-ipc-flooding-protection",
            "--mojo-platform-channel-handle=42",
            "-mojo-named-platform-channel-pipe=example",
            "--mojo-pipe-token=example",
            "--disable-features=ExampleUI,BrowserCodeIntegrity",
        ] {
            assert!(!allowed(args), "{args}");
        }
    }

    #[test]
    fn only_reviewed_switches_and_values_reach_normal_profiles() {
        for args in [
            "",
            COMPACT_JS,
            "--use-angle=d3d11",
            "--use-angle=vulkan",
            "--lang=en-US --force-device-scale-factor=1.25",
            "--disable-accelerated-video-decode",
            "--mse-video-buffer-size-limit-mb=24",
            MEDIA_KEYS,
        ] {
            assert!(allowed(args), "{args}");
        }
        for args in [
            "--astra-unknown-switch",
            "--use-angle=unknown",
            "--lang=en--US",
            "--lang=en-US --force-device-scale-factor=NaN",
            "--force-device-scale-factor=0",
            "--force-device-scale-factor=1.25e0",
            "--enable-features=HardwareMediaKeyHandling,ExampleUI",
            "--disable-features=ExampleUI --disable-accelerated-video-decode",
            "--force-fieldtrials=Example/Group/",
            "--lang=en-US \"--NO-SANDBOX\"",
            "/disable-gpu-sandbox",
            "-disable-features=\"ExampleUI, NetworkServiceSandbox\"",
            "--remote-debugging-port=12345",
        ] {
            assert!(!allowed(args), "{args}");
        }
        assert!(!allowed(&format!("{COMPACT_JS} --lang=en-US")));
        assert!(!allowed(&format!(" {COMPACT_JS}")));
    }
}
