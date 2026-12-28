//! On-demand SponsorBlock lookup and explicitly selected YouTube seeks.
use super::{queue, Msg};
use engine::DocumentStamp;
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{
    cell::Cell,
    ffi::c_void,
    io::{self, BufReader, Read},
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use ui::dialog;
use url::Url;
use webview2_com::{
    take_pwstr, ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{Interface, HSTRING, PWSTR};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        Networking::WinHttp::*,
        Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
    },
};

const TITLE: &str = "SponsorBlock segments";
const BROKEN_RESPONSE: &str = "SponsorBlock returned an invalid or oversized response.";
const NETWORK_ERROR: &str = "Could not complete the secure connection to SponsorBlock.";
const PAGE_CHANGED: &str = "The YouTube video changed. Open SponsorBlock segments again.";
const PLAYER_UNAVAILABLE: &str = "Wait for the main video to load and finish any ads. This control requires a seekable recording.";
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SEGMENTS: usize = 128;
const DEADLINE: usize = 1;
const LOOKUP_DONE: u32 = WM_APP + 1;
const SEEK_DONE: u32 = WM_APP + 2;
const STATUS: i32 = 101;
const SEGMENTS: i32 = 102;
const SKIP_CURRENT: i32 = 103;
const NO_CURRENT_SEGMENT: LPARAM = 4;
const CURRENT_JUMP_ROW: LPARAM = 5;
// DWLP_USER follows the dialog result and procedure pointers.
const DIALOG_STATE: i32 = 2 * size_of::<isize>() as i32;
static LOOKUP_ACTIVE: AtomicBool = AtomicBool::new(false);
static NEXT_LOOKUP: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static PANEL: Cell<HWND> = const { Cell::new(null_mut()) };
    static CONFIRMING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Deserialize)]
struct BucketEntry {
    #[serde(rename = "videoID")]
    video_id: String,
    #[serde(deserialize_with = "bounded_segments")]
    segments: Vec<Segment>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Segment {
    segment: [f64; 2],
    category: Category,
    action_type: SegmentAction,
    video_duration: Option<f64>,
}

impl Segment {
    fn timing(&self) -> (f64, f64, Option<f64>) {
        let [start, end] = self.segment;
        (start, end, self.video_duration)
    }

    fn is_displayable(&self) -> bool {
        let [start, end] = self.segment;
        self.category.label().is_some()
            && matches!(self.action_type, SegmentAction::Skip)
            && start.is_finite()
            && end.is_finite()
            && start >= 0.0
            && end > start
            && end <= 7.0 * 24.0 * 60.0 * 60.0
            && self.video_duration.is_none_or(f64::is_finite)
    }

    fn timeline_order(&self, other: &Self) -> std::cmp::Ordering {
        self.segment
            .partial_cmp(&other.segment)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| self.category.cmp(&other.category))
            .then_with(|| {
                self.video_duration
                    .partial_cmp(&other.video_duration)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }
}

fn bounded_segments<'de, D: Deserializer<'de>>(decoder: D) -> Result<Vec<Segment>, D::Error> {
    struct SegmentList;

    impl<'de> Visitor<'de> for SegmentList {
        type Value = Vec<Segment>;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("a list of SponsorBlock segments")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
            let mut segments: Vec<Segment> = Vec::new();
            while let Some(segment) = entries.next_element::<Segment>()? {
                if !segment.is_displayable() {
                    continue;
                }
                // Keep the earliest unique rows without allocating for an
                // entire remote list, including on unrelated prefix matches.
                let Err(index) = segments.binary_search_by(|row| row.timeline_order(&segment))
                else {
                    continue;
                };
                if index == MAX_SEGMENTS {
                    continue;
                }
                if segments.len() == MAX_SEGMENTS {
                    segments.pop();
                }
                segments.insert(index, segment);
            }
            Ok(segments)
        }
    }

    decoder.deserialize_seq(SegmentList)
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Category {
    Sponsor,
    Selfpromo,
    Interaction,
    Intro,
    Outro,
    Preview,
    Filler,
    MusicOfftopic,
    #[serde(other)]
    Other,
}

impl Category {
    fn label(self) -> Option<&'static str> {
        Some(match self {
            Self::Sponsor => "Sponsor",
            Self::Selfpromo => "Self-promotion",
            Self::Interaction => "Interaction reminder",
            Self::Intro => "Intermission or intro",
            Self::Outro => "End credits",
            Self::Preview => "Preview or recap",
            Self::Filler => "Filler",
            Self::MusicOfftopic => "Non-music section",
            Self::Other => return None,
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SegmentAction {
    Skip,
    #[serde(other)]
    Other,
}

#[derive(Clone, PartialEq, Eq)]
struct Video {
    id: String,
    page: VideoPage,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum VideoPage {
    Watch,
    Shorts,
    Live,
    Embed,
    Lightweight,
}

fn youtube_video(source: &str) -> Option<Video> {
    let url = Url::parse(source).ok()?;
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("www.youtube.com" | "youtube.com"))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let (id, page) = if url.path() == "/watch" {
        let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
        let (_, id) = ids.next()?;
        if ids.next().is_some() {
            return None;
        }
        (id, VideoPage::Watch)
    } else {
        let (route, id) = url.path().strip_prefix('/')?.split_once('/')?;
        let page = match route {
            "shorts" => VideoPage::Shorts,
            "live" => VideoPage::Live,
            "embed" => VideoPage::Embed,
            _ => return None,
        };
        (id.into(), page)
    };
    (id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| Video {
        id: id.into_owned(),
        page,
    })
}

fn current_video(core: &ICoreWebView2) -> Option<Video> {
    let mut raw = PWSTR::null();
    // SAFETY: Source writes the current top-level URL to a COM-owned string.
    unsafe { core.Source(&mut raw) }.ok()?;
    let source = take_pwstr(raw);
    if let Some(model::player::Target::YouTube(id)) = model::player::local(&source) {
        return Some(Video {
            id,
            page: VideoPage::Lightweight,
        });
    }
    youtube_video(&source)
}

pub(super) fn available(core: &ICoreWebView2) -> bool {
    current_video(core).is_some()
}

pub(super) fn open(hwnd: HWND, core: &ICoreWebView2, document: DocumentStamp) {
    let Some(video) = current_video(core).filter(|_| document.is_current()) else {
        dialog::info(
            hwnd,
            TITLE,
            "Open a supported YouTube video to look up segments.",
        );
        return;
    };
    let existing = PANEL.get();
    if !existing.is_null() {
        let reuse = unsafe {
            panel_state(existing).as_ref().is_some_and(|state| {
                state.receiver.is_some()
                    || (!state.segments.is_empty()
                        && state.core.as_raw() == core.as_raw()
                        && state.document.is_current()
                        && state.video == video)
            })
        };
        if reuse {
            unsafe { SetForegroundWindow(existing) };
            return;
        }
    }
    if CONFIRMING.replace(true) {
        return;
    }
    let approved = dialog::confirm(
        hwnd,
        "Look up SponsorBlock segments?",
        "Astra will send a four-character hash prefix of this video’s ID to https://sponsor.ajay.app. SponsorBlock also receives your network IP address. You choose which segment to jump past.\n\nCommunity data from SponsorBlock is licensed under CC BY-NC-SA 4.0. Use this lookup for personal, noncommercial purposes.",
    );
    CONFIRMING.set(false);
    if !approved {
        return;
    }
    if !document.is_current() || current_video(core).as_ref() != Some(&video) {
        dialog::info(hwnd, TITLE, PAGE_CHANGED);
        return;
    }
    if !existing.is_null() && PANEL.get() == existing {
        unsafe { DestroyWindow(existing) };
    }
    if let Err(reason) = lookup(hwnd, core.clone(), document, video) {
        dialog::info(hwnd, TITLE, reason);
    }
}

fn timestamp(seconds: f64) -> String {
    let centiseconds = (seconds * 100.0).round() as u64;
    let elapsed = centiseconds / 100;
    format!(
        "{}:{:02}.{:02}",
        elapsed / 60,
        elapsed % 60,
        centiseconds % 100
    )
}

#[derive(Clone, Copy)]
enum JumpTarget {
    Selected(Segment),
    Current,
}

fn seek(
    hwnd: HWND,
    token: usize,
    core: &ICoreWebView2,
    document: &DocumentStamp,
    video: &Video,
    target: JumpTarget,
) {
    if PANEL.get() != hwnd {
        return;
    }
    let Some(state) = (unsafe { panel_state(hwnd).as_ref() }).filter(|state| state.token == token)
    else {
        return;
    };
    let timings: Vec<_> = match target {
        JumpTarget::Selected(segment) => vec![segment.timing()],
        JumpTarget::Current => state.segments.iter().map(Segment::timing).collect(),
    };
    if !document.is_current() || current_video(core).as_ref() != Some(video) {
        unsafe { PostMessageW(hwnd, SEEK_DONE, token, 2) };
        return;
    }
    // The dynamic inputs are a validated video ID, a supported route and timestamps.
    // Recheck the page and player in the same script that performs the seek.
    let Ok(args) = serde_json::to_string(&(
        &video.id,
        video.page,
        matches!(target, JumpTarget::Current),
        timings,
    )) else {
        unsafe { PostMessageW(hwnd, SEEK_DONE, token, 0) };
        return;
    };
    let script = HSTRING::from(format!("({SEEK_SCRIPT})(...{args})"));
    let callback = ExecuteScriptCompletedHandler::create(Box::new(move |status, body| {
        let outcome = status.ok().and_then(|_| body.parse::<LPARAM>().ok());
        unsafe { PostMessageW(hwnd, SEEK_DONE, token, outcome.unwrap_or_default()) };
        Ok(())
    }));
    let result = if video.page == VideoPage::Lightweight {
        engine::player_frame::execute(core, &script, &callback)
    } else {
        unsafe { core.ExecuteScript(&script, &callback) }
    };
    if result.is_err() {
        unsafe { PostMessageW(hwnd, SEEK_DONE, token, 0) };
    }
}

const SEEK_SCRIPT: &str = r#"(id, page, current, timings) => {
    const allowed = ['https://youtube.com', 'https://www.youtube.com'];
    const lightweight = page === 'lightweight';
    // The native frame dispatcher verifies the exact embed URL and its Astra
    // parent. Reject a top-level execution if the frame route is unavailable.
    if ((window !== window.top) !== lightweight || !allowed.includes(location.origin)) return 2;
    if (page === 'watch') {
        const ids = new URLSearchParams(location.search).getAll('v');
        if (location.pathname !== '/watch' || ids.length !== 1 || ids[0] !== id) return 2;
    } else if (location.pathname !== `/${lightweight ? 'embed' : page}/${id}`) {
        return 2;
    }
    const shorts = page === 'shorts';
    const activeShorts = shorts ? document.querySelectorAll('ytd-reel-video-renderer[is-active]') : null;
    if (shorts && activeShorts.length !== 1) return 0;
    const player = shorts ? activeShorts[0].querySelector('#movie_player, #shorts-player.html5-video-player') :
        document.querySelector('#movie_player');
    const container = shorts ? activeShorts[0] : player?.closest('ytd-watch-flexy');
    const video = player?.querySelector('video.html5-main-video');
    if (!(video instanceof HTMLVideoElement) || video.readyState < 1 || video.error ||
        video.mediaKeys || !Number.isFinite(video.duration) || video.duration <= 0 ||
        player.matches('.ad-showing, .ad-interrupting, .ytp-live') ||
        container?.hasAttribute('is-live')) return 0;
    const playerId = player.getVideoData?.()?.video_id;
    const containerId = container?.getAttribute('video-id');
    if ((playerId && playerId !== id) || (containerId && containerId !== id)) return 2;
    if (!playerId) return 0;
    const ranges = video.seekable;
    const now = video.currentTime;
    let active = false;
    let matchingDuration = false;
    let destination = -1;
    let row = -1;
    for (let i = 0; i < timings.length; ++i) {
        const [start, end, submittedDuration] = timings[i];
        if (current && !(start <= now && now < end)) continue;
        active = true;
        if (end > video.duration || (submittedDuration !== null && submittedDuration > 0 &&
            Math.abs(submittedDuration - video.duration) > 2.5)) continue;
        matchingDuration = true;
        if (end <= destination) continue;
        for (let range = 0; range < ranges.length; ++range) {
            if (ranges.start(range) <= end && end <= ranges.end(range)) {
                destination = end;
                row = i;
                break;
            }
        }
    }
    if (!active) return 4;
    if (!matchingDuration) return 3;
    if (row < 0) return 0;
    video.currentTime = destination;
    return current ? row + 5 : 1;
}"#;

type Reply = Result<Vec<Segment>, &'static str>;

struct Panel {
    core: ICoreWebView2,
    document: DocumentStamp,
    video: Video,
    token: usize,
    cancelled: Arc<AtomicBool>,
    receiver: Option<Receiver<Reply>>,
    segments: Vec<Segment>,
    seeking: bool,
}

unsafe fn panel_state(hwnd: HWND) -> *mut Panel {
    GetWindowLongPtrW(hwnd, DIALOG_STATE) as *mut Panel
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct LookupSlot;

impl Drop for LookupSlot {
    fn drop(&mut self) {
        LOOKUP_ACTIVE.store(false, Ordering::Release);
    }
}

fn lookup(
    owner: HWND,
    core: ICoreWebView2,
    document: DocumentStamp,
    video: Video,
) -> Result<(), &'static str> {
    if LOOKUP_ACTIVE.swap(true, Ordering::AcqRel) {
        return Err("A SponsorBlock lookup is already in progress.");
    }
    let slot = LookupSlot;
    let (sender, receiver) = mpsc::sync_channel(1);
    let token = NEXT_LOOKUP.fetch_add(1, Ordering::Relaxed);
    let cancelled = Arc::new(AtomicBool::new(false));
    let id = video.id.clone();
    let mut state = Some(Box::new(Panel {
        core,
        document,
        video,
        token,
        cancelled: Arc::clone(&cancelled),
        receiver: Some(receiver),
        segments: Vec::new(),
        seeking: false,
    }));
    let template = panel_template();
    // SAFETY: WM_INITDIALOG synchronously takes ownership of the state. The
    // DWORD-aligned template only needs to survive the creation call.
    let hwnd = unsafe {
        CreateDialogIndirectParamW(
            GetModuleHandleW(null()),
            template.as_ptr().cast(),
            owner,
            Some(panel_proc),
            &mut state as *mut Option<Box<Panel>> as LPARAM,
        )
    };
    if hwnd.is_null() {
        return Err("Could not open SponsorBlock segments.");
    }
    PANEL.set(hwnd);
    // One deadline covers a lost wakeup or a blocked WinHTTP call. There is no
    // periodic polling while the browser is playing the video or waiting.
    if unsafe { SetTimer(hwnd, DEADLINE, 15_000, None) } == 0 {
        unsafe { DestroyWindow(hwnd) };
        return Err("Could not start the SponsorBlock lookup.");
    }
    let address = hwnd as usize;
    if std::thread::Builder::new()
        .name("sponsorblock".into())
        .spawn(move || {
            let reply = fetch(&id, &cancelled);
            drop(slot);
            if sender.send(reply).is_ok() && !cancelled.load(Ordering::Acquire) {
                // The message carries only a token, and the owning UI validates
                // it before reading the channel, including if HWNDs are reused.
                unsafe { PostMessageW(address as HWND, LOOKUP_DONE, token, 0) };
            }
        })
        .is_err()
    {
        unsafe { DestroyWindow(hwnd) };
        return Err("Could not start the SponsorBlock lookup.");
    }
    unsafe { ShowWindow(hwnd, SW_SHOW) };
    Ok(())
}

pub(super) fn dialog_message(message: &MSG) -> bool {
    let hwnd = PANEL.get();
    // Only process keyboard input originating in the modeless panel.
    unsafe {
        (WM_KEYFIRST..=WM_KEYLAST).contains(&message.message)
            && !hwnd.is_null()
            && (message.hwnd == hwnd || IsChild(hwnd, message.hwnd) != 0)
            && IsDialogMessageW(hwnd, message) != 0
    }
}

fn panel_template() -> Vec<u32> {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_CENTER | DS_SETFONT) as u32;
    let mut words = vec![
        style as u16,
        (style >> 16) as u16,
        WS_EX_TOOLWINDOW as u16,
        0,
    ];
    // Standard DLGTEMPLATE followed by no menu, the standard dialog class,
    // window title and font. Child records begin on DWORD boundaries.
    words.extend([5, 0, 0, 350, 175, 0, 0]);
    words.extend(TITLE.encode_utf16().chain([0, 9]));
    words.extend("Segoe UI".encode_utf16().chain([0]));
    let mut item = |class: u16, id: i32, style: u32, bounds: [u16; 4], text: &str| {
        if !words.len().is_multiple_of(2) {
            words.push(0);
        }
        let style = WS_CHILD | WS_VISIBLE | style;
        words.extend([style as u16, (style >> 16) as u16, 0, 0]);
        words.extend(bounds);
        words.extend([id as u16, 0xffff, class]);
        words.extend(text.encode_utf16().chain([0, 0]));
    };
    item(
        0x82,
        STATUS,
        0,
        [12, 10, 326, 24],
        "Looking up SponsorBlock segments…",
    );
    item(
        0x83,
        SEGMENTS,
        WS_TABSTOP | WS_BORDER | WS_VSCROLL | WS_DISABLED | LBS_NOTIFY as u32,
        [12, 36, 326, 104],
        "",
    );
    item(
        0x80,
        SKIP_CURRENT,
        WS_TABSTOP | WS_DISABLED,
        [12, 150, 104, 16],
        "Skip current segment",
    );
    item(
        0x80,
        IDOK,
        WS_TABSTOP | WS_DISABLED,
        [212, 150, 68, 16],
        "Jump to end",
    );
    item(
        0x80,
        IDCANCEL,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        [286, 150, 52, 16],
        "Cancel",
    );
    words.push(0);
    words
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u32::from(pair[0]) | (u32::from(pair[1]) << 16))
        .collect()
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        let pending = &mut *(lp as *mut Option<Box<Panel>>);
        if let Some(state) = pending.take() {
            SetWindowLongPtrW(hwnd, DIALOG_STATE, Box::into_raw(state) as isize);
        }
        return 1;
    }
    let state = panel_state(hwnd);
    if state.is_null() {
        return 0;
    }
    match msg {
        LOOKUP_DONE if wp == (*state).token && !(*state).cancelled.load(Ordering::Acquire) => {
            finish_lookup(hwnd, &mut *state);
        }
        WM_TIMER if wp == DEADLINE && !(*state).cancelled.load(Ordering::Acquire) => {
            finish_lookup(hwnd, &mut *state);
        }
        SEEK_DONE if wp == (*state).token && (*state).seeking => {
            finish_seek(hwnd, &mut *state, lp);
        }
        WM_COMMAND if matches!(i32::from(wp as u16), IDOK | SKIP_CURRENT) && !(*state).seeking => {
            let state = &mut *state;
            let target = if i32::from(wp as u16) == SKIP_CURRENT {
                (!state.segments.is_empty()).then_some(JumpTarget::Current)
            } else {
                let selected = SendDlgItemMessageW(hwnd, SEGMENTS, LB_GETCURSEL, 0, 0);
                usize::try_from(selected)
                    .ok()
                    .and_then(|index| state.segments.get(index).copied())
                    .map(JumpTarget::Selected)
            };
            let Some(target) = target else {
                return 1;
            };
            let (token, core, document, video) = (
                state.token,
                state.core.clone(),
                state.document.clone(),
                state.video.clone(),
            );
            state.seeking = true;
            EnableWindow(GetDlgItem(hwnd, IDOK), 0);
            EnableWindow(GetDlgItem(hwnd, SKIP_CURRENT), 0);
            let status = match target {
                JumpTarget::Selected(_) => "Jumping to the segment end…",
                JumpTarget::Current => "Checking the current playback position…",
            };
            set_status(hwnd, status);
            queue(Msg::Exec(Box::new(move || {
                seek(hwnd, token, &core, &document, &video, target);
            })));
        }
        WM_COMMAND
            if i32::from(wp as u16) == SEGMENTS && (wp >> 16) as u16 == LBN_SELCHANGE as u16 =>
        {
            let selected = SendDlgItemMessageW(hwnd, SEGMENTS, LB_GETCURSEL, 0, 0);
            EnableWindow(
                GetDlgItem(hwnd, IDOK),
                i32::from(selected >= 0 && !(*state).seeking),
            );
        }
        WM_COMMAND if i32::from(wp as u16) == IDCANCEL => {
            DestroyWindow(hwnd);
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, DEADLINE);
            SetWindowLongPtrW(hwnd, DIALOG_STATE, 0);
            if PANEL.get() == hwnd {
                PANEL.set(null_mut());
            }
            drop(Box::from_raw(state));
            return 0;
        }
        _ => return 0,
    }
    1
}

fn reported_row(outcome: LPARAM, segment_count: usize) -> Option<usize> {
    let index = usize::try_from(outcome.checked_sub(CURRENT_JUMP_ROW)?).ok()?;
    (index < segment_count).then_some(index)
}

unsafe fn finish_seek(hwnd: HWND, state: &mut Panel, outcome: LPARAM) {
    state.seeking = false;
    let status = match outcome {
        1 => "Jumped to the segment end. Choose another segment or close this panel.",
        2 => {
            SendDlgItemMessageW(hwnd, SEGMENTS, LB_RESETCONTENT, 0, 0);
            state.segments = Vec::new();
            EnableWindow(GetDlgItem(hwnd, SEGMENTS), 0);
            PAGE_CHANGED
        }
        3 => "The segment timing does not match this version of the video.",
        NO_CURRENT_SEGMENT => "Playback is outside the listed SponsorBlock segments.",
        _ => match reported_row(outcome, state.segments.len()) {
            Some(row) => {
                SendDlgItemMessageW(hwnd, SEGMENTS, LB_SETCURSEL, row, 0);
                "Skipped the highlighted segment."
            }
            None => PLAYER_UNAVAILABLE,
        },
    };
    let selected = SendDlgItemMessageW(hwnd, SEGMENTS, LB_GETCURSEL, 0, 0);
    EnableWindow(GetDlgItem(hwnd, IDOK), i32::from(selected >= 0));
    EnableWindow(
        GetDlgItem(hwnd, SKIP_CURRENT),
        i32::from(!state.segments.is_empty()),
    );
    set_status(hwnd, status);
}

unsafe fn set_status(hwnd: HWND, status: &str) {
    let status: Vec<u16> = status.encode_utf16().chain([0]).collect();
    SetDlgItemTextW(hwnd, STATUS, status.as_ptr());
}

unsafe fn finish_lookup(hwnd: HWND, state: &mut Panel) {
    let Some(receiver) = state.receiver.take() else {
        return;
    };
    KillTimer(hwnd, DEADLINE);
    state.cancelled.store(true, Ordering::Release);
    SetDlgItemTextW(hwnd, IDCANCEL, w!("Close"));
    let reply = match receiver.try_recv() {
        Ok(reply) => reply,
        Err(TryRecvError::Empty) => Err("The SponsorBlock lookup timed out."),
        Err(TryRecvError::Disconnected) => Err("The SponsorBlock lookup stopped unexpectedly."),
    };
    let mut status = match reply {
        _ if !state.document.is_current()
            || current_video(&state.core).as_ref() != Some(&state.video) =>
        {
            PAGE_CHANGED
        }
        Ok(segments) if segments.is_empty() => {
            "SponsorBlock has no matching segments for this video."
        }
        Ok(segments) => {
            state.segments = segments;
            "Jump to a selected segment’s end or skip the segment at the current position."
        }
        Err(reason) => reason,
    };
    for segment in &state.segments {
        let [start, end] = segment.segment;
        let category = segment.category.label().unwrap_or("Segment");
        let label: Vec<u16> = format!("{category}  ·  {} to {}", timestamp(start), timestamp(end))
            .encode_utf16()
            .chain([0])
            .collect();
        if SendDlgItemMessageW(hwnd, SEGMENTS, LB_ADDSTRING, 0, label.as_ptr() as LPARAM) < 0 {
            SendDlgItemMessageW(hwnd, SEGMENTS, LB_RESETCONTENT, 0, 0);
            state.segments.clear();
            status = "Could not show the SponsorBlock segments.";
            break;
        }
    }
    set_status(hwnd, status);
    EnableWindow(
        GetDlgItem(hwnd, SEGMENTS),
        i32::from(!state.segments.is_empty()),
    );
    EnableWindow(
        GetDlgItem(hwnd, SKIP_CURRENT),
        i32::from(!state.segments.is_empty()),
    );
}

struct HttpHandle(NonNull<c_void>);

impl HttpHandle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        NonNull::new(raw).map(Self).ok_or(NETWORK_ERROR)
    }

    fn get(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn option(&self, name: u32, value: u32) -> Result<(), &'static str> {
        let option = (&value as *const u32).cast();
        // SAFETY: The handle and the DWORD option value are live for this call.
        http_ok(unsafe { WinHttpSetOption(self.get(), name, option, size_of::<u32>() as u32) })
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        // SAFETY: Each handle has exactly one owner.
        unsafe { WinHttpCloseHandle(self.get()) };
    }
}

fn http_ok(status: i32) -> Result<(), &'static str> {
    (status != 0).then_some(()).ok_or(NETWORK_ERROR)
}

fn hash_prefix(id: &str) -> Result<String, &'static str> {
    let mut hash = [0; 32];
    // SAFETY: The algorithm pseudo-handle is supplied by Windows. The input
    // and output buffers are disjoint and valid for their declared sizes.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            id.as_ptr(),
            id.len() as u32,
            hash.as_mut_ptr(),
            hash.len() as u32,
        )
    };
    if status < 0 {
        return Err("Could not prepare a SponsorBlock lookup.");
    }
    Ok(format!("{:02x}{:02x}", hash[0], hash[1]))
}

fn fetch(id: &str, cancelled: &AtomicBool) -> Reply {
    // Public prefix endpoint described in SponsorBlock's API docs. Only the
    // four lowercase hexadecimal digits depend on the current page.
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair(
        "categories",
        r#"["sponsor","selfpromo","interaction","intro","outro","preview","filler","music_offtopic"]"#,
    );
    let target: Vec<_> = format!("/api/skipSegments/{}?{}", hash_prefix(id)?, query.finish())
        .encode_utf16()
        .chain([0])
        .collect();
    let started = Instant::now();
    let check_budget = || {
        if cancelled.load(Ordering::Acquire) {
            Err("The SponsorBlock lookup was cancelled.")
        } else if started.elapsed() >= Duration::from_secs(15) {
            Err("The SponsorBlock lookup timed out.")
        } else {
            Ok(())
        }
    };
    check_budget()?;
    // SAFETY: All string pointers are null or point to live NUL-terminated
    // strings. WinHTTP validates HTTPS certificates with system defaults.
    let session = HttpHandle::new(unsafe {
        WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    http_ok(unsafe { WinHttpSetTimeouts(session.get(), 3_000, 4_000, 4_000, 5_000) })?;
    session.option(WINHTTP_OPTION_CONNECT_RETRIES, 1)?;
    session.option(
        WINHTTP_OPTION_DISABLE_PROXY_AUTH_SCHEMES,
        WINHTTP_PROXY_DISABLE_SCHEME_BASIC
            | WINHTTP_PROXY_DISABLE_SCHEME_DIGEST
            | WINHTTP_PROXY_DISABLE_SCHEME_NTLM
            | WINHTTP_PROXY_DISABLE_SCHEME_KERBEROS
            | WINHTTP_PROXY_DISABLE_SCHEME_NEGOTIATE,
    )?;
    let connection = HttpHandle::new(unsafe {
        WinHttpConnect(
            session.get(),
            w!("sponsor.ajay.app"),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    let accept = [w!("application/json"), null()];
    let request = HttpHandle::new(unsafe {
        WinHttpOpenRequest(
            connection.get(),
            w!("GET"),
            target.as_ptr(),
            null(),
            null(),
            accept.as_ptr(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    request.option(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_AUTHENTICATION
            | WINHTTP_DISABLE_COOKIES
            | WINHTTP_DISABLE_REDIRECTS
            | WINHTTP_DISABLE_KEEP_ALIVE,
    )?;
    request.option(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    request.option(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16 * 1024)?;
    check_budget()?;
    http_ok(unsafe { WinHttpSendRequest(request.get(), null(), 0, null(), 0, 0, 0) })?;
    check_budget()?;
    http_ok(unsafe { WinHttpReceiveResponse(request.get(), null_mut()) })?;
    check_budget()?;

    let mut status = 0u32;
    let mut length = size_of::<u32>() as u32;
    // SAFETY: The numeric output buffer is writable and its byte size is supplied.
    http_ok(unsafe {
        WinHttpQueryHeaders(
            request.get(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut length,
            null_mut(),
        )
    })?;
    match status {
        200 => {}
        404 => return Ok(Vec::new()),
        429 => return Err("SponsorBlock is rate limiting requests. Try again later."),
        _ => return Err("SponsorBlock could not complete the lookup. Try again later."),
    }

    let mut body = ResponseBody {
        request: &request,
        check_budget,
        bytes: 0,
        failure: None,
    };
    let segments = parse_segments(id, BufReader::new(&mut body));
    match body.failure {
        Some(reason) => Err(reason),
        None => segments,
    }
}

struct ResponseBody<'a, F> {
    request: &'a HttpHandle,
    check_budget: F,
    bytes: usize,
    failure: Option<&'static str>,
}

impl<F: Fn() -> Result<(), &'static str>> Read for ResponseBody<'_, F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let result = self.read_body(buffer);
        result.map_err(|reason| {
            self.failure = Some(reason);
            io::Error::other(reason)
        })
    }
}

impl<F: Fn() -> Result<(), &'static str>> ResponseBody<'_, F> {
    fn read_body(&mut self, buffer: &mut [u8]) -> Result<usize, &'static str> {
        (self.check_budget)()?;
        let mut read = 0u32;
        let capacity = buffer.len().min(MAX_RESPONSE_BYTES + 1 - self.bytes);
        // SAFETY: WinHTTP writes at most capacity bytes into the live output slice.
        http_ok(unsafe {
            WinHttpReadData(
                self.request.get(),
                buffer.as_mut_ptr().cast(),
                capacity as u32,
                &mut read,
            )
        })?;
        (self.check_budget)()?;
        if self.bytes + read as usize > MAX_RESPONSE_BYTES {
            return Err(BROKEN_RESPONSE);
        }
        self.bytes += read as usize;
        Ok(read as usize)
    }
}

// A prefix can match many unrelated videos. Release each unrelated entry
// as it is decoded and reject ambiguous results for the requested video.
struct MatchingVideo<'a>(&'a str);

impl<'de> Visitor<'de> for MatchingVideo<'_> {
    type Value = Vec<Segment>;

    fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("a list of SponsorBlock videos")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(entry) = entries.next_element::<BucketEntry>()? {
            if entry.video_id == self.0 {
                if found.is_some() {
                    return Err(serde::de::Error::custom("duplicate video"));
                }
                found = Some(entry.segments);
            }
        }
        Ok(found.unwrap_or_default())
    }
}

fn parse_segments(id: &str, body: impl Read) -> Reply {
    let mut decoder = serde_json::Deserializer::from_reader(body);
    let mut segments = decoder
        .deserialize_seq(MatchingVideo(id))
        .map_err(|_| BROKEN_RESPONSE)?;
    decoder.end().map_err(|_| BROKEN_RESPONSE)?;
    segments.shrink_to_fit();
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_skip_only_highlights_rows_in_the_approved_results() {
        assert_eq!(reported_row(NO_CURRENT_SEGMENT, MAX_SEGMENTS), None);
        assert_eq!(reported_row(CURRENT_JUMP_ROW, 0), None);
        assert_eq!(reported_row(CURRENT_JUMP_ROW, 1), Some(0));
        assert_eq!(
            reported_row(CURRENT_JUMP_ROW + MAX_SEGMENTS as LPARAM - 1, MAX_SEGMENTS),
            Some(MAX_SEGMENTS - 1)
        );
        assert_eq!(
            reported_row(CURRENT_JUMP_ROW + MAX_SEGMENTS as LPARAM, MAX_SEGMENTS),
            None
        );
        assert_eq!(reported_row(LPARAM::MIN, MAX_SEGMENTS), None);
    }
}
