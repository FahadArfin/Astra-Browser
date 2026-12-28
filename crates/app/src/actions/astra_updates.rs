//! A user-initiated, anonymous check of the official Astra release metadata.
use serde::Deserialize;
use std::{
    cell::Cell,
    cmp::Ordering,
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        Networking::WinHttp::*,
        UI::{
            Controls::{
                TaskDialogIndirect, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_POSITION_RELATIVE_TO_WINDOW,
                TDM_CLICK_BUTTON, TDN_TIMER,
            },
            WindowsAndMessaging::{SendMessageW, IDCANCEL},
        },
    },
};

use crate::{dialog, platform};

const TITLE: &str = "Astra updates";
const MAX_RESPONSE: usize = 256 * 1024;
const NETWORK_ERROR: &str =
    "Could not reach GitHub over HTTPS. Check your connection and try again.";
const BAD_RESPONSE: &str = "GitHub did not return recognized Astra release metadata.";
const INCOMPLETE_RELEASE: &str =
    "The latest Astra release has no complete Windows update package. Try again later.";
static CHECK_RUNNING: AtomicBool = AtomicBool::new(false);

type Version = [u32; 3];
type Reply = Result<ComparedRelease, &'static str>;

#[derive(Debug, PartialEq, Eq)]
struct ComparedRelease {
    version: Version,
    order: Ordering,
    tag: String,
}

pub(super) fn check(owner: HWND, releases_page: &str) {
    if CHECK_RUNNING.swap(true, AtomicOrdering::AcqRel) {
        dialog::info(owner, TITLE, "An Astra update check is still finishing.");
        return;
    }
    let (send, receive) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancelled);
    let worker = thread::Builder::new().name("astra-update-check".into());
    if worker
        .spawn(move || {
            let reply = fetch_metadata(&stop)
                .and_then(|body| compare_release(&body, env!("CARGO_PKG_VERSION")));
            CHECK_RUNNING.store(false, AtomicOrdering::Release);
            let _ = send.send(reply);
        })
        .is_err()
    {
        CHECK_RUNNING.store(false, AtomicOrdering::Release);
        dialog::info(owner, TITLE, "Could not start the Astra update check.");
        return;
    }

    let progress = Progress {
        receive,
        reply: Cell::new(None),
    };
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION
            | TDF_CALLBACK_TIMER
            | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Astra updates"),
        pszMainInstruction: w!("Checking Astra releases on GitHub"),
        pfCallback: Some(progress_callback),
        lpCallbackData: (&raw const progress) as isize,
        ..TASKDIALOGCONFIG::default()
    };
    // The modal dialog and its callbacks return before `progress` is dropped.
    let status = unsafe { TaskDialogIndirect(&config, null_mut(), null_mut(), null_mut()) };
    cancelled.store(true, AtomicOrdering::Release);
    if status < 0 {
        dialog::info(owner, TITLE, "Could not show the Astra update check.");
        return;
    }
    let Some(reply) = progress.reply.take() else {
        return;
    };
    let ComparedRelease {
        version: [major, minor, patch],
        order,
        tag,
    } = match reply {
        Ok(result) => result,
        Err(message) => {
            dialog::info(owner, TITLE, message);
            return;
        }
    };
    let current = env!("CARGO_PKG_VERSION");
    match order {
        Ordering::Greater => {
            let release_page = format!("{releases_page}/tag/{tag}");
            let message = format!(
                "Astra {major}.{minor}.{patch} is available. You are running {current}.\n\n\
                 Open this release in your default browser to update manually?"
            );
            if dialog::confirm(owner, TITLE, &message)
                && !platform::open_external(owner, &release_page)
            {
                dialog::info(
                    owner,
                    TITLE,
                    &format!("Windows could not open the default browser.\n\n{release_page}"),
                );
            }
        }
        Ordering::Equal => dialog::info(
            owner,
            TITLE,
            &format!("You are running GitHub's latest stable Astra release ({current})."),
        ),
        Ordering::Less => dialog::info(
            owner,
            TITLE,
            &format!("Astra {current} is newer than GitHub's latest stable release ({major}.{minor}.{patch})."),
        ),
    }
}

struct Progress {
    receive: Receiver<Reply>,
    reply: Cell<Option<Reply>>,
}

unsafe extern "system" fn progress_callback(
    hwnd: HWND,
    message: u32,
    _: usize,
    _: isize,
    data: isize,
) -> i32 {
    if message == TDN_TIMER as u32 {
        // `data` points to the caller's Progress for this modal dialog only.
        let progress = unsafe { &*(data as *const Progress) };
        let reply = match progress.receive.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return 0,
            Err(TryRecvError::Disconnected) => Err("The Astra update check stopped unexpectedly."),
        };
        progress.reply.set(Some(reply));
        unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as usize, 0) };
    }
    0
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
}

impl Release {
    fn has_windows_package(&self, [major, minor, patch]: Version) -> bool {
        let prefix = format!("Astra-Browser-{major}.{minor}.{patch}-win-x64");
        let setup = format!("{prefix}-Setup.exe");
        let portable = format!("{prefix}-portable.zip");
        let has_asset = |name: &str| {
            self.assets
                .iter()
                .any(|asset| asset.name == name && asset.size > 0)
        };
        has_asset("SHA256SUMS") && (has_asset(setup.as_str()) || has_asset(portable.as_str()))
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
    if order == Ordering::Greater && !release.has_windows_package(latest) {
        return Err(INCOMPLETE_RELEASE);
    }
    Ok(ComparedRelease {
        version: latest,
        order,
        tag: release.tag_name,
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

fn fetch_metadata(cancelled: &AtomicBool) -> Result<Vec<u8>, &'static str> {
    let started = Instant::now();
    let budget = || {
        if cancelled.load(AtomicOrdering::Acquire) {
            Err("Astra update check cancelled.")
        } else if started.elapsed() >= Duration::from_secs(12) {
            Err("The Astra update check timed out.")
        } else {
            Ok(())
        }
    };
    budget()?;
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
    let host = Handle::new(unsafe {
        WinHttpConnect(
            session.raw(),
            w!("api.github.com"),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    let accept = [w!("application/vnd.github+json"), null()];
    let request = Handle::new(unsafe {
        WinHttpOpenRequest(
            host.raw(),
            w!("GET"),
            w!("/repos/FahadArfin/Astra-Browser/releases/latest"),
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
    request.set(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16 * 1024)?;
    budget()?;
    if unsafe { WinHttpSendRequest(request.raw(), null(), 0, null(), 0, 0, 0) } == 0 {
        return Err(NETWORK_ERROR);
    }
    budget()?;
    if unsafe { WinHttpReceiveResponse(request.raw(), null_mut()) } == 0 {
        return Err(NETWORK_ERROR);
    }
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

    #[test]
    fn compares_official_stable_tags_numerically() {
        let body = br#"{
            "tag_name": "v0.1.10",
            "draft": false,
            "prerelease": false,
            "html_url": "https://example.invalid/",
            "assets": [
                {"name": "Astra-Browser-0.1.10-win-x64-Setup.exe", "size": 100},
                {"name": "SHA256SUMS", "size": 100}
            ]
        }"#;
        assert_eq!(
            compare_release(body, "0.1.9"),
            Ok(ComparedRelease {
                version: [0, 1, 10],
                order: Ordering::Greater,
                tag: "v0.1.10".into(),
            })
        );
        assert_eq!(
            compare_release(body, "0.1.10").unwrap().order,
            Ordering::Equal
        );
        assert_eq!(
            compare_release(body, "0.2.0").unwrap().order,
            Ordering::Less
        );
    }

    #[test]
    fn requires_a_version_matched_package_and_checksum_for_a_newer_release() {
        let portable = "Astra-Browser-0.1.10-win-x64-portable.zip";
        let checksum = ("SHA256SUMS", 20);
        let check = |assets: &[(&str, u64)]| {
            let assets = assets
                .iter()
                .map(|(name, size)| serde_json::json!({"name": name, "size": size}))
                .collect::<Vec<_>>();
            let body = serde_json::json!({
                "tag_name": "v0.1.10", "draft": false, "prerelease": false, "assets": assets,
            });
            compare_release(&serde_json::to_vec(&body).unwrap(), "0.1.9")
        };
        for assets in [
            &[][..],
            &[checksum][..],
            &[(portable, 10)][..],
            &[(portable, 0), checksum][..],
            &[(portable, 10), ("SHA256SUMS", 0)][..],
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
            check(&[(portable, 10), checksum]).unwrap().order,
            Ordering::Greater
        );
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
