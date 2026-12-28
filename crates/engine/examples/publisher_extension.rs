//! Review a staged publisher package or opt in to a disposable WebView2 check.
//! See the usage message for disposable verification modes.

#[path = "publisher_extension/content.rs"]
mod content;
#[path = "publisher_extension/permission_review_619.rs"]
mod permission_review_619;
#[path = "publisher_extension/reddit_public_l570.rs"]
mod reddit_public;
#[path = "publisher_extension/reddit_restart_l570.rs"]
mod reddit_restart;
#[path = "publisher_extension/sponsorblock_options_l564.rs"]
mod sponsorblock_options;

use content::{Probe, Visit};
use engine::{extensions, Event, SendEvent, View};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::w,
    Win32::{
        Foundation::HWND,
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
            PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        },
    },
};
use windows_sys::Win32::{
    Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    },
};

const USAGE: &str =
    "Usage: publisher_extension <absolute folder> <manifest SHA-256> [--install-reviewed [--verify-content | --verify-res-keyboard-restart | --verify-sponsorblock-options | --verify-res-public | --verify-res-public-redirect | --verify-ryd-public-estimate]]\n\
     The public estimate check sends one documented YouTube video ID and your network IP to Return YouTube Dislike.";
const PROFILE_PREFIX: &str = "astra-publisher-extension-";
const PROXY_ENV: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const PARENT_TIMEOUT: Duration = Duration::from_millis(13_000);
const WORKER_TIMEOUT: Duration = Duration::from_millis(12_400);
const PAGE_TIMEOUT: Duration = Duration::from_millis(3_100);
const WORKER_START: [u8; 1] = [1];
const PROXY_RESPONSE: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
type Completion<T> = Box<dyn FnOnce(Result<T, String>)>;

#[derive(Clone, Copy)]
enum Verification {
    Content(Probe),
    RedditPublic,
    RedditPublicRedirect,
    RedditKeyboardRestart,
    SponsorBlockOptions,
    ReturnYouTubeDislikePublic,
}

impl Verification {
    fn flag(self) -> &'static str {
        match self {
            Self::Content(_) => "--verify-content",
            Self::RedditPublic => "--verify-res-public",
            Self::RedditPublicRedirect => "--verify-res-public-redirect",
            Self::RedditKeyboardRestart => "--verify-res-keyboard-restart",
            Self::SponsorBlockOptions => "--verify-sponsorblock-options",
            Self::ReturnYouTubeDislikePublic => "--verify-ryd-public-estimate",
        }
    }

    fn content_probe(self) -> Option<Probe> {
        match self {
            Self::Content(probe) => Some(probe),
            Self::RedditPublic | Self::RedditPublicRedirect | Self::RedditKeyboardRestart => {
                Some(Probe::RedditEnhancementSuite)
            }
            Self::SponsorBlockOptions => None,
            Self::ReturnYouTubeDislikePublic => Some(Probe::ReturnYouTubeDislike),
        }
    }

    fn deadline(mode: Option<Self>, start: Instant, budget: Duration) -> Instant {
        let extra = match mode {
            Some(Self::Content(Probe::RedditEnhancementSuite)) => 6,
            Some(Self::RedditPublic | Self::RedditPublicRedirect) => 29,
            Some(Self::RedditKeyboardRestart) => 35,
            Some(Self::ReturnYouTubeDislikePublic) => 14,
            _ => 0,
        };
        start + budget + Duration::from_secs(extra)
    }
}

struct Approved {
    manifest: Value,
    review: String,
    digest: String,
    // Keep Windows from allowing writes or renames while WebView2 opens this file.
    _manifest_pin: File,
}

impl Approved {
    fn open(folder: &Path, expected: &str) -> Result<Self, String> {
        // Astra's review rejects remote drives, links and cloud placeholders
        // before this diagnostic opens the local manifest.
        let review = local_review(folder)?;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(folder.join("manifest.json"))
            .map_err(|error| format!("Open manifest.json: {error}"))?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("manifest.json must be a regular local file.".into());
        }
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Read manifest.json: {error}"))?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err("manifest.json exceeds the review size limit.".into());
        }
        let digest = sha256(&bytes)?;
        if !digest.eq_ignore_ascii_case(expected) {
            return Err(format!("Manifest SHA-256 mismatch (observed {digest})."));
        }
        if local_review(folder)? != review {
            return Err("The package changed during local review.".into());
        }
        let manifest =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
                .map_err(|_| "Read manifest.json: invalid JSON.")?;
        Ok(Self {
            manifest,
            review,
            digest,
            _manifest_pin: file,
        })
    }

    fn options(&self) -> Option<&Value> {
        match self
            .manifest
            .get("options_ui")
            .filter(|value| !value.is_null())
        {
            Some(ui) => ui.get("page"),
            None => self.manifest.get("options_page"),
        }
    }

    fn popup(&self) -> Option<&Value> {
        self.manifest["action"].get("default_popup")
    }

    fn describe(&self) {
        let manifest = &self.manifest;
        let scopes = |key: &str| {
            manifest[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        };
        let rules = manifest["content_scripts"].as_array();
        let host_patterns = scopes("host_permissions")
            .chain(scopes("permissions").filter(|value| host_origin(value).is_some()));
        let optional_hosts = scopes("optional_host_permissions")
            .chain(scopes("optional_permissions").filter(|value| host_origin(value).is_some()));
        let summary = json!({
            "version": manifest["version"],
            "manifest_version": manifest["manifest_version"],
            "manifest_sha256": self.digest,
            "permissions": scopes("permissions").filter(|value| host_origin(value).is_none()).collect::<Vec<_>>(),
            "optional_permissions": scopes("optional_permissions").filter(|value| host_origin(value).is_none()).collect::<Vec<_>>(),
            "host_access": host_patterns.filter_map(host_origin).collect::<Vec<_>>(),
            "optional_host_access": optional_hosts.filter_map(host_origin).collect::<Vec<_>>(),
            "content_script_hosts": rules.into_iter().flatten().flat_map(|rule| {
                rule["matches"].as_array().into_iter().flatten().filter_map(Value::as_str).filter_map(host_origin)
            }).collect::<Vec<_>>(),
            "pages": {
                "options": show_page(self.options()),
                "popup": self.popup().and_then(Value::as_str).map(|popup| {
                    if extensions::Pages::supports_popup_declaration(popup) {
                        popup
                    } else {
                        "<unsupported declaration>"
                    }
                }),
                "side_panel": show_page(manifest["side_panel"].get("default_path")),
            },
            "flags": {
                "options_open_in_tab": manifest["options_ui"]["open_in_tab"].as_bool(),
                "background_service_worker": manifest["background"]["service_worker"].is_string(),
                "content_script_rules": rules.map_or(0, Vec::len),
                "static_network_rulesets": manifest["declarative_net_request"]["rule_resources"].as_array().map_or(0, Vec::len),
                "external_messaging": manifest["externally_connectable"].is_object(),
                "oauth_declared": manifest["oauth2"].is_object(),
                "manifest_key_present": manifest["key"].is_string(),
            }
        });
        println!("{summary}");
    }
}

fn local_review(folder: &Path) -> Result<String, String> {
    extensions::review(folder).map_err(|error| {
        // JSON diagnostics can include field values from malformed manifests.
        if error.starts_with("Read manifest.json: ") {
            "Astra could not read or parse manifest.json.".into()
        } else {
            error
        }
    })
}

// An origin gives the requested host scope without printing URL paths,
// query parameters, user info, OAuth values or arbitrary manifest contents.
fn host_origin(pattern: &str) -> Option<&str> {
    if pattern == "<all_urls>" {
        return Some(pattern);
    }
    let (scheme, rest) = pattern.split_once("://")?;
    let host = rest.split('/').next()?;
    if host.contains('@') {
        return None;
    }
    pattern.get(..scheme.len() + 3 + host.len())
}

fn show_page(declared: Option<&Value>) -> Option<&str> {
    let page = declared?.as_str()?;
    let printable = !page.starts_with('/')
        && page.len() <= 1024
        && page.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        })
        && page.rsplit_once('.').is_some_and(|(_, extension)| {
            extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
        });
    Some(if printable {
        page
    } else {
        "<unsupported declaration>"
    })
}

fn sha256(bytes: &[u8]) -> Result<String, String> {
    let mut digest = [0u8; 32];
    // The review limit bounds the input below BCryptHash's u32 length.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status < 0 {
        return Err("Windows could not compute the manifest SHA-256.".into());
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let start = Instant::now();
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        [data, root, worker, folder, expected, install, port, options @ ..]
            if data == "--data-dir"
                && worker == "--publisher-extension-worker"
                && install == "--install-reviewed" =>
        {
            let (folder, expected) = arguments(folder, expected)?;
            let (options, resumed) = match options.split_last() {
                Some((last, options)) if last == "--resume-disposable-res" => (options, true),
                _ => (options, false),
            };
            let verification = verification_option(options, expected)?;
            if resumed && !matches!(verification, Some(Verification::RedditKeyboardRestart)) {
                return Err(USAGE.into());
            }
            let port = port
                .to_str()
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|port| *port > 0)
                .ok_or("Missing loopback deny proxy port.")?;
            run_worker(
                Path::new(root),
                &folder,
                expected,
                port,
                verification,
                resumed,
                Verification::deadline(verification, start, WORKER_TIMEOUT),
            )
        }
        [folder, expected] => {
            let (folder, expected) = arguments(folder, expected)?;
            Approved::open(&folder, expected)?.describe();
            Ok(())
        }
        [folder, expected, flag, options @ ..] if flag == "--install-reviewed" => {
            let (folder, expected) = arguments(folder, expected)?;
            let approved = Approved::open(&folder, expected)?;
            let verification = verification_option(options, &approved.digest)?;
            approved.describe();
            launch_worker(
                &folder,
                &approved.digest,
                verification,
                Verification::deadline(verification, start, PARENT_TIMEOUT),
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn verification_option(options: &[OsString], digest: &str) -> Result<Option<Verification>, String> {
    match options {
        [] => Ok(None),
        [flag] if flag == "--verify-content" => {
            Probe::from_manifest_digest(digest).map(|probe| Some(Verification::Content(probe)))
        }
        [flag] if flag == "--verify-res-keyboard-restart" => {
            if !matches!(
                Probe::from_manifest_digest(digest),
                Ok(Probe::RedditEnhancementSuite)
            ) {
                return Err(
                    "The RES keyboard restart check requires the reviewed RES manifest.".into(),
                );
            }
            Ok(Some(Verification::RedditKeyboardRestart))
        }
        [flag] if flag == "--verify-res-public" || flag == "--verify-res-public-redirect" => {
            if !matches!(
                Probe::from_manifest_digest(digest),
                Ok(Probe::RedditEnhancementSuite)
            ) {
                return Err("The public Reddit check requires the reviewed RES manifest.".into());
            }
            let mode = if flag == "--verify-res-public" {
                Verification::RedditPublic
            } else {
                Verification::RedditPublicRedirect
            };
            Ok(Some(mode))
        }
        [flag] if flag == "--verify-sponsorblock-options" => {
            sponsorblock_options::validate_manifest(digest)?;
            Ok(Some(Verification::SponsorBlockOptions))
        }
        [flag] if flag == "--verify-ryd-public-estimate" => match Probe::from_manifest_digest(
            digest,
        )? {
            Probe::ReturnYouTubeDislike => Ok(Some(Verification::ReturnYouTubeDislikePublic)),
            _ => Err(
                "The public estimate check requires the recognized Return YouTube Dislike package."
                    .into(),
            ),
        },
        _ => Err(USAGE.into()),
    }
}

fn arguments<'a>(folder: &OsString, expected: &'a OsString) -> Result<(PathBuf, &'a str), String> {
    let folder = Path::new(folder);
    if !folder.is_absolute() {
        return Err("The unpacked package folder must be absolute.".into());
    }
    let expected = expected
        .to_str()
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("Expected manifest SHA-256 must have exactly 64 hexadecimal digits.")?;
    Ok((
        std::path::absolute(folder).map_err(|error| error.to_string())?,
        expected,
    ))
}

fn proxy_arguments(port: u16) -> String {
    format!("--disable-background-networking --proxy-server=http://127.0.0.1:{port} --proxy-bypass-list=<-loopback>")
}

fn launch_worker(
    folder: &Path,
    expected: &str,
    verification: Option<Verification>,
    deadline: Instant,
) -> Result<(), String> {
    let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("Start the loopback deny proxy: {error}"))?;
    proxy
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let port = proxy
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let temp = std::path::absolute(env::temp_dir()).map_err(|error| error.to_string())?;
    let root = temp.join(format!("{PROFILE_PREFIX}{}-{nonce}", std::process::id()));
    fs::create_dir(&root).map_err(|error| format!("Create a fresh profile root: {error}"))?;

    let result = (|| {
        checked_root(&root)?;
        let restart = matches!(verification, Some(Verification::RedditKeyboardRestart));
        let run_pass = |resumed: bool| -> Result<(), String> {
            let job = worker_job()?;
            let mut command = Command::new(&exe);
            command
                .args(["--data-dir"])
                .arg(&root)
                .arg("--publisher-extension-worker")
                .arg(folder)
                .args([expected, "--install-reviewed", &port.to_string()])
                .stdin(Stdio::piped())
                .env_clear()
                .env(PROXY_ENV, proxy_arguments(port));
            if let Some(verification) = verification {
                command.arg(verification.flag());
            }
            if resumed {
                command.arg("--resume-disposable-res");
            }
            // Keep Windows runtime discovery and the same temporary-directory
            // location without passing unrelated environment values to the worker.
            for name in [
                "SystemRoot",
                "SystemDrive",
                "WINDIR",
                "TEMP",
                "TMP",
                "USERPROFILE",
                "LOCALAPPDATA",
                "ProgramFiles",
                "ProgramFiles(x86)",
                "ProgramW6432",
                "ProgramData",
                "ALLUSERSPROFILE",
            ] {
                if let Some(value) = env::var_os(name) {
                    command.env(name, value);
                }
            }
            let mut worker = command
                .spawn()
                .map_err(|error| format!("Start extension worker: {error}"))?;
            let probe = verification.and_then(Verification::content_probe);
            let public_reddit = match verification {
                Some(Verification::RedditPublic) => Some(reddit_public::Site::Old),
                Some(Verification::RedditPublicRedirect) => Some(reddit_public::Site::Modern),
                _ => None,
            };
            let shutdown_job = (restart && !resumed).then_some(&job);
            let result = start_job_worker(&job, &mut worker).and_then(|()| {
                wait_for_worker(
                    &mut worker,
                    &proxy,
                    probe,
                    public_reddit,
                    shutdown_job,
                    deadline,
                )
            });
            // Only the parent owns a handle to this job. Closing it after the
            // worker has returned its status also stops any lingering descendants.
            drop(job);
            if result.is_err() {
                let _ = worker.kill();
                let _ = worker.wait();
            }
            if !result?.success() {
                return Err("The disposable publisher extension check failed.".into());
            }
            Ok(())
        };
        run_pass(false)?;
        if restart {
            println!(
                "The initial RES worker and browser job exited. Restarting the disposable profile."
            );
            run_pass(true)?;
        }
        Ok(())
    })();
    let cleanup = remove_profile(&root, Instant::now() + Duration::from_millis(2_500));
    if let Err(error) = &cleanup {
        eprintln!(
            "Disposable profile cleanup pending at {} ({error}).",
            root.display()
        );
    }
    result.and(cleanup)
}

fn worker_job() -> Result<OwnedHandle, String> {
    // SAFETY: Null attributes and name create a private, non-inheritable job
    // handle. The parent owns the new handle after a successful call.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(format!(
            "Create the worker job: {}",
            io::Error::last_os_error()
        ));
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The pointer and length describe the matching Windows structure.
    // No breakaway limit is enabled, so descendants stay in the worker job.
    let result = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    };
    if result == 0 {
        return Err(format!(
            "Configure the worker job: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(job)
}

fn start_job_worker(job: &OwnedHandle, worker: &mut Child) -> Result<(), String> {
    // SAFETY: Both handles remain owned by the caller. Only the newly spawned
    // worker is assigned. It cannot launch WebView2 before the pipe signal.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), worker.as_raw_handle()) } == 0 {
        return Err(format!(
            "Assign the publisher extension worker to its job: {}",
            io::Error::last_os_error()
        ));
    }
    worker
        .stdin
        .take()
        .ok_or("The publisher extension worker start pipe is missing.")?
        .write_all(&WORKER_START)
        .map_err(|error| format!("Release the publisher extension worker: {error}"))
}

fn job_is_empty(job: &OwnedHandle) -> Result<bool, String> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: The private job is live and the buffer matches the requested information class.
    let queried = unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            std::ptr::from_mut(&mut info).cast(),
            std::mem::size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    if queried == 0 {
        return Err(format!(
            "Check the browser job: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(info.ActiveProcesses == 0)
}

fn wait_for_worker(
    worker: &mut Child,
    proxy: &TcpListener,
    probe: Option<Probe>,
    public_reddit: Option<reddit_public::Site>,
    shutdown_job: Option<&OwnedHandle>,
    deadline: Instant,
) -> Result<ExitStatus, String> {
    let mut tunnels = reddit_public::PublicTunnels::default();
    loop {
        if let Some(status) = worker.try_wait().map_err(|error| error.to_string())? {
            let exited = match shutdown_job {
                Some(job) if status.success() => job_is_empty(job)?,
                _ => true,
            };
            if exited {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err("The initial RES browser job did not exit before restart.".into());
            }
        }
        if Instant::now() >= deadline {
            return Err("The extension worker exceeded its time limit.".into());
        }
        // Keep the fixture modes offline. Public RES explicitly opts in to
        // one TLS destination. The proxy never logs headers.
        match proxy.accept() {
            Ok((mut stream, _)) => {
                let timeout = Some(Duration::from_millis(15));
                stream
                    .set_nonblocking(false)
                    .map_err(|error| error.to_string())?;
                stream
                    .set_read_timeout(timeout)
                    .map_err(|error| error.to_string())?;
                stream
                    .set_write_timeout(timeout)
                    .map_err(|error| error.to_string())?;
                let mut request = [0; 2048];
                let received = if public_reddit.is_some() {
                    reddit_public::PublicTunnels::read_request(&mut stream, &mut request)
                } else {
                    stream.read(&mut request)
                };
                if let Ok(n) = received {
                    let request = &request[..n];
                    if let Some(site) = public_reddit
                        .filter(|&site| reddit_public::PublicTunnels::permits(site, request))
                    {
                        tunnels.open(site, stream);
                        continue;
                    }
                    if let Some(probe) = probe {
                        match probe.write_response(request, &mut stream) {
                            Ok(false) => {}
                            Ok(true) | Err(_) => continue,
                        }
                    }
                }
                let _ = stream.write_all(PROXY_RESPONSE);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(format!("The loopback deny proxy failed: {error}")),
        }
    }
}

fn checked_root(root: &Path) -> Result<(), String> {
    let generated_name = root
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(PROFILE_PREFIX))
        .and_then(|suffix| suffix.split_once('-'))
        .is_some_and(|(pid, nonce)| pid.parse::<u32>().is_ok() && nonce.parse::<u128>().is_ok());
    let metadata = root.symlink_metadata().map_err(|error| error.to_string())?;
    let actual = root.canonicalize().map_err(|error| error.to_string())?;
    let temp = env::temp_dir()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !root.is_absolute()
        || !generated_name
        || !metadata.is_dir()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || actual.file_name() != root.file_name()
        || actual.parent() != Some(temp.as_path())
    {
        return Err(
            "The disposable profile root is outside its expected temporary directory.".into(),
        );
    }
    Ok(())
}

fn remove_profile(root: &Path, deadline: Instant) -> Result<(), String> {
    loop {
        checked_root(root)?;
        match fs::remove_dir_all(root) {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= deadline => return Err(error.to_string()),
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn run_worker(
    root: &Path,
    folder: &Path,
    expected: &str,
    port: u16,
    verification: Option<Verification>,
    resumed: bool,
    deadline: Instant,
) -> Result<(), String> {
    checked_root(root)?;
    let mut start = [0; WORKER_START.len()];
    io::stdin()
        .read_exact(&mut start)
        .map_err(|error| format!("Wait for worker job assignment: {error}"))?;
    if start != WORKER_START {
        return Err("The publisher extension worker start signal is invalid.".into());
    }
    if env::var(PROXY_ENV).as_deref() != Ok(proxy_arguments(port).as_str()) {
        return Err("The expected loopback proxy settings are absent.".into());
    }
    verify_proxy(port).map_err(|error| format!("Verify the loopback deny proxy: {error}"))?;
    let approved = Approved::open(folder, expected)?;
    let probe = verification.and_then(Verification::content_probe);
    let _package_pins = probe.map(|probe| probe.pin_package(folder)).transpose()?;
    let profiles = root.join("profiles");
    let profile = profiles.join("Default");
    let browser_data = profile.join("WebView2");
    if resumed {
        if !browser_data.is_dir() {
            return Err("The initial RES browser data folder is missing.".into());
        }
    } else {
        fs::create_dir(&profiles)
            .map_err(|error| format!("Create the disposable profiles folder: {error}"))?;
        fs::create_dir(&profile)
            .map_err(|error| format!("Create the disposable Default profile: {error}"))?;
    }
    let host = HiddenHost::new()?;
    let view = start_view(&browser_data, host.0, deadline)?;
    if let Some(version) = extensions::runtime_version(&view.core) {
        println!("WebView2 runtime {version}");
    }
    match verification {
        Some(Verification::RedditPublic) => {
            println!("Using a fresh Default profile with HTTPS access to Old Reddit.");
        }
        Some(Verification::RedditPublicRedirect) => {
            println!("Using a fresh Default profile with HTTPS access to www.reddit.com.");
        }
        Some(Verification::RedditKeyboardRestart) if resumed => {
            println!("Reopened the disposable Default profile with the loopback deny proxy.");
        }
        _ => println!("Using a fresh Default profile and loopback deny proxy."),
    }
    if matches!(probe, Some(Probe::UBlockOriginLite)) {
        permission_review_619::check(root, &view, &approved, deadline)?;
    }
    if matches!(verification, Some(Verification::RedditKeyboardRestart)) {
        return reddit_restart::check(root, &view, folder, &approved, resumed, deadline);
    }
    lifecycle(&view, folder, &approved, verification, deadline)
}

fn verify_proxy(port: u16) -> io::Result<()> {
    let timeout = Duration::from_millis(500);
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
    let mut response = [0; PROXY_RESPONSE.len()];
    stream.read_exact(&mut response)?;
    if response != PROXY_RESPONSE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected proxy response",
        ));
    }
    Ok(())
}

struct HiddenHost(HWND);

impl HiddenHost {
    fn new() -> Result<Self, String> {
        // SAFETY: All controller creation, COM callbacks and window messages
        // run on this thread until HiddenHost and the view are dropped.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(|error| format!("Initialize COM: {error}"))?;
            let result = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Astra publisher extension check"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            );
            match result {
                Ok(hwnd) => Ok(Self(hwnd)),
                Err(error) => {
                    CoUninitialize();
                    Err(format!("Create a hidden WebView2 host: {error}"))
                }
            }
        }
    }
}

impl Drop for HiddenHost {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
            CoUninitialize();
        }
    }
}

fn start_view(profile: &Path, host: HWND, deadline: Instant) -> Result<View, String> {
    let (tx, rx) = mpsc::channel();
    let events: SendEvent = Rc::new(move |event| {
        let _ = tx.send(event);
    });
    engine::initialize(profile, true, false, false, events.clone())
        .map_err(|error| format!("Initialize the disposable WebView2 profile: {error}"))?;
    let env = loop {
        match wait(&rx, deadline, "WebView2 environment")? {
            Event::Ready(env) => break env,
            Event::Error(_, error) => return Err(error),
            _ => {}
        }
    };
    env.create(
        host.0 as isize,
        1,
        false,
        &model::Settings::default(),
        events,
    )
    .map_err(|error| format!("Create the hidden controller: {error}"))?;
    loop {
        match wait(&rx, deadline, "hidden controller")? {
            Event::Created(1, view) => return Ok(view),
            Event::Error(_, error) => return Err(error),
            _ => {}
        }
    }
}

fn lifecycle(
    view: &View,
    folder: &Path,
    approved: &Approved,
    verification: Option<Verification>,
    deadline: Instant,
) -> Result<(), String> {
    let probe = verification.and_then(Verification::content_probe);
    let initial = await_result(deadline, "initial extension inventory", |done| {
        extensions::list(&view.core, done);
    })?;
    if initial.iter().any(|item| !item.is_runtime_component()) {
        return Err("The fresh profile unexpectedly contains a user extension.".into());
    }
    let redirect_probe = if matches!(verification, Some(Verification::RedditPublicRedirect)) {
        let check = reddit_public::RedirectProbe::prepare(view)?;
        check.check_unredirected(view, "before installation", deadline)?;
        Some(check)
    } else {
        None
    };
    if matches!(verification, Some(Verification::RedditPublic)) {
        reddit_public::prepare(view)?;
        reddit_public::check(view, Visit::Baseline, None, deadline)?;
    } else if let Some(probe) = probe.filter(|_| redirect_probe.is_none()) {
        // Establish a successful fixture load through the proxy before any
        // publisher code runs in the disposable profile.
        probe.check(view, Visit::Baseline, deadline)?;
    }

    let (id, pages) = await_result(deadline, "extension install", |done| {
        extensions::add_reviewed_with_pages(&view.core, folder, &approved.review, None, done);
    })?
    .ok_or("WebView2 did not return the installed extension ID.")?;
    if id.len() != 32 || !id.bytes().all(|byte| matches!(byte, b'a'..=b'p')) {
        return Err("WebView2 returned an invalid extension ID.".into());
    }
    let installed = inventory(view, deadline, &id, true)?;
    println!("Installed and enabled {id}.");

    let verify_content = |visit| verify_visit(verification, view, visit, &id, deadline);
    let mut all_content_verified = verify_content(Visit::Installed);
    let public_estimate_result = match verification {
        Some(Verification::ReturnYouTubeDislikePublic) => {
            content::return_youtube_dislike::public::check(view, deadline)
        }
        _ => Ok(()),
    };
    let mut all_pages_loaded = true;
    let mut options_result = Ok(());
    for (kind, label, declared) in [
        (extensions::PageKind::Options, "Options", approved.options()),
        (extensions::PageKind::Popup, "Popup", approved.popup()),
    ] {
        if pages.has(kind) {
            let page_deadline = deadline.min(Instant::now() + PAGE_TIMEOUT);
            let opened = HiddenHost::new().and_then(|host| {
                let open = |deadline| {
                    await_result(deadline, label, |done| {
                        extensions::open_panel(
                            &view.core,
                            host.0 .0 as isize,
                            &installed,
                            &pages,
                            kind,
                            || {},
                            done,
                        );
                    })
                };
                let panel = open(page_deadline)?;
                if kind == extensions::PageKind::Popup && matches!(probe, Some(Probe::Bitwarden)) {
                    return content::bitwarden::check_popup(&panel, &id, &pages, deadline);
                }
                if kind == extensions::PageKind::Options {
                    options_result = match verification {
                        Some(Verification::SponsorBlockOptions) => {
                            sponsorblock_options::check(panel, &id, &pages, open, deadline)
                        }
                        Some(Verification::Content(Probe::RedditEnhancementSuite)) => {
                            content::check_reddit_options(view, panel, &id, &pages, open, deadline)
                        }
                        Some(Verification::RedditPublicRedirect) => redirect_probe
                            .as_ref()
                            .ok_or_else(|| {
                                "The public Reddit redirect probe was not prepared.".to_owned()
                            })
                            .and_then(|probe| {
                                probe.check_options(view, panel, &id, &pages, open, deadline)
                            }),
                        _ => Ok(()),
                    };
                }
                Ok(())
            });
            match opened {
                Ok(()) => {
                    println!("{label} document loaded in the dedicated controller.");
                }
                Err(error) => {
                    println!("{label} document unavailable ({error}).");
                    all_pages_loaded = false;
                }
            }
        } else if declared.is_some_and(|page| !page.is_null()) {
            println!("{label} document unavailable (extension page declaration rejected).");
            all_pages_loaded = false;
        } else {
            println!("{label} document not declared.");
        }
    }

    await_result(deadline, "disable", |done| installed.enable(false, done))?;
    let disabled = inventory(view, deadline, &id, false)?;
    println!("Disabled {id}.");
    all_content_verified &= verify_content(Visit::Disabled);
    await_result(deadline, "re-enable", |done| disabled.enable(true, done))?;
    let reenabled = inventory(view, deadline, &id, true)?;
    println!("Re-enabled {id}.");
    all_content_verified &= verify_content(Visit::Reenabled);
    await_result(deadline, "remove", |done| reenabled.remove(done))?;
    let remaining = await_result(deadline, "extension inventory after removal", |done| {
        extensions::list(&view.core, done);
    })?;
    if remaining
        .iter()
        .any(|item| !item.is_runtime_component() || item.id == id)
    {
        return Err("The final profile inventory still contains a user extension.".into());
    }
    println!("Removed {id}. The final inventory contains no user extensions.");
    all_content_verified &= verify_content(Visit::Removed);
    let existing_result = match (all_pages_loaded, all_content_verified) {
        (true, true) => Ok(()),
        (false, true) => Err("One or more declared extension documents did not load.".into()),
        (true, false) => Err("One or more extension content checks failed.".into()),
        (false, false) => Err("Declared extension documents and content checks failed.".into()),
    };
    public_estimate_result
        .and(existing_result)
        .and(options_result)
}

fn verify_visit(
    verification: Option<Verification>,
    view: &View,
    visit: Visit,
    id: &str,
    deadline: Instant,
) -> bool {
    let result = match verification {
        Some(Verification::RedditPublic) => {
            Some(reddit_public::check(view, visit, Some(id), deadline))
        }
        Some(Verification::Content(probe)) => Some(probe.check(view, visit, deadline)),
        Some(Verification::ReturnYouTubeDislikePublic) => {
            Some(Probe::ReturnYouTubeDislike.check(view, visit, deadline))
        }
        _ => None,
    };
    match result {
        Some(Err(error)) => {
            eprintln!("{error}");
            false
        }
        _ => true,
    }
}

fn inventory(
    view: &View,
    deadline: Instant,
    id: &str,
    enabled: bool,
) -> Result<extensions::Item, String> {
    let items = await_result(deadline, "extension inventory", |done| {
        extensions::list(&view.core, done);
    })?;
    let mut user_items = items
        .into_iter()
        .filter(|item| !item.is_runtime_component());
    let item = user_items
        .next()
        .ok_or("The installed extension is missing from the inventory.")?;
    if item.id != id || item.enabled != enabled || user_items.next().is_some() {
        return Err(
            "The profile inventory does not match the expected extension ID and state.".into(),
        );
    }
    Ok(item)
}

fn await_result<T: 'static>(
    deadline: Instant,
    operation: &str,
    call: impl FnOnce(Completion<T>),
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    call(Box::new(move |result| {
        let _ = tx.send(result);
    }));
    wait(&rx, deadline, operation)?
}

fn wait<T>(rx: &Receiver<T>, deadline: Instant, operation: &str) -> Result<T, String> {
    loop {
        match rx.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => {
                return Err(format!("{operation} callback disconnected."))
            }
            Err(TryRecvError::Empty) => {}
        }
        if Instant::now() >= deadline {
            return Err(format!("{operation} timed out."));
        }
        let mut message = MSG::default();
        // SAFETY: Pump this STA's queue while WebView2 posts its callbacks.
        unsafe {
            for _ in 0..64 {
                if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}
