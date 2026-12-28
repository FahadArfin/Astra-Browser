//! A per-video, read-only lookup against the public Return YouTube Dislike API.
use super::App;
use serde::Deserialize;
use std::{
    cell::RefCell,
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use ui::dialog;
use url::Url;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{GetLastError, HWND},
        Networking::WinHttp::*,
        UI::Controls::{
            TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CLOSE_BUTTON,
            TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW,
        },
        UI::WindowsAndMessaging::IDCLOSE,
    },
};

const TITLE: &str = "Return YouTube Dislike";
const PROJECT: &str = "https://www.returnyoutubedislike.com/";
const SMALL_BODY: usize = 512;
const MAX_BODY: usize = 8 * 1024;
const REQUEST_BUDGET: Duration = Duration::from_secs(15);
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(60);
const ESTIMATE_LIFETIME: Duration = Duration::from_secs(120);
const NO_ESTIMATE_LIFETIME: Duration = Duration::from_secs(30);
const START_FAILED: &str = "Astra could not start the dislike lookup.";
const BAD_RESPONSE: &str = "Return YouTube Dislike sent an invalid response.";
const TIMED_OUT: &str = "The dislike lookup timed out. Try again later.";
const NO_ESTIMATE: &str = "Return YouTube Dislike has no estimate for this video.";
const SERVICE_UNAVAILABLE: &str =
    "Return YouTube Dislike is temporarily unavailable. Try again later.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct VideoId([u8; 11]);

impl VideoId {
    fn parse(id: &str) -> Option<Self> {
        let bytes: [u8; 11] = id.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            .then_some(Self(bytes))
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("video IDs contain only ASCII")
    }
}

pub(super) fn video_id(raw: &str) -> Option<VideoId> {
    if raw.starts_with(model::player::ROOT) {
        let model::player::Target::YouTube(id) = model::player::local(raw)? else {
            return None;
        };
        return VideoId::parse(&id);
    }
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().strip_suffix('/').unwrap_or(url.path());
    match url.host_str()? {
        "youtu.be" | "www.youtu.be" => VideoId::parse(path.strip_prefix('/')?),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => match path {
            "/watch" | "/watch_popup" => watch_id(&url),
            "/attribution_link" => {
                let mut destinations = url.query_pairs().filter(|(key, _)| key == "u");
                let (_, destination) = destinations.next()?;
                // Resolve only local watch links without following a redirect.
                if destinations.next().is_some() || !destination.starts_with("/watch?") {
                    return None;
                }
                watch_id(&url.join(&destination).ok()?)
            }
            _ => VideoId::parse(
                ["/shorts/", "/live/", "/embed/", "/v/"]
                    .into_iter()
                    .find_map(|prefix| path.strip_prefix(prefix))?,
            ),
        },
        "youtube-nocookie.com" | "www.youtube-nocookie.com" => {
            VideoId::parse(path.strip_prefix("/embed/")?)
        }
        _ => None,
    }
}

fn watch_id(url: &Url) -> Option<VideoId> {
    let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
    let (_, first) = ids.next()?;
    if ids.next().is_some() {
        return None;
    }
    VideoId::parse(&first)
}

enum Failure {
    Unavailable(&'static str),
    RetryAfter(Duration),
}

impl From<&'static str> for Failure {
    fn from(message: &'static str) -> Self {
        Self::Unavailable(message)
    }
}

#[derive(Clone, Copy)]
struct Counts {
    dislikes: u64,
    likes: Option<u64>,
}

impl Counts {
    fn dislike_share_tenths(self) -> Option<u128> {
        let dislikes = u128::from(self.dislikes);
        let total = dislikes + u128::from(self.likes?);
        (dislikes * 1_000 + total / 2).checked_div(total)
    }
}

#[derive(Clone, Copy)]
enum EstimateOutcome {
    Available(Counts),
    NoEstimate,
}

type Reply = Result<EstimateOutcome, Failure>;

enum PendingResult {
    Request(Receiver<Reply>),
    Cached(EstimateOutcome),
}

struct Pending {
    owner: HWND,
    window: u64,
    video: VideoId,
    result: PendingResult,
}

#[derive(Clone, Copy)]
struct RecentLookup {
    owner: HWND,
    window: u64,
    video: VideoId,
    outcome: EstimateOutcome,
    recorded: Instant,
}

struct Lookup {
    confirming: bool,
    pending: Option<Pending>,
    retry_at: Option<Instant>,
    recent: Option<RecentLookup>,
}

thread_local! {
    static LOOKUP: RefCell<Lookup> = const {
        RefCell::new(Lookup { confirming: false, pending: None, retry_at: None, recent: None })
    };
}

pub(super) fn open(owner: HWND, window: u64, url: &str) {
    let Some(video) = video_id(url) else {
        dialog::info(
            owner,
            TITLE,
            "Open a YouTube video to look up its estimated dislikes.",
        );
        return;
    };
    let should_confirm = LOOKUP.with(|lookup| {
        let mut lookup = lookup.borrow_mut();
        if let Some(pending) = &lookup.pending {
            if pending.window == window && pending.owner == owner && pending.video == video {
                return Err(format!(
                    "Looking up estimated dislikes for {}. The result will appear in this window.",
                    video.as_str()
                ));
            }
            return Err(
                "Another dislike lookup is in progress. Try again when it finishes.".into(),
            );
        }
        if lookup.confirming {
            return Err("A dislike lookup is waiting for confirmation.".into());
        }
        if lookup.recent.is_some_and(|recent| {
            let lifetime = match recent.outcome {
                EstimateOutcome::Available(_) => ESTIMATE_LIFETIME,
                EstimateOutcome::NoEstimate => NO_ESTIMATE_LIFETIME,
            };
            recent.recorded.elapsed() >= lifetime
        }) {
            lookup.recent = None;
        }
        // Reuse the last known result only within its requesting window.
        if let Some(recent) = lookup.recent.filter(|recent| {
            recent.window == window && recent.owner == owner && recent.video == video
        }) {
            lookup.pending = Some(Pending {
                owner,
                window,
                video,
                result: PendingResult::Cached(recent.outcome),
            });
            return Ok(false);
        }
        if let Some(remaining) = lookup
            .retry_at
            .and_then(|deadline| deadline.checked_duration_since(Instant::now()))
        {
            return Err(retry_message(remaining));
        }
        lookup.retry_at = None;
        lookup.confirming = true;
        Ok(true)
    });
    match should_confirm {
        Ok(true) => {}
        Ok(false) => return,
        Err(message) => {
            dialog::info(owner, TITLE, &message);
            return;
        }
    }

    let id = video.as_str();
    let consent = format!(
        "Send the YouTube video ID {id} to Return YouTube Dislike (returnyoutubedislikeapi.com) to look up its estimated \
         dislike count? The service receives the video ID and your network IP address. This lookup is read-only. \
         The result will appear in this window after the lookup."
    );
    let confirmed = dialog::confirm(owner, TITLE, &consent);
    LOOKUP.with(|lookup| lookup.borrow_mut().confirming = false);
    if !confirmed {
        return;
    }

    let (sender, result) = mpsc::sync_channel(1);
    if thread::Builder::new()
        .name("dislike-lookup".into())
        .spawn(move || {
            let _ = sender.send(fetch(video));
        })
        .is_err()
    {
        dialog::info(owner, TITLE, START_FAILED);
        return;
    }
    LOOKUP.with(|lookup| {
        lookup.borrow_mut().pending = Some(Pending {
            owner,
            window,
            video,
            result: PendingResult::Request(result),
        });
    });
}

impl App {
    pub(super) fn poll_dislike_lookup(&mut self) {
        let completed = LOOKUP.with(|lookup| {
            let mut lookup = lookup.borrow_mut();
            let (reply, from_cache) = match &lookup.pending.as_ref()?.result {
                PendingResult::Cached(outcome) => (Ok(*outcome), true),
                PendingResult::Request(result) => {
                    let reply = match result.try_recv() {
                        Ok(reply) => reply,
                        Err(TryRecvError::Empty) => return None,
                        Err(TryRecvError::Disconnected) => {
                            Err("The dislike lookup stopped unexpectedly.".into())
                        }
                    };
                    (reply, false)
                }
            };
            if let Err(Failure::RetryAfter(delay)) = &reply {
                lookup.retry_at = Instant::now().checked_add(*delay);
            }
            Some((lookup.pending.take()?, reply, from_cache))
        });
        let Some((request, reply, from_cache)) = completed else {
            return;
        };
        if self.closing.is_some()
            || self
                .frames
                .get(&request.window)
                .is_none_or(|frame| frame.hwnd != request.owner)
        {
            return;
        }
        if let (false, Ok(outcome)) = (from_cache, &reply) {
            LOOKUP.with(|lookup| {
                lookup.borrow_mut().recent = Some(RecentLookup {
                    owner: request.owner,
                    window: request.window,
                    video: request.video,
                    outcome: *outcome,
                    recorded: Instant::now(),
                });
            });
        }
        if !show_result(request.owner, request.video.as_str(), reply, from_cache) {
            return;
        }

        // Keep the project page in the requesting Astra profile, including private windows.
        self.popup.hide();
        if self
            .state
            .session
            .new_tab(request.window, PROJECT.into(), true)
            == 0
        {
            dialog::info(request.owner, TITLE, "Could not open a new tab.");
            return;
        }
        self.dirty = true;
        if let Err(error) = self.sync() {
            dialog::info(request.owner, TITLE, &error);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

// Only an explicit visit action opens the project page.
fn show_result(owner: HWND, video: &str, reply: Reply, from_cache: bool) -> bool {
    let counts = match reply {
        Ok(EstimateOutcome::Available(counts)) => counts,
        Ok(EstimateOutcome::NoEstimate) => {
            let message = if from_cache {
                "A recent lookup in this window found no estimate for this video."
            } else {
                NO_ESTIMATE
            };
            dialog::info(owner, TITLE, message);
            return false;
        }
        Err(Failure::Unavailable(message)) => {
            dialog::info(owner, TITLE, message);
            return false;
        }
        Err(Failure::RetryAfter(delay)) => {
            dialog::info(owner, TITLE, &retry_message(delay));
            return false;
        }
    };
    let heading = format!("{} estimated dislikes", grouped_count(counts.dislikes));
    let mut detail = format!("YouTube video {video}\nEstimate provided by Return YouTube Dislike.");
    if from_cache {
        detail.push_str("\nFrom a recent lookup in this window.");
    }
    if let Some(likes) = counts.likes {
        detail.push_str(&format!(
            "\nLikes reported by the service · {}",
            grouped_count(likes)
        ));
    }
    if let Some(share) = counts.dislike_share_tenths() {
        detail.push_str(&format!(
            "\nEstimated dislike share · {}.{}% of votes",
            share / 10,
            share % 10
        ));
    }
    let heading_wide = wide(&heading);
    let detail_wide = wide(&detail);
    let project = TASKDIALOG_BUTTON {
        nButtonID: 100,
        pszButtonText: w!("Visit returnyoutubedislike.com"),
    };
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: w!("Return YouTube Dislike"),
        pszMainInstruction: heading_wide.as_ptr(),
        pszContent: detail_wide.as_ptr(),
        cButtons: 1,
        pButtons: &project,
        nDefaultButton: IDCLOSE,
        ..TASKDIALOGCONFIG::default()
    };
    let mut selected = IDCLOSE;
    let status = unsafe { TaskDialogIndirect(&config, &mut selected, null_mut(), null_mut()) };
    if status < 0 {
        let message = format!("{heading}\n\n{detail}\n\nOpen {PROJECT} in a new Astra tab?");
        dialog::confirm(owner, TITLE, &message)
    } else {
        selected == project.nButtonID
    }
}

fn grouped_count(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

fn retry_message(remaining: Duration) -> String {
    let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
    format!("Return YouTube Dislike requests are paused. Try again in {seconds} seconds.")
}

struct Handle(NonNull<c_void>);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        NonNull::new(raw).map(Self).ok_or_else(network_error)
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn set_option(&self, option: u32, value: u32) -> Result<(), &'static str> {
        let value_ptr = (&value as *const u32).cast();
        if unsafe { WinHttpSetOption(self.raw(), option, value_ptr, size_of::<u32>() as u32) } == 0
        {
            return Err(START_FAILED);
        }
        Ok(())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

fn network_error() -> &'static str {
    match unsafe { GetLastError() } {
        ERROR_WINHTTP_TIMEOUT => TIMED_OUT,
        ERROR_WINHTTP_SECURE_FAILURE => {
            "Could not verify the secure connection to Return YouTube Dislike."
        }
        _ => "Could not reach Return YouTube Dislike. Check your connection and try again.",
    }
}

fn fetch(video: VideoId) -> Reply {
    let video = video.as_str();
    let started = Instant::now();
    let target = wide(&format!("/votes?videoId={video}"));
    let types = [w!("application/json"), null()];
    let session = Handle::new(unsafe {
        WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    if unsafe { WinHttpSetTimeouts(session.raw(), 3_000, 4_000, 4_000, 5_000) } == 0 {
        return Err(network_error().into());
    }
    session.set_option(WINHTTP_OPTION_CONNECT_RETRIES, 1)?;
    session.set_option(
        WINHTTP_OPTION_DISABLE_PROXY_AUTH_SCHEMES,
        WINHTTP_PROXY_DISABLE_SCHEME_BASIC
            | WINHTTP_PROXY_DISABLE_SCHEME_DIGEST
            | WINHTTP_PROXY_DISABLE_SCHEME_NTLM
            | WINHTTP_PROXY_DISABLE_SCHEME_KERBEROS
            | WINHTTP_PROXY_DISABLE_SCHEME_NEGOTIATE,
    )?;
    let connection = Handle::new(unsafe {
        WinHttpConnect(
            session.raw(),
            w!("returnyoutubedislikeapi.com"),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    let request = Handle::new(unsafe {
        WinHttpOpenRequest(
            connection.raw(),
            w!("GET"),
            target.as_ptr(),
            null(),
            null(),
            types.as_ptr(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    request.set_option(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_AUTHENTICATION
            | WINHTTP_DISABLE_COOKIES
            | WINHTTP_DISABLE_REDIRECTS
            | WINHTTP_DISABLE_KEEP_ALIVE,
    )?;
    request.set_option(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    request.set_option(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16 * 1024)?;

    if started.elapsed() >= REQUEST_BUDGET {
        return Err(TIMED_OUT.into());
    }
    if unsafe { WinHttpSendRequest(request.raw(), null(), 0, null(), 0, 0, 0) } == 0 {
        return Err(network_error().into());
    }
    if started.elapsed() >= REQUEST_BUDGET {
        return Err(TIMED_OUT.into());
    }
    if unsafe { WinHttpReceiveResponse(request.raw(), null_mut()) } == 0 {
        return Err(network_error().into());
    }
    if started.elapsed() >= REQUEST_BUDGET {
        return Err(TIMED_OUT.into());
    }
    match status_code(&request)? {
        200 => read_estimate(&request, video, started),
        204 | 404 | 410 => Ok(EstimateOutcome::NoEstimate),
        429 => Err(Failure::RetryAfter(
            retry_delay(&request)
                .unwrap_or_default()
                .max(RATE_LIMIT_BACKOFF),
        )),
        503 => Err(retry_delay(&request).map_or(SERVICE_UNAVAILABLE.into(), Failure::RetryAfter)),
        500..=502 | 504..=599 => Err(SERVICE_UNAVAILABLE.into()),
        _ => Err("Return YouTube Dislike could not complete the lookup. Try again later.".into()),
    }
}

fn status_code(request: &Handle) -> Result<u32, &'static str> {
    let mut code = 0u32;
    let mut size = size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut code as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    } == 0
    {
        return Err(BAD_RESPONSE);
    }
    Ok(code)
}

fn retry_delay(request: &Handle) -> Option<Duration> {
    let mut seconds = 0u32;
    let mut size = size_of::<u32>() as u32;
    let supplied = unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_RETRY_AFTER | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut seconds as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    } != 0;
    (supplied && seconds > 0).then_some(Duration::from_secs(u64::from(seconds)))
}

#[derive(Deserialize)]
struct Estimate<'a> {
    id: &'a str,
    dislikes: Option<u64>,
    likes: Option<u64>,
    deleted: bool,
}

fn read_estimate(request: &Handle, video: &str, started: Instant) -> Reply {
    let mut small = [0; SMALL_BODY + 1];
    let length = read_body(request, &mut small, 0, started)?;
    if length <= SMALL_BODY {
        return parse_estimate(&small[..length], video);
    }

    // The extra byte distinguishes a body at the limit from a truncated one.
    let mut body = vec![0; MAX_BODY + 1];
    body[..length].copy_from_slice(&small);
    let length = read_body(request, &mut body, length, started)?;
    if length > MAX_BODY {
        return Err(BAD_RESPONSE.into());
    }
    parse_estimate(&body[..length], video)
}

fn read_body(
    request: &Handle,
    body: &mut [u8],
    mut length: usize,
    started: Instant,
) -> Result<usize, &'static str> {
    while length < body.len() {
        if started.elapsed() >= REQUEST_BUDGET {
            return Err(TIMED_OUT);
        }
        let mut read = 0;
        if unsafe {
            WinHttpReadData(
                request.raw(),
                body[length..].as_mut_ptr().cast(),
                (body.len() - length) as u32,
                &mut read,
            )
        } == 0
        {
            return Err(network_error());
        }
        if started.elapsed() >= REQUEST_BUDGET {
            return Err(TIMED_OUT);
        }
        if read == 0 {
            break;
        }
        length += read as usize;
    }
    Ok(length)
}

fn parse_estimate(body: &[u8], video: &str) -> Reply {
    let estimate: Estimate<'_> = serde_json::from_slice(body).map_err(|_| BAD_RESPONSE)?;
    if estimate.id != video {
        return Err(BAD_RESPONSE.into());
    }
    if estimate.deleted {
        return Ok(EstimateOutcome::NoEstimate);
    }
    Ok(EstimateOutcome::Available(Counts {
        dislikes: estimate.dislikes.ok_or(BAD_RESPONSE)?,
        likes: estimate.likes,
    }))
}

#[cfg(test)]
mod tests {
    use super::{parse_estimate, video_id, Counts, EstimateOutcome};

    #[test]
    fn estimates_show_a_rounded_dislike_share_for_known_votes() {
        let share = |likes, dislikes| Counts { dislikes, likes }.dislike_share_tenths();
        assert_eq!(share(Some(2), 1), Some(333));
        assert_eq!(share(Some(0), 1), Some(1_000));
        assert_eq!(share(Some(u64::MAX), u64::MAX), Some(500));
        assert_eq!(share(Some(0), 0), None);
        assert_eq!(share(None, 8), None);
    }

    #[test]
    fn lightweight_youtube_and_watch_urls_share_an_estimate_key() {
        let id = "8aGhZQkoFbQ";
        let local = format!("{}youtube/{id}", model::player::ROOT);
        let watch = format!("https://www.youtube.com/watch?v={id}");
        assert!(video_id(&local).is_some());
        assert!(video_id(&local) == video_id(&watch));
        assert!(video_id(&format!("{local}?v={id}")).is_none());
        assert!(video_id(&format!("{}twitch/monstercat", model::player::ROOT)).is_none());
    }

    #[test]
    fn estimates_reject_mismatched_ids_and_handle_deleted_records() {
        let body = br#"{"id":"8aGhZQkoFbQ","deleted":true}"#;
        assert!(matches!(
            parse_estimate(body, "8aGhZQkoFbQ"),
            Ok(EstimateOutcome::NoEstimate)
        ));
        assert!(parse_estimate(body, "dQw4w9WgXcQ").is_err());
        let incomplete = br#"{"id":"8aGhZQkoFbQ","deleted":false}"#;
        assert!(parse_estimate(incomplete, "8aGhZQkoFbQ").is_err());
    }
}
