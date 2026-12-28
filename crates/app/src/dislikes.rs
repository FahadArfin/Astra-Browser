//! A per-video, read-only lookup against the public Return YouTube Dislike API.
use super::App;
mod provider;

use std::{
    cell::RefCell,
    mem::size_of,
    ptr::null_mut,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use ui::dialog;
use url::Url;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        UI::Controls::{
            TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CLOSE_BUTTON,
            TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW,
        },
        UI::WindowsAndMessaging::IDCLOSE,
    },
};

const TITLE: &str = "Return YouTube Dislike";
const PROJECT: &str = "https://www.returnyoutubedislike.com/";
const CACHE_SIZE: usize = 4;
const ESTIMATE_LIFETIME: Duration = Duration::from_secs(120);
const NO_ESTIMATE_LIFETIME: Duration = Duration::from_secs(30);
const START_FAILED: &str = "Astra could not start the dislike lookup.";
const NO_ESTIMATE: &str = "Return YouTube Dislike has no estimate for this video.";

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
    Cached(CachedEstimate),
}

struct Pending {
    owner: HWND,
    window: u64,
    video: VideoId,
    result: PendingResult,
}

#[derive(Clone, Copy)]
struct CachedEstimate {
    video: VideoId,
    outcome: EstimateOutcome,
    recorded: Instant,
}

impl CachedEstimate {
    fn is_fresh(self, now: Instant) -> bool {
        let lifetime = match self.outcome {
            EstimateOutcome::Available(_) => ESTIMATE_LIFETIME,
            EstimateOutcome::NoEstimate => NO_ESTIMATE_LIFETIME,
        };
        now.saturating_duration_since(self.recorded) < lifetime
    }
}

// Each Frame owns its cache. It allocates only after receiving a provider result
// and drops the entries when its window closes, including in private browsing.
#[derive(Default)]
pub(super) struct Cache(RefCell<Vec<CachedEstimate>>);

impl Cache {
    fn find(&self, video: VideoId, now: Instant) -> Option<CachedEstimate> {
        let mut entries = self.0.borrow_mut();
        entries.retain(|entry| entry.is_fresh(now));
        entries.iter().copied().find(|entry| entry.video == video)
    }

    fn remember(&mut self, video: VideoId, outcome: EstimateOutcome, now: Instant) {
        let entries = self.0.get_mut();
        entries.retain(|entry| entry.video != video && entry.is_fresh(now));
        if entries.capacity() == 0 {
            entries.reserve_exact(CACHE_SIZE);
        }
        if entries.len() == CACHE_SIZE {
            entries.remove(0);
        }
        entries.push(CachedEstimate {
            video,
            outcome,
            recorded: now,
        });
    }
}

struct Lookup {
    confirming: bool,
    pending: Option<Pending>,
    retry_at: Option<Instant>,
}

thread_local! {
    static LOOKUP: RefCell<Lookup> = const {
        RefCell::new(Lookup { confirming: false, pending: None, retry_at: None })
    };
}

pub(super) fn open(owner: HWND, window: u64, video: VideoId, cache: &Cache) {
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
        let now = Instant::now();
        if let Some(estimate) = cache.find(video, now) {
            lookup.pending = Some(Pending {
                owner,
                window,
                video,
                result: PendingResult::Cached(estimate),
            });
            return Ok(false);
        }
        if let Some(remaining) = lookup
            .retry_at
            .and_then(|deadline| deadline.checked_duration_since(now))
            .filter(|remaining| !remaining.is_zero())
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
            let _ = sender.send(provider::fetch(video));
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
            let (reply, cached_age) = match &lookup.pending.as_ref()?.result {
                PendingResult::Cached(estimate) => {
                    (Ok(estimate.outcome), Some(estimate.recorded.elapsed()))
                }
                PendingResult::Request(result) => {
                    let reply = match result.try_recv() {
                        Ok(reply) => reply,
                        Err(TryRecvError::Empty) => return None,
                        Err(TryRecvError::Disconnected) => {
                            Err("The dislike lookup stopped unexpectedly.".into())
                        }
                    };
                    (reply, None)
                }
            };
            if let Err(Failure::RetryAfter(delay)) = &reply {
                lookup.retry_at = Instant::now().checked_add(*delay);
            }
            Some((lookup.pending.take()?, reply, cached_age))
        });
        let Some((request, reply, cached_age)) = completed else {
            return;
        };
        if self.closing.is_some() {
            return;
        }
        let Some(frame) = self
            .frames
            .get_mut(&request.window)
            .filter(|frame| frame.hwnd == request.owner)
        else {
            return;
        };
        if let (None, Ok(outcome)) = (cached_age, &reply) {
            frame
                .dislike_cache
                .remember(request.video, *outcome, Instant::now());
        }
        if !show_result(request.owner, request.video.as_str(), reply, cached_age) {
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
fn show_result(owner: HWND, video: &str, reply: Reply, cached_age: Option<Duration>) -> bool {
    let counts = match reply {
        Ok(EstimateOutcome::Available(counts)) => counts,
        Ok(EstimateOutcome::NoEstimate) => {
            let detail = estimate_detail(video, cached_age);
            dialog::info(owner, TITLE, &format!("{NO_ESTIMATE}\n\n{detail}"));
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
    let mut detail = estimate_detail(video, cached_age);
    detail.push_str("\nCounts are estimates from Return YouTube Dislike.");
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

fn estimate_detail(video: &str, cached_age: Option<Duration>) -> String {
    let mut detail = format!("YouTube video {video}");
    if let Some(age) = cached_age {
        let seconds = age.as_secs();
        let timing = match seconds {
            0 => "less than a second ago".into(),
            1 => "1 second ago".into(),
            _ => format!("{seconds} seconds ago"),
        };
        detail.push_str(&format!("\nResponse fetched for this window {timing}."));
    }
    detail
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

#[cfg(test)]
mod tests {
    use super::*;

    fn video(number: u8) -> VideoId {
        VideoId::parse(&format!("video{number:06}")).unwrap()
    }

    fn estimate() -> EstimateOutcome {
        EstimateOutcome::Available(Counts {
            dislikes: 4,
            likes: Some(16),
        })
    }

    #[test]
    fn alternating_videos_reuse_results_only_in_the_requesting_window() {
        let mut first_window = Cache::default();
        let second_window = Cache::default();
        let now = Instant::now();
        first_window.remember(video(1), estimate(), now);
        first_window.remember(video(2), EstimateOutcome::NoEstimate, now);

        let later = now + Duration::from_secs(10);
        let saved = first_window.find(video(1), later).unwrap();
        assert!(matches!(saved.outcome, EstimateOutcome::Available(_)));
        assert_eq!(saved.recorded, now);
        assert!(matches!(
            first_window.find(video(2), later).unwrap().outcome,
            EstimateOutcome::NoEstimate
        ));
        assert!(second_window.find(video(1), later).is_none());
        assert!(second_window.find(video(2), later).is_none());

        assert!(first_window
            .find(video(2), now + NO_ESTIMATE_LIFETIME)
            .is_none());
        assert!(first_window
            .find(video(1), now + NO_ESTIMATE_LIFETIME)
            .is_some());
        assert!(first_window
            .find(video(1), now + ESTIMATE_LIFETIME)
            .is_none());
    }

    #[test]
    fn full_windows_evict_the_oldest_estimate_and_replace_the_same_video() {
        let mut cache = Cache::default();
        let now = Instant::now();
        for number in 0..CACHE_SIZE as u8 {
            cache.remember(video(number), estimate(), now);
        }
        cache.remember(video(0), EstimateOutcome::NoEstimate, now);
        cache.remember(video(CACHE_SIZE as u8), estimate(), now);

        assert!(matches!(
            cache.find(video(0), now).unwrap().outcome,
            EstimateOutcome::NoEstimate
        ));
        assert!(cache.find(video(1), now).is_none());
        assert!(cache.find(video(CACHE_SIZE as u8), now).is_some());
        assert_eq!(cache.0.borrow().len(), CACHE_SIZE);
    }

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
}
