//! On-demand SponsorBlock lookup and opt-in YouTube seeks.
use super::{queue, Msg};
use engine::DocumentStamp;
use serde::{
    de::{Error as _, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;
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
        UI::{
            Controls::{CheckDlgButton, IsDlgButtonChecked, BST_CHECKED},
            Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, VK_RETURN},
            WindowsAndMessaging::*,
        },
    },
};

const TITLE: &str = "SponsorBlock segments";
const BROKEN_RESPONSE: &str = "SponsorBlock returned an invalid or oversized response.";
const NETWORK_ERROR: &str = "Could not complete the secure connection to SponsorBlock.";
const PAGE_CHANGED: &str = "The YouTube video changed. Open SponsorBlock segments again.";
const LOOKUP_IN_PROGRESS: &str = "A SponsorBlock lookup is already in progress.";
const PLAYER_UNAVAILABLE: &str = "Wait for the main video to load and finish any ads. This control requires a seekable recording.";
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SEGMENTS: usize = 128;
const DEADLINE: usize = 1;
const AUTO_SKIP_TIMER: usize = 2;
const AUTO_SKIP_INTERVAL_MS: u32 = 500;
const LOOKUP_DONE: u32 = WM_APP + 1;
const STATUS: i32 = 101;
const SEGMENTS: i32 = 102;
const SKIP_CURRENT: i32 = 103;
const UNDO_JUMP: i32 = 104;
const AUTO_SKIP: i32 = 105;
const JUMP_START: i32 = 106;
const AUTO_CATEGORY_BASE: i32 = 110;
const AUTO_SKIP_ON: &str =
    "Automatically skipping the checked categories while this panel is open.";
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
    segments: Box<RawValue>,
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

    fn automatic_timing(&self, checked: &AutomaticCategories) -> Option<(f64, f64, Option<f64>)> {
        checked
            .get(self.category as usize)
            .copied()
            .unwrap_or(false)
            .then(|| self.timing())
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
                // Keep only the earliest unique rows from the matched video.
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
#[repr(usize)]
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
    const SUPPORTED: [Self; 8] = [
        Self::Sponsor,
        Self::Selfpromo,
        Self::Interaction,
        Self::Intro,
        Self::Outro,
        Self::Preview,
        Self::Filler,
        Self::MusicOfftopic,
    ];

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

type AutomaticCategories = [bool; Category::SUPPORTED.len()];

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SegmentAction {
    Skip,
    #[serde(other)]
    Other,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Video {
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

pub(super) fn youtube_video(source: &str) -> Option<Video> {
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

pub(super) fn current_video(core: &ICoreWebView2) -> Option<Video> {
    let mut raw = PWSTR::null();
    // SAFETY: Source writes the current top-level URL to a COM-owned string.
    unsafe { core.Source(&mut raw) }.ok()?;
    video_at_source(&take_pwstr(raw))
}

pub(super) fn video_at_source(source: &str) -> Option<Video> {
    if let Some(model::player::Target::YouTube(id)) = model::player::local(source) {
        return Some(Video {
            id,
            page: VideoPage::Lightweight,
        });
    }
    youtube_video(source)
}

pub(super) fn open(hwnd: HWND, core: &ICoreWebView2, document: DocumentStamp, video: Video) {
    if current_video(core).as_ref() != Some(&video) || !document.is_current() {
        dialog::info(hwnd, TITLE, PAGE_CHANGED);
        return;
    }
    let existing = PANEL.get();
    if !existing.is_null() {
        let reuse = unsafe {
            panel_state(existing).as_ref().is_some_and(|state| {
                GetWindow(existing, GW_OWNER) == hwnd
                    && state.core.as_raw() == core.as_raw()
                    && state.document.is_current()
                    && state.video == video
                    && (state.receiver.is_some() || !state.segments.is_empty())
            })
        };
        if reuse {
            unsafe { SetForegroundWindow(existing) };
            return;
        }
    }
    if LOOKUP_ACTIVE.load(Ordering::Acquire) {
        dialog::info(hwnd, TITLE, LOOKUP_IN_PROGRESS);
        return;
    }
    if CONFIRMING.replace(true) {
        return;
    }
    let approved = dialog::confirm(
        hwnd,
        "Look up SponsorBlock segments?",
        "Astra will send a four-character hash prefix of this video’s ID to https://sponsor.ajay.app. SponsorBlock also receives your network IP address.\n\nCommunity data from SponsorBlock is licensed under CC BY-NC-SA 4.0. Use this lookup for personal, noncommercial purposes.",
    );
    CONFIRMING.set(false);
    if !approved {
        return;
    }
    if current_video(core).as_ref() != Some(&video) || !document.is_current() {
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
    let milliseconds = (seconds * 1_000.0).round() as u64;
    let elapsed = milliseconds / 1_000;
    format!(
        "{}:{:02}.{:03}",
        elapsed / 60,
        elapsed % 60,
        milliseconds % 1_000
    )
}

#[derive(Clone, Copy)]
enum JumpTarget {
    Selected(Segment),
    Start(Segment),
    Current,
    Automatic,
    Undo(ResumePoint),
}

#[derive(Clone, Copy, Deserialize, serde::Serialize)]
struct ResumePoint {
    position: f64,
    duration: f64,
}

impl ResumePoint {
    fn is_valid(&self) -> bool {
        self.duration.is_finite()
            && self.duration > 0.0
            && (0.0..=self.duration).contains(&self.position)
    }
}

#[derive(Default, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum SeekOutcome {
    #[default]
    Unavailable,
    PageChanged,
    TimingMismatch,
    OutsideSegment,
    AlreadyThere,
    #[serde(skip_deserializing)]
    Document(String),
    Jumped {
        row: Option<usize>,
        undo: Option<ResumePoint>,
    },
    Restored,
}

fn seek_outcome(body: &str, target: JumpTarget, segment_count: usize) -> SeekOutcome {
    let outcome = serde_json::from_str(body).unwrap_or_default();
    match (&outcome, target) {
        (SeekOutcome::Jumped { row: None, .. }, JumpTarget::Selected(_) | JumpTarget::Start(_)) => {
            outcome
        }
        (
            SeekOutcome::Jumped { row: Some(row), .. },
            JumpTarget::Current | JumpTarget::Automatic,
        ) if *row < segment_count => outcome,
        (SeekOutcome::Restored, JumpTarget::Undo(_)) => outcome,
        (SeekOutcome::Jumped { .. } | SeekOutcome::Restored, _) => SeekOutcome::Unavailable,
        _ => outcome,
    }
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
    if current_video(core).as_ref() != Some(video) || !document.is_current() {
        complete_seek(hwnd, token, SeekOutcome::PageChanged);
        return;
    }
    if PANEL.get() != hwnd {
        return;
    }
    let Some(state) = (unsafe { panel_state(hwnd).as_ref() }).filter(|state| state.token == token)
    else {
        return;
    };
    // An automatic seek can return here from the read-only document probe.
    // If a manual command arrived in the meantime, let it run before skipping.
    if matches!(target, JumpTarget::Automatic)
        && (!state.automatic || state.pending_manual.is_some())
    {
        complete_seek(hwnd, token, SeekOutcome::Unavailable);
        return;
    }
    let segment_count = state.segments.len();
    let probing = state.renderer_document.is_none();
    let (timings, undo) = match target {
        JumpTarget::Selected(segment) | JumpTarget::Start(segment) => {
            (vec![Some(segment.timing())], None)
        }
        JumpTarget::Current => (
            state
                .segments
                .iter()
                .map(|segment| Some(segment.timing()))
                .collect(),
            None,
        ),
        JumpTarget::Automatic => (
            state
                .segments
                .iter()
                .map(|segment| segment.automatic_timing(&state.automatic_categories))
                .collect(),
            None,
        ),
        JumpTarget::Undo(point) => (Vec::new(), Some(point)),
    };
    // First pin the renderer document with a read-only probe. Later scripts
    // recheck that identity before touching playback, even if a replacement
    // document loads the same route and video ID before ExecuteScript runs.
    let Ok(args) = serde_json::to_string(&(
        &video.id,
        video.page,
        matches!(target, JumpTarget::Current | JumpTarget::Automatic),
        timings,
        undo,
        matches!(target, JumpTarget::Automatic),
        matches!(target, JumpTarget::Start(_)),
        state.renderer_document.as_deref(),
    )) else {
        complete_seek(hwnd, token, SeekOutcome::Unavailable);
        return;
    };
    let script = HSTRING::from(format!("({SEEK_SCRIPT})(...{args})"));
    let callback = ExecuteScriptCompletedHandler::create(Box::new(move |status, body| {
        let outcome = status
            .ok()
            .map(|_| {
                if probing {
                    if let Ok(identity) = serde_json::from_str::<String>(&body) {
                        return SeekOutcome::Document(identity);
                    }
                }
                seek_outcome(&body, target, segment_count)
            })
            .unwrap_or_default();
        queue(Msg::Exec(Box::new(move || {
            complete_seek(hwnd, token, outcome)
        })));
        Ok(())
    }));
    let result = if video.page == VideoPage::Lightweight {
        engine::player_frame::execute(core, &script, &callback)
    } else {
        unsafe { core.ExecuteScript(&script, &callback) }
    };
    if result.is_err() {
        complete_seek(hwnd, token, SeekOutcome::Unavailable);
    }
}

const SEEK_SCRIPT: &str = include_str!("segments/seek.js");

type Reply = Result<Vec<Segment>, &'static str>;

struct Panel {
    core: ICoreWebView2,
    document: DocumentStamp,
    video: Video,
    token: usize,
    cancelled: Arc<AtomicBool>,
    receiver: Option<Receiver<Reply>>,
    segments: Vec<Segment>,
    renderer_document: Option<String>,
    seeking: Option<JumpTarget>,
    pending_manual: Option<JumpTarget>,
    undo: Option<ResumePoint>,
    automatic: bool,
    automatic_categories: AutomaticCategories,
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
        return Err(LOOKUP_IN_PROGRESS);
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
        renderer_document: None,
        seeking: None,
        pending_manual: None,
        undo: None,
        automatic: false,
        automatic_categories: [false; Category::SUPPORTED.len()],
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
    // One deadline covers a lost wakeup or a blocked WinHTTP call.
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

pub(super) fn retire_on_source_change(core: &ICoreWebView2, source: &str) {
    retire_panel_if(|state| {
        state.core.as_raw() == core.as_raw()
            && (!state.document.is_current()
                || video_at_source(source).as_ref() != Some(&state.video))
    });
}

pub(super) fn retire_stale_document() {
    retire_panel_if(|state| !state.document.is_current());
}

fn retire_panel_if(stale: impl FnOnce(&Panel) -> bool) {
    let hwnd = PANEL.get();
    if hwnd.is_null() {
        return;
    }
    let should_close = unsafe { panel_state(hwnd).as_ref().is_some_and(stale) };
    if should_close {
        // Dropping the panel marks its pending lookup as cancelled.
        unsafe { DestroyWindow(hwnd) };
    }
}

pub(super) fn dialog_message(message: &MSG) -> bool {
    let hwnd = PANEL.get();
    if hwnd.is_null() || !(WM_KEYFIRST..=WM_KEYLAST).contains(&message.message) {
        return false;
    }
    // Only process keyboard input originating in the modeless panel.
    unsafe {
        if message.hwnd != hwnd && IsChild(hwnd, message.hwnd) == 0 {
            return false;
        }
        // Enter in the segment list activates the selected row. Leaving it
        // to the dialog manager would activate the default Close button.
        if message.message == WM_KEYDOWN
            && message.wParam == WPARAM::from(VK_RETURN)
            && message.hwnd == GetDlgItem(hwnd, SEGMENTS)
        {
            let jump = GetDlgItem(hwnd, IDOK);
            if message.lParam & (1 << 30) == 0 && IsWindowEnabled(jump) != 0 {
                SendMessageW(hwnd, WM_COMMAND, IDOK as WPARAM, jump as LPARAM);
            }
            return true;
        }
        IsDialogMessageW(hwnd, message) != 0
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
    words.extend([9 + Category::SUPPORTED.len() as u16, 0, 0, 382, 238, 0, 0]);
    words.extend(TITLE.encode_utf16().chain([0, 10]));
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
        [12, 10, 358, 18],
        "Looking up SponsorBlock segments…",
    );
    item(0x82, -1, 0, [12, 30, 358, 11], "&Segments");
    item(
        0x83,
        SEGMENTS,
        WS_TABSTOP | WS_BORDER | WS_VSCROLL | WS_DISABLED | LBS_NOTIFY as u32,
        [12, 43, 358, 68],
        "",
    );
    item(
        0x80,
        AUTO_SKIP,
        WS_TABSTOP | WS_DISABLED | BS_AUTOCHECKBOX as u32,
        [12, 116, 358, 18],
        "Automatically skip checked categories in this video",
    );
    for (index, category) in Category::SUPPORTED.into_iter().enumerate() {
        let index = index as u16;
        item(
            0x80,
            AUTO_CATEGORY_BASE + i32::from(index),
            WS_TABSTOP | WS_DISABLED | BS_AUTOCHECKBOX as u32,
            [20 + (index % 2) * 174, 136 + (index / 2) * 17, 168, 16],
            category.label().unwrap_or_default(),
        );
    }
    item(
        0x80,
        SKIP_CURRENT,
        WS_TABSTOP | WS_DISABLED,
        [12, 210, 84, 18],
        "S&kip current segment",
    );
    item(
        0x80,
        UNDO_JUMP,
        WS_TABSTOP | WS_DISABLED,
        [102, 210, 64, 18],
        "&Undo last jump",
    );
    item(
        0x80,
        JUMP_START,
        WS_TABSTOP | WS_DISABLED,
        [172, 210, 89, 18],
        "Jump to segment start",
    );
    item(
        0x80,
        IDOK,
        WS_TABSTOP | WS_DISABLED,
        [267, 210, 57, 18],
        "Jump to end",
    );
    item(
        0x80,
        IDCANCEL,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        [330, 210, 40, 18],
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
        ui::controls::install(hwnd);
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
        WM_TIMER if wp == AUTO_SKIP_TIMER => {
            KillTimer(hwnd, AUTO_SKIP_TIMER);
            let state = &mut *state;
            if state.automatic && state.seeking.is_none() {
                start_seek(hwnd, state, JumpTarget::Automatic);
            }
        }
        WM_COMMAND
            if i32::from(wp as u16) == AUTO_SKIP && (wp >> 16) as u16 == BN_CLICKED as u16 =>
        {
            let state = &mut *state;
            if IsDlgButtonChecked(hwnd, AUTO_SKIP) == BST_CHECKED
                && !matches!(state.seeking, Some(JumpTarget::Automatic))
                && state.has_automatic_categories()
            {
                state.automatic = true;
                sync_automatic_controls(hwnd, state);
                set_status(hwnd, AUTO_SKIP_ON);
                schedule_auto_skip(hwnd, state);
            } else {
                stop_auto_skip(hwnd, state);
                set_status(hwnd, "Automatic skipping is off.");
            }
        }
        WM_COMMAND
            if (AUTO_CATEGORY_BASE..AUTO_CATEGORY_BASE + Category::SUPPORTED.len() as i32)
                .contains(&i32::from(wp as u16))
                && (wp >> 16) as u16 == BN_CLICKED as u16 =>
        {
            let state = &mut *state;
            let id = i32::from(wp as u16);
            let index = (id - AUTO_CATEGORY_BASE) as usize;
            if !state.automatic
                && !matches!(state.seeking, Some(JumpTarget::Automatic))
                && state.has_category(Category::SUPPORTED[index])
            {
                state.automatic_categories[index] = IsDlgButtonChecked(hwnd, id) == BST_CHECKED;
            }
            sync_automatic_controls(hwnd, state);
        }
        WM_COMMAND
            if matches!(
                i32::from(wp as u16),
                IDOK | JUMP_START | SKIP_CURRENT | UNDO_JUMP
            ) && (*state).pending_manual.is_none()
                && matches!((*state).seeking, None | Some(JumpTarget::Automatic)) =>
        {
            let state = &mut *state;
            let command = i32::from(wp as u16);
            let target = match command {
                UNDO_JUMP => state.undo.map(JumpTarget::Undo),
                SKIP_CURRENT => (!state.segments.is_empty()).then_some(JumpTarget::Current),
                _ => {
                    let selected = SendDlgItemMessageW(hwnd, SEGMENTS, LB_GETCURSEL, 0, 0);
                    usize::try_from(selected)
                        .ok()
                        .and_then(|index| state.segments.get(index).copied())
                        .map(|segment| {
                            if command == JUMP_START {
                                JumpTarget::Start(segment)
                            } else {
                                JumpTarget::Selected(segment)
                            }
                        })
                }
            };
            let Some(target) = target else {
                return 1;
            };
            if matches!(target, JumpTarget::Start(_) | JumpTarget::Undo(_)) {
                // Let the user watch from the requested position.
                stop_auto_skip(hwnd, state);
            }
            if state.seeking.is_some() {
                state.pending_manual = Some(target);
                disable_jump_buttons(hwnd);
            } else {
                start_seek(hwnd, state, target);
            }
        }
        WM_COMMAND
            if i32::from(wp as u16) == SEGMENTS && (wp >> 16) as u16 == LBN_SELCHANGE as u16 =>
        {
            let selected = SendDlgItemMessageW(hwnd, SEGMENTS, LB_GETCURSEL, 0, 0);
            let enabled = selected >= 0
                && (*state).pending_manual.is_none()
                && matches!((*state).seeking, None | Some(JumpTarget::Automatic));
            enable_selected_jumps(hwnd, enabled);
        }
        WM_COMMAND if i32::from(wp as u16) == IDCANCEL => {
            DestroyWindow(hwnd);
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, DEADLINE);
            KillTimer(hwnd, AUTO_SKIP_TIMER);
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

impl Panel {
    fn has_category(&self, category: Category) -> bool {
        self.segments
            .iter()
            .any(|segment| segment.category == category)
    }

    fn has_automatic_categories(&self) -> bool {
        self.segments.iter().any(|segment| {
            segment
                .automatic_timing(&self.automatic_categories)
                .is_some()
        })
    }
}

unsafe fn set_control_enabled(hwnd: HWND, id: i32, enabled: bool) {
    let control = GetDlgItem(hwnd, id);
    if !enabled && !control.is_null() && GetFocus() == control {
        // Move focus before disabling its current target. Use the segment list
        // for continued keyboard navigation when it is still available.
        let list = GetDlgItem(hwnd, SEGMENTS);
        let next = if id != SEGMENTS && IsWindowEnabled(list) != 0 {
            list
        } else {
            GetDlgItem(hwnd, IDCANCEL)
        };
        SendMessageW(hwnd, WM_NEXTDLGCTL, next as WPARAM, 1);
    }
    EnableWindow(control, i32::from(enabled));
}

unsafe fn sync_automatic_controls(hwnd: HWND, state: &Panel) {
    let in_flight = matches!(state.seeking, Some(JumpTarget::Automatic));
    let editing = !state.automatic && !in_flight;
    set_control_enabled(
        hwnd,
        AUTO_SKIP,
        state.automatic || (editing && state.has_automatic_categories()),
    );
    for (index, category) in Category::SUPPORTED.into_iter().enumerate() {
        let id = AUTO_CATEGORY_BASE + index as i32;
        let available = state.has_category(category);
        CheckDlgButton(
            hwnd,
            id,
            if available && state.automatic_categories[index] {
                BST_CHECKED
            } else {
                0
            },
        );
        set_control_enabled(hwnd, id, editing && available);
    }
}

unsafe fn disable_jump_buttons(hwnd: HWND) {
    for id in [IDOK, JUMP_START, SKIP_CURRENT, UNDO_JUMP] {
        set_control_enabled(hwnd, id, false);
    }
}

unsafe fn enable_selected_jumps(hwnd: HWND, enabled: bool) {
    for id in [IDOK, JUMP_START] {
        set_control_enabled(hwnd, id, enabled);
    }
}

unsafe fn start_seek(hwnd: HWND, state: &mut Panel, target: JumpTarget) {
    let (token, core, document, video) = (
        state.token,
        state.core.clone(),
        state.document.clone(),
        state.video.clone(),
    );
    state.seeking = Some(target);
    KillTimer(hwnd, AUTO_SKIP_TIMER);
    let status = match target {
        JumpTarget::Selected(_) => Some("Jumping to the segment end…"),
        JumpTarget::Start(_) => Some("Jumping to the segment start…"),
        JumpTarget::Current => Some("Checking the current playback position…"),
        JumpTarget::Undo(_) => Some("Returning to the position before the last jump…"),
        JumpTarget::Automatic => None,
    };
    if let Some(status) = status {
        disable_jump_buttons(hwnd);
        set_status(hwnd, status);
    }
    queue(Msg::Exec(Box::new(move || {
        seek(hwnd, token, &core, &document, &video, target);
    })));
}

unsafe fn stop_auto_skip(hwnd: HWND, state: &mut Panel) {
    KillTimer(hwnd, AUTO_SKIP_TIMER);
    state.automatic = false;
    CheckDlgButton(hwnd, AUTO_SKIP, 0);
    sync_automatic_controls(hwnd, state);
}

unsafe fn schedule_auto_skip(hwnd: HWND, state: &mut Panel) {
    // Arm only after the previous script returns. A stalled player cannot
    // accumulate commands, and an unchecked or closed panel does no polling.
    if state.automatic
        && state.seeking.is_none()
        && SetTimer(hwnd, AUTO_SKIP_TIMER, AUTO_SKIP_INTERVAL_MS, None) == 0
    {
        stop_auto_skip(hwnd, state);
        set_status(hwnd, "Could not start automatic skipping.");
    }
}

fn complete_seek(hwnd: HWND, token: usize, outcome: SeekOutcome) {
    if PANEL.get() != hwnd {
        return;
    }
    let Some(state) = (unsafe { panel_state(hwnd).as_ref() })
        .filter(|state| state.token == token && state.seeking.is_some())
    else {
        return;
    };
    let core = state.core.clone();
    let current = current_video(&core);
    if PANEL.get() != hwnd {
        return;
    }
    let Some(state) = (unsafe { panel_state(hwnd).as_mut() })
        .filter(|state| state.token == token && state.seeking.is_some())
    else {
        return;
    };
    let outcome = if state.document.is_current() && current.as_ref() == Some(&state.video) {
        outcome
    } else {
        SeekOutcome::PageChanged
    };
    if let SeekOutcome::Document(identity) = outcome {
        state.renderer_document = Some(identity);
        if let Some(target) = state.seeking {
            let (core, document, video) = (
                state.core.clone(),
                state.document.clone(),
                state.video.clone(),
            );
            seek(hwnd, token, &core, &document, &video, target);
        }
        return;
    }
    unsafe { finish_seek(hwnd, state, outcome) };
}

unsafe fn finish_seek(hwnd: HWND, state: &mut Panel, outcome: SeekOutcome) {
    let target = state.seeking.take();
    let automatic = matches!(target, Some(JumpTarget::Automatic));
    if automatic && !state.automatic {
        sync_automatic_controls(hwnd, state);
    }
    // Probe failures leave playback untouched and should not replace the last
    // user-visible result every time the video is between checked segments.
    if !automatic
        || matches!(
            outcome,
            SeekOutcome::Jumped { .. } | SeekOutcome::PageChanged
        )
    {
        show_seek_result(hwnd, state, outcome, target);
    }
    if let Some(target) = state.pending_manual.take() {
        if !state.segments.is_empty() {
            let target = match target {
                JumpTarget::Undo(point) => JumpTarget::Undo(state.undo.unwrap_or(point)),
                _ => target,
            };
            start_seek(hwnd, state, target);
            return;
        }
    }
    schedule_auto_skip(hwnd, state);
}

unsafe fn show_seek_result(
    hwnd: HWND,
    state: &mut Panel,
    outcome: SeekOutcome,
    target: Option<JumpTarget>,
) {
    let status = match outcome {
        SeekOutcome::PageChanged => {
            SendDlgItemMessageW(hwnd, SEGMENTS, LB_RESETCONTENT, 0, 0);
            state.segments = Vec::new();
            state.undo = None;
            state.automatic_categories.fill(false);
            set_control_enabled(hwnd, SEGMENTS, false);
            stop_auto_skip(hwnd, state);
            PAGE_CHANGED
        }
        SeekOutcome::TimingMismatch => {
            "The requested position does not match this version of the video."
        }
        SeekOutcome::OutsideSegment => "Playback is outside the listed SponsorBlock segments.",
        SeekOutcome::AlreadyThere if matches!(target, Some(JumpTarget::Start(_))) => {
            "Playback is already at the segment start."
        }
        SeekOutcome::AlreadyThere => "Playback is already at the segment end.",
        SeekOutcome::Jumped { row, undo } => {
            state.undo = undo.filter(ResumePoint::is_valid);
            if let Some(row) = row {
                SendDlgItemMessageW(hwnd, SEGMENTS, LB_SETCURSEL, row, 0);
            }
            match row {
                Some(_) if matches!(target, Some(JumpTarget::Automatic)) => {
                    "Automatically skipped to the end of the highlighted segment."
                }
                Some(_) => "Skipped the highlighted segment.",
                None if matches!(target, Some(JumpTarget::Start(_))) => {
                    "Jumped to the segment start."
                }
                None => "Jumped to the segment end.",
            }
        }
        SeekOutcome::Restored => {
            state.undo = None;
            "Returned to the position before the last jump."
        }
        SeekOutcome::Unavailable | SeekOutcome::Document(_) => PLAYER_UNAVAILABLE,
    };
    let selected = SendDlgItemMessageW(hwnd, SEGMENTS, LB_GETCURSEL, 0, 0);
    enable_selected_jumps(hwnd, selected >= 0);
    set_control_enabled(hwnd, SKIP_CURRENT, !state.segments.is_empty());
    set_control_enabled(hwnd, UNDO_JUMP, state.undo.is_some());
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
            "Choose a segment to jump to its start or end, or skip the current segment."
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
    let has_segments = !state.segments.is_empty();
    set_control_enabled(hwnd, SEGMENTS, has_segments);
    set_control_enabled(hwnd, SKIP_CURRENT, has_segments);
    state.automatic_categories[Category::Sponsor as usize] = state.has_category(Category::Sponsor);
    sync_automatic_controls(hwnd, state);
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

// A prefix can match many unrelated videos. Buffer one entry's raw segment
// JSON at a time so only the exact video needs to match the segment schema.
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
                let mut decoder = serde_json::Deserializer::from_str(entry.segments.get());
                found = Some(bounded_segments(&mut decoder).map_err(A::Error::custom)?);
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
    fn prefix_matches_only_decode_segments_for_the_requested_video() {
        let body = br#"[
            {"videoID":"unrelatedxx","segments":[{"segment":[5]}]},
            {"segments":[{"segment":[5,10],"category":"sponsor","actionType":"skip"}],
             "videoID":"requestedxx"}
        ]"#;
        let segments = parse_segments("requestedxx", body.as_slice()).unwrap();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].segment, [5.0, 10.0]);
        assert!(matches!(
            parse_segments("unrelatedxx", body.as_slice()),
            Err(BROKEN_RESPONSE)
        ));
    }

    #[test]
    fn timestamps_display_milliseconds_and_carry_at_minute_boundaries() {
        assert_eq!(timestamp(0.0), "0:00.000");
        assert_eq!(timestamp(59.999), "0:59.999");
        assert_eq!(timestamp(59.9996), "1:00.000");
        assert_eq!(timestamp(61.231), "1:01.231");
        assert_eq!(timestamp(61.234), "1:01.234");
    }

    #[test]
    fn current_skip_only_highlights_rows_in_the_approved_results() {
        let reply = r#"{"result":"jumped","row":0,"undo":{"position":11.25,"duration":60}}"#;
        assert!(matches!(
            seek_outcome(reply, JumpTarget::Current, 0),
            SeekOutcome::Unavailable
        ));
        assert!(matches!(
            seek_outcome(reply, JumpTarget::Current, 1),
            SeekOutcome::Jumped { row: Some(0), undo: Some(point) }
                if point.is_valid() && point.position == 11.25
        ));
    }

    #[test]
    fn automatic_requests_preserve_rows_and_only_send_checked_categories() {
        let sponsor = Segment {
            segment: [12.0, 20.0],
            category: Category::Sponsor,
            action_type: SegmentAction::Skip,
            video_duration: Some(60.0),
        };
        let intro = Segment {
            category: Category::Intro,
            ..sponsor
        };
        let other = Segment {
            category: Category::Other,
            ..sponsor
        };
        for (index, category) in Category::SUPPORTED.into_iter().enumerate() {
            assert_eq!(index, category as usize);
        }
        let mut checked = [false; Category::SUPPORTED.len()];
        checked[Category::Sponsor as usize] = true;
        let timings: Vec<_> = [intro, sponsor, other]
            .iter()
            .map(|segment| segment.automatic_timing(&checked))
            .collect();
        assert_eq!(
            serde_json::to_string(&timings).unwrap(),
            "[null,[12.0,20.0,60.0],null]"
        );
        checked[Category::Sponsor as usize] = false;
        checked[Category::Intro as usize] = true;
        assert!(sponsor.automatic_timing(&checked).is_none());
        assert_eq!(intro.automatic_timing(&checked), Some(intro.timing()));
        assert!(other.automatic_timing(&checked).is_none());
    }

    #[test]
    fn undo_requires_valid_position_and_an_explicit_undo_request() {
        let point = ResumePoint {
            position: 0.0,
            duration: 60.0,
        };
        assert!(point.is_valid());
        assert!(!ResumePoint {
            position: 61.0,
            ..point
        }
        .is_valid());
        assert!(!ResumePoint {
            position: f64::NAN,
            ..point
        }
        .is_valid());
        let reply = r#"{"result":"restored"}"#;
        assert!(matches!(
            seek_outcome(reply, JumpTarget::Undo(point), 1),
            SeekOutcome::Restored
        ));
        assert!(matches!(
            seek_outcome(reply, JumpTarget::Current, 1),
            SeekOutcome::Unavailable
        ));
    }
}
