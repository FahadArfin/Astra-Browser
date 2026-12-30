//! Anonymous checks of official Astra releases, with opt-in background downloads.
mod staging;
use serde::Deserialize;
pub(crate) use staging::tick as check_automatic_updates;
pub(super) use staging::{automatic, ready, ready_version, toggle};
use std::{
    cell::Cell,
    cmp::Ordering,
    ffi::c_void,
    io::{self, Write},
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{Foundation::HWND, Networking::WinHttp::*},
};

use crate::dialog;
use crate::wizard::task_page::TaskPage;
use std::path::{Path, PathBuf};

const TITLE: &str = "Astra updates";
pub(super) const RELEASES_PAGE: &str = "https://github.com/FahadArfin/Astra-Browser/releases";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const CHECK_BUDGET: Duration = Duration::from_secs(12);
const MAX_RESPONSE: usize = 256 * 1024;
const TIMED_OUT: &str = "The Astra update check timed out.";
const NETWORK_ERROR: &str =
    "Could not reach GitHub over HTTPS. Check your connection and try again.";
const BAD_RESPONSE: &str = "GitHub did not return recognized Astra release metadata.";
const INCOMPLETE_RELEASE: &str =
    "GitHub lists a newer stable Astra version. A complete Windows x64 package with \
     a SHA-256 digest is unavailable. Check again after the release files are published.";
static CHECK_RUNNING: AtomicBool = AtomicBool::new(false);

type Version = [u32; 3];
type Reply = Result<ComparedRelease, &'static str>;

#[derive(Debug, PartialEq, Eq)]
struct ComparedRelease {
    version: Version,
    order: Ordering,
    tag: String,
    packages: Vec<(String, String)>,
    has_signature_asset: bool,
}

impl ComparedRelease {
    fn page(&self) -> String {
        format!("{RELEASES_PAGE}/tag/{}", self.tag)
    }

    fn report(&self, current: &str) -> String {
        let [major, minor, patch] = self.version;
        let stable = format!("{major}.{minor}.{patch}");
        let status = match self.order {
            Ordering::Greater => {
                format!("Astra {stable} is available for Windows x64. Your build is {current}.")
            }
            Ordering::Equal => format!(
                "Your build's version ({current}) matches GitHub's latest stable Astra version."
            ),
            Ordering::Less => format!(
                "Your build's version ({current}) is newer than GitHub's latest stable Astra version ({stable})."
            ),
        };
        let mut details = format!("{status}\n\nOfficial stable channel\n{}", self.page());
        if self.packages.is_empty() {
            details.push_str(
                "\n\nGitHub did not list a complete Windows x64 package with a SHA-256 digest.",
            );
            return details;
        }
        details.push_str(if self.has_signature_asset {
            "\n\nGitHub lists a publisher signature file. Verify the signed checksums with the Astra \
             release verifier and an independently trusted publisher fingerprint."
        } else {
            "\n\nThis release has no listed publisher signature for its checksums. \
             Signed update preparation is unavailable for this release."
        });
        details.push_str("\nWindows Authenticode is a separate verification step.");
        details.push_str("\n\nWindows x64 SHA-256 digests from GitHub");
        for (name, hash) in &self.packages {
            details.push_str(&format!("\n{name}\n{hash}"));
        }
        details.push_str(
            "\n\nUse Get-FileHash -Algorithm SHA256 in PowerShell to compare a manually \
             downloaded file with its digest above. GitHub's digests provide file integrity only.",
        );
        details
    }
}

struct Check {
    receive: Receiver<Reply>,
    cancelled: Arc<AtomicBool>,
    automatic: bool,
}

impl Check {
    fn start(destination: Option<PathBuf>, automatic: bool) -> Result<Self, &'static str> {
        if CHECK_RUNNING.swap(true, AtomicOrdering::AcqRel) {
            return Err("An Astra update check is still finishing.");
        }
        let (send, receive) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let worker = thread::Builder::new().name("astra-update-check".into());
        if worker
            .spawn(move || {
                let reply = fetch_metadata(&stop).and_then(|body| {
                    let release = compare_release(&body, VERSION)?;
                    if let Some(dir) = destination {
                        staging::prepare(&dir, &release, &stop, automatic)?;
                    }
                    Ok(release)
                });
                CHECK_RUNNING.store(false, AtomicOrdering::Release);
                let _ = send.send(reply);
            })
            .is_err()
        {
            CHECK_RUNNING.store(false, AtomicOrdering::Release);
            return Err("Could not start the Astra update check.");
        }
        Ok(Self {
            receive,
            cancelled,
            automatic,
        })
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        if !self.automatic {
            self.cancelled.store(true, AtomicOrdering::Release);
        }
    }
}

/// The standalone command shares the About check and opens no browser or profile.
pub(crate) fn command() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "--check-for-updates" {
        return None;
    }
    let result = if args.next().is_some() {
        Err("Use --check-for-updates without other launch options.")
    } else {
        Check::start(None, false).and_then(|check| match check.receive.recv_timeout(CHECK_BUDGET) {
            Ok(reply) => reply,
            Err(RecvTimeoutError::Timeout) => Err(TIMED_OUT),
            Err(RecvTimeoutError::Disconnected) => {
                Err("The Astra update check stopped unexpectedly.")
            }
        })
    };
    match result {
        Ok(release) => {
            let mut stdout = io::stdout().lock();
            let result =
                writeln!(stdout, "{}", release.report(VERSION)).and_then(|()| stdout.flush());
            Some(if result.is_ok() { 0 } else { 1 })
        }
        Err(message) => {
            let _ = writeln!(io::stderr().lock(), "Astra: {message}");
            Some(1)
        }
    }
}

pub(super) fn check(owner: HWND, dir: &Path) -> bool {
    if ready() {
        return staging::offer(owner);
    }
    let check = match Check::start(Some(dir.to_owned()), false) {
        Ok(check) => check,
        Err(message) => {
            dialog::info(owner, TITLE, message);
            return false;
        }
    };
    let progress = Progress {
        check,
        reply: Cell::new(None),
        started: Instant::now(),
    };
    let status = TaskPage {
        title: TITLE,
        instruction: "Checking for updates",
        content: "Astra will download a newer stable release from GitHub and check its SHA-256 digest for review.",
        progress: Some(&|| progress.poll()),
        ..TaskPage::default()
    }.show(owner);
    let reply = progress.reply.take();
    drop(progress);
    if status.is_none() {
        dialog::info(owner, TITLE, "Could not show the Astra update check.");
        return false;
    }
    match reply {
        Some(Ok(release)) if release.order == Ordering::Greater => return staging::offer(owner),
        Some(Ok(release)) => {
            let [major, minor, patch] = release.version;
            let status = if release.order == Ordering::Equal {
                "matches"
            } else {
                "is newer than"
            };
            dialog::info(
                owner,
                TITLE,
                &format!("Astra {VERSION} {status} the latest stable release on GitHub ({major}.{minor}.{patch})."),
            );
        }
        Some(Err(message)) => dialog::info(owner, TITLE, message),
        None => {}
    }
    false
}

struct Progress {
    check: Check,
    reply: Cell<Option<Reply>>,
    started: Instant,
}

impl Progress {
    fn poll(&self) -> bool {
        let reply = match self.check.receive.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty)
                if self.started.elapsed() >= staging::TRANSFER_BUDGET + CHECK_BUDGET =>
            {
                Err(TIMED_OUT)
            }
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("The Astra update check stopped unexpectedly."),
        };
        self.reply.set(Some(reply));
        true
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    #[serde(default)]
    state: String,
    digest: Option<String>,
}

impl Release {
    fn uploaded_asset(&self, name: &str) -> Option<&Asset> {
        let mut matches = self.assets.iter().filter(|asset| asset.name == name);
        let asset = matches.next()?;
        (matches.next().is_none() && asset.size > 0 && asset.state == "uploaded").then_some(asset)
    }

    fn windows_packages(&self, [major, minor, patch]: Version) -> Vec<(String, String)> {
        if self.uploaded_asset("SHA256SUMS").is_none() {
            return Vec::new();
        }
        let prefix = format!("Astra-Browser-{major}.{minor}.{patch}-win-x64");
        [
            format!("{prefix}-Setup.exe"),
            format!("{prefix}-portable.zip"),
        ]
        .into_iter()
        .filter_map(|name| {
            let hash = self.uploaded_asset(&name)?.sha256()?;
            Some((name, hash.to_ascii_lowercase()))
        })
        .collect()
    }
}

impl Asset {
    fn sha256(&self) -> Option<&str> {
        let hash = self.digest.as_deref()?.strip_prefix("sha256:")?;
        (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hash)
    }
}

fn compare_release(bytes: &[u8], current: &str) -> Reply {
    let release: Release = serde_json::from_slice(bytes).map_err(|_| BAD_RESPONSE)?;
    if release.draft || release.prerelease {
        return Err(BAD_RESPONSE);
    }
    let latest = parse_version(&release.tag_name).ok_or(BAD_RESPONSE)?;
    let current =
        parse_version(current).ok_or("This Astra build has no comparable stable version.")?;
    let order = latest.cmp(&current);
    let packages = release.windows_packages(latest);
    if order == Ordering::Greater && packages.is_empty() {
        return Err(INCOMPLETE_RELEASE);
    }
    let has_signature_asset = release.uploaded_asset("SHA256SUMS.p7s").is_some();
    Ok(ComparedRelease {
        version: latest,
        order,
        tag: release.tag_name,
        packages,
        has_signature_asset,
    })
}

fn parse_version(tag: &str) -> Option<Version> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let mut version = [0; 3];
    for component in &mut version {
        let part = parts.next()?;
        if (part.len() > 1 && part.starts_with('0')) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *component = part.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

struct Handle(NonNull<c_void>);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        NonNull::new(raw).map(Self).ok_or(NETWORK_ERROR)
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn set(&self, option: u32, value: u32) -> Result<(), &'static str> {
        let result = unsafe {
            WinHttpSetOption(
                self.raw(),
                option,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            )
        };
        (result != 0).then_some(()).ok_or(NETWORK_ERROR)
    }

    fn status(&self) -> Result<u32, &'static str> {
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        let result = unsafe {
            WinHttpQueryHeaders(
                self.raw(),
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &mut size,
                null_mut(),
            )
        };
        (result != 0).then_some(status).ok_or(NETWORK_ERROR)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

fn session() -> Result<Handle, &'static str> {
    let session = Handle::new(unsafe {
        WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    if unsafe { WinHttpSetTimeouts(session.raw(), 3_000, 3_000, 3_000, 4_000) } == 0 {
        return Err(NETWORK_ERROR);
    }
    session.set(WINHTTP_OPTION_CONNECT_RETRIES, 1)?;
    session.set(
        WINHTTP_OPTION_DISABLE_PROXY_AUTH_SCHEMES,
        WINHTTP_PROXY_DISABLE_SCHEME_BASIC
            | WINHTTP_PROXY_DISABLE_SCHEME_DIGEST
            | WINHTTP_PROXY_DISABLE_SCHEME_NTLM
            | WINHTTP_PROXY_DISABLE_SCHEME_KERBEROS
            | WINHTTP_PROXY_DISABLE_SCHEME_NEGOTIATE,
    )?;
    Ok(session)
}

fn request(
    session: &Handle,
    server: &str,
    path: &str,
    budget: &dyn Fn() -> Result<(), &'static str>,
) -> Result<(Handle, Handle), &'static str> {
    budget()?;
    let accept = if server == "api.github.com" {
        w!("application/vnd.github+json")
    } else {
        w!("application/octet-stream")
    };
    let server: Vec<u16> = server.encode_utf16().chain([0]).collect();
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let host = Handle::new(unsafe {
        WinHttpConnect(
            session.raw(),
            server.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    let accept = [accept, null()];
    let request = Handle::new(unsafe {
        WinHttpOpenRequest(
            host.raw(),
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            accept.as_ptr(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    request.set(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_AUTHENTICATION
            | WINHTTP_DISABLE_COOKIES
            | WINHTTP_DISABLE_REDIRECTS
            | WINHTTP_DISABLE_KEEP_ALIVE,
    )?;
    request.set(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    // WINHTTP_NO_CLIENT_CERT_CONTEXT: this public API request never uses a user certificate.
    if unsafe { WinHttpSetOption(request.raw(), WINHTTP_OPTION_CLIENT_CERT_CONTEXT, null(), 0) }
        == 0
    {
        return Err(NETWORK_ERROR);
    }
    request.set(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16 * 1024)?;
    budget()?;
    if unsafe { WinHttpSendRequest(request.raw(), null(), 0, null(), 0, 0, 0) } == 0 {
        return Err(NETWORK_ERROR);
    }
    budget()?;
    if unsafe { WinHttpReceiveResponse(request.raw(), null_mut()) } == 0 {
        return Err(NETWORK_ERROR);
    }
    Ok((host, request))
}

fn fetch_metadata(cancelled: &AtomicBool) -> Result<Vec<u8>, &'static str> {
    let started = Instant::now();
    let budget = || {
        if cancelled.load(AtomicOrdering::Acquire) {
            Err("Astra update check cancelled.")
        } else if started.elapsed() >= CHECK_BUDGET {
            Err(TIMED_OUT)
        } else {
            Ok(())
        }
    };
    budget()?;
    let session = session()?;
    let (_host, request) = request(
        &session,
        "api.github.com",
        "/repos/FahadArfin/Astra-Browser/releases/latest",
        &budget,
    )?;
    match request.status()? {
        200 => {}
        404 => return Err("GitHub did not find a stable Astra release."),
        403 | 429 => return Err("GitHub is rate limiting or blocking the check. Try again later."),
        _ => return Err("GitHub could not provide Astra release metadata."),
    }

    let mut body = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        budget()?;
        let limit = chunk.len().min(MAX_RESPONSE + 1 - body.len());
        let mut count = 0;
        if unsafe {
            WinHttpReadData(
                request.raw(),
                chunk.as_mut_ptr().cast(),
                limit as u32,
                &mut count,
            )
        } == 0
        {
            return Err(NETWORK_ERROR);
        }
        let count = count as usize;
        if count == 0 {
            budget()?;
            return Ok(body);
        }
        if body.len() + count > MAX_RESPONSE {
            return Err("GitHub's Astra release metadata exceeded the size limit.");
        }
        body.extend_from_slice(&chunk[..count]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const SETUP: &str = "Astra-Browser-0.1.10-win-x64-Setup.exe";
    const PORTABLE: &str = "Astra-Browser-0.1.10-win-x64-portable.zip";

    fn metadata(assets: Vec<serde_json::Value>) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "tag_name": "v0.1.10", "draft": false, "prerelease": false, "assets": assets,
            "html_url": "https://example.invalid/",
        }))
        .unwrap()
    }

    fn asset(name: &str, size: u64) -> serde_json::Value {
        serde_json::json!({
            "name": name, "state": "uploaded", "size": size, "digest": format!("sha256:{HASH}"),
            "browser_download_url": "https://example.invalid/",
        })
    }

    #[test]
    fn compares_official_stable_tags_numerically() {
        let body = metadata(vec![asset(SETUP, 100), asset("SHA256SUMS", 100)]);
        assert_eq!(
            compare_release(&body, "0.1.9"),
            Ok(ComparedRelease {
                version: [0, 1, 10],
                order: Ordering::Greater,
                tag: "v0.1.10".into(),
                packages: vec![(SETUP.into(), HASH.into())],
                has_signature_asset: false,
            })
        );
        assert_eq!(
            compare_release(&body, "0.1.10").unwrap().order,
            Ordering::Equal
        );
        assert_eq!(
            compare_release(&body, "0.2.0").unwrap().order,
            Ordering::Less
        );
    }

    #[test]
    fn requires_a_version_matched_package_and_checksum_for_a_newer_release() {
        let checksum = ("SHA256SUMS", 20);
        let check = |assets: &[(&str, u64)]| {
            let body = metadata(
                assets
                    .iter()
                    .map(|(name, size)| asset(name, *size))
                    .collect(),
            );
            compare_release(&body, "0.1.9")
        };
        for assets in [
            &[][..],
            &[checksum][..],
            &[(PORTABLE, 10)][..],
            &[(PORTABLE, 0), checksum][..],
            &[(PORTABLE, 10), ("SHA256SUMS", 0)][..],
            &[(PORTABLE, 10), (PORTABLE, 12), checksum][..],
            &[("Astra-Browser-0.1.8-win-x64-Setup.exe", 10), checksum][..],
            &[("Astra-Browser-0.1.10-win-arm64-Setup.exe", 10), checksum][..],
        ] {
            assert_eq!(check(assets), Err(INCOMPLETE_RELEASE));
        }
        let without_assets = br#"{"tag_name":"v0.1.10","draft":false,"prerelease":false}"#;
        assert_eq!(
            compare_release(without_assets, "0.1.9"),
            Err(INCOMPLETE_RELEASE)
        );
        assert_eq!(
            compare_release(without_assets, "0.1.10").unwrap().order,
            Ordering::Equal
        );
        assert_eq!(
            check(&[(PORTABLE, 10), checksum]).unwrap().order,
            Ordering::Greater
        );
    }

    #[test]
    fn only_reports_uploaded_packages_with_a_valid_digest() {
        for (key, value) in [
            ("state", serde_json::json!("starter")),
            ("digest", serde_json::Value::Null),
            ("digest", serde_json::json!("md5:aa")),
            ("digest", serde_json::json!("sha256:aa")),
            (
                "digest",
                serde_json::json!(format!("sha256:{}", "x".repeat(64))),
            ),
        ] {
            let mut candidate = asset(SETUP, 100);
            candidate[key] = value;
            let assets = vec![candidate.clone(), asset("SHA256SUMS", 100)];
            assert_eq!(
                compare_release(&metadata(assets), "0.1.9"),
                Err(INCOMPLETE_RELEASE)
            );
            let assets = vec![candidate, asset(PORTABLE, 100), asset("SHA256SUMS", 100)];
            let release = compare_release(&metadata(assets), "0.1.9").unwrap();
            assert_eq!(
                release.packages,
                vec![(PORTABLE.to_owned(), HASH.to_owned())]
            );
        }
    }

    #[test]
    fn release_report_uses_the_fixed_channel_and_separates_signer_trust() {
        let body = metadata(vec![asset(SETUP, 100), asset("SHA256SUMS", 100)]);
        let release = compare_release(&body, "0.1.9").unwrap();
        let report = release.report("0.1.9");
        assert_eq!(release.page(), format!("{RELEASES_PAGE}/tag/v0.1.10"));
        assert!(report.contains(&format!("{SETUP}\n{HASH}")));
        assert!(report.contains("file integrity only"));
        assert!(report.contains("no listed publisher signature"));
        assert!(!report.contains("example.invalid"));

        let body = metadata(vec![
            asset(SETUP, 100),
            asset("SHA256SUMS", 100),
            asset("SHA256SUMS.p7s", 500),
        ]);
        let release = compare_release(&body, "0.1.9").unwrap();
        assert!(release
            .report("0.1.9")
            .contains("independently trusted publisher fingerprint"));
    }

    #[test]
    fn rejects_unstable_and_noncanonical_metadata() {
        for tag in [
            "v0.1.10-rc.1",
            "v0.01.10",
            "v0.1.+10",
            "v0.1.10.0",
            "v0.1.4294967296",
        ] {
            let body = serde_json::json!({"tag_name": tag, "draft": false, "prerelease": false});
            assert_eq!(
                compare_release(&serde_json::to_vec(&body).unwrap(), "0.1.9"),
                Err(BAD_RESPONSE)
            );
        }
        for (draft, prerelease) in [(true, false), (false, true)] {
            let body = serde_json::json!({"tag_name": "v0.1.10", "draft": draft, "prerelease": prerelease});
            assert_eq!(
                compare_release(&serde_json::to_vec(&body).unwrap(), "0.1.9"),
                Err(BAD_RESPONSE)
            );
        }
        assert_eq!(
            compare_release(br#"{"tag_name":"v0.1.10"}"#, "0.1.9"),
            Err(BAD_RESPONSE)
        );
    }
}
