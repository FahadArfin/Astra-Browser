//! Associate active WebView2 frames with renderer working sets. These are
//! process measurements, including renderer overhead. Never divide shared RAM.
use super::{processes, Process, Row};
use std::{
    cell::Cell,
    collections::{hash_map::Entry, BTreeMap, HashMap, HashSet},
    num::NonZeroU32,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{
    CoTaskMemPWSTR, GetProcessExtendedInfosCompletedHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::core::{Interface, BOOL, PWSTR};

pub fn frame_id(view: &ICoreWebView2) -> Option<u32> {
    let mut id = 0;
    unsafe {
        view.cast::<ICoreWebView2_20>()
            .ok()?
            .FrameId(&mut id)
            .ok()?
    };
    (id != 0).then_some(id)
}

pub(crate) struct MainRenderer {
    pub pid: u32,
    pub other_tabs: Option<usize>,
}

impl MainRenderer {
    pub(crate) fn memory_report(&self) -> String {
        let shared = self
            .other_tabs
            .map_or_else(|| "unknown".into(), |n| n.to_string());
        let ram = Process::open(self.pid)
            .and_then(|process| process.counters())
            .filter(|sample| sample.PrivateWorkingSetSize != usize::MAX)
            .map_or_else(
                || "private RAM unavailable".into(),
                |sample| {
                    format!(
                        "{:.2} MiB private RAM · {:.2} MiB private commit",
                        sample.PrivateWorkingSetSize as f64 / 1048576.0,
                        sample.PrivateUsage as f64 / 1048576.0
                    )
                },
            );
        format!(
            "X main renderer    PID {} · {ram} · other tabs sharing process {shared}",
            self.pid
        )
    }
}

/// One-shot attribution for a specific main frame. Read only process and
/// frame identifiers, counting other roots that use the renderer.
pub(crate) fn sample_main_renderer(
    env: &ICoreWebView2Environment,
    frame: u32,
    complete: impl FnOnce(Option<MainRenderer>) + 'static,
) -> Option<()> {
    let runtime = env.cast::<ICoreWebView2Environment13>().ok()?;
    let handler =
        GetProcessExtendedInfosCompletedHandler::create(Box::new(move |status, infos| {
            let renderer = status
                .ok()
                .and(infos)
                .and_then(|infos| collect(infos, false))
                .and_then(|frames| {
                    let target = frames
                        .get(&frame)
                        .filter(|target| target.parent.is_none())?;
                    let pid = target.pid;
                    let roots = frames
                        .iter()
                        .filter(|(_, entry)| entry.pid == pid)
                        .map(|(&id, entry)| entry.resolve(id, &frames, 128).map(|(root, _)| root))
                        .collect::<Option<HashSet<_>>>();
                    Some(MainRenderer {
                        pid,
                        other_tabs: roots.map(|roots| roots.len() - 1),
                    })
                });
            complete(renderer);
            Ok(())
        }));
    unsafe { runtime.GetProcessExtendedInfos(&handler).ok() }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Usage {
    pub pids: Vec<u32>,
    pub shared: bool,
    pub working_set_bytes: Option<u64>,
    pub(crate) placements: Vec<(u32, Placement)>,
}

impl Usage {
    /// A cross-process pair belongs to the renderer hosting the child. A
    /// tab's other renderers must not inherit the same observation.
    pub fn placement_for(&self, pid: u32) -> Placement {
        self.placements
            .binary_search_by_key(&pid, |entry| entry.0)
            .map(|index| self.placements[index].1)
            .unwrap_or_default()
    }
}

const FRAME_LIMIT: u16 = 16_384;

/// Each embedded frame contributes once, relative to its immediate parent.
/// All counters together are bounded by FRAME_LIMIT for the entire snapshot.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Placement {
    pub separate: u16,
    pub together: u16,
    pub other_origin_separate: u16,
    pub other_origin_together: u16,
    pub unknown: u16,
}

#[derive(Default)]
pub struct Sampler {
    pending: Option<Request>,
}

pub(crate) type Summary = HashMap<u32, Usage>;

struct Request {
    at: Instant,
    counters: Counters,
    result: Rc<Cell<Option<Summary>>>,
}

#[derive(Clone, Copy)]
struct Counter {
    start: u64,
    bytes: Option<u64>,
}

type Counters = HashMap<u32, Counter>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewMemory {
    WorkingSet(u64),
    Shared,
    Unavailable,
}

pub(crate) struct PreviewReading {
    before: HashMap<u32, u64>,
    result: Cell<Option<PreviewMemory>>,
}

impl PreviewReading {
    pub(crate) fn take(&self) -> Option<PreviewMemory> {
        self.result.take()
    }
}

/// Start one read for an open card. Drop its result slot when the card closes.
/// No periodic process sampler, source URLs or frame placements are needed.
pub(crate) fn preview_memory(
    env: &ICoreWebView2Environment,
    frame: u32,
    notify: impl FnOnce() + 'static,
) -> Option<Rc<PreviewReading>> {
    let runtime = env.cast::<ICoreWebView2Environment13>().ok()?;
    let before: HashMap<_, _> = processes(Some(env))
        .into_iter()
        .filter(|(_, listing)| listing.description.0 == "Renderer")
        .filter_map(|(pid, listing)| Some((pid, listing.open(pid)?.times()?.start)))
        .collect();
    if before.is_empty() {
        return None;
    }
    let reading = Rc::new(PreviewReading {
        before,
        result: Cell::new(None),
    });
    let weak = Rc::downgrade(&reading);
    let at = Instant::now();
    let handler =
        GetProcessExtendedInfosCompletedHandler::create(Box::new(move |status, infos| {
            if let Some(reading) = weak.upgrade() {
                let memory = (|| {
                    if at.elapsed() > Duration::from_secs(4) {
                        return None;
                    }
                    let (pids, shared) =
                        preview_renderers(collect(status.ok().and(infos)?, false)?, frame)?;
                    let bytes = working_set(
                        pids,
                        shared,
                        |pid| reading.before.get(&pid).copied(),
                        |pid| {
                            let process = Process::open(pid)?;
                            let start = process.times()?.start;
                            let bytes = (!shared)
                                .then(|| process.counters())
                                .flatten()
                                .map(|sample| sample.WorkingSetSize as u64);
                            Some(Counter { start, bytes })
                        },
                    )?;
                    Some(if shared {
                        PreviewMemory::Shared
                    } else {
                        bytes.map_or(PreviewMemory::Unavailable, PreviewMemory::WorkingSet)
                    })
                })();
                reading
                    .result
                    .set(Some(memory.unwrap_or(PreviewMemory::Unavailable)));
                notify();
            }
            Ok(())
        }));
    unsafe { runtime.GetProcessExtendedInfos(&handler).ok()? };
    Some(reading)
}

fn preview_renderers(frames: Frames, target: u32) -> Option<(HashSet<u32>, bool)> {
    if frames.get(&target)?.parent.is_some() {
        return None;
    }
    // One card needs only its unique renderer PIDs. Resolve all roots first
    // so an invalid or omitted ancestry cannot conceal renderer sharing.
    let mut renderers = HashSet::new();
    for (&id, frame) in &frames {
        if frame.resolve(id, &frames, 128)?.0 == target {
            renderers.insert(frame.pid);
        }
    }
    let shared = frames.iter().any(|(&id, frame)| {
        let root = frame.root.get().map_or(id, NonZeroU32::get);
        root != target && renderers.contains(&frame.pid)
    });
    Some((renderers, shared))
}

impl Sampler {
    /// Call after ProcessSampler::rows on the UI apartment. Consume one snapshot
    /// per refresh and start the next without pumping a nested message loop.
    pub(crate) fn refresh(
        &mut self,
        env: Option<&ICoreWebView2Environment>,
        rows: &[Row],
    ) -> Summary {
        let mut by_frame = Summary::new();
        let Some(runtime) = env.and_then(|env| env.cast::<ICoreWebView2Environment13>().ok())
        else {
            self.pending = None;
            return by_frame;
        };
        let counters = rows
            .iter()
            .filter(|row| row.role == "Renderer")
            .filter_map(|row| {
                let start = row.started_at?;
                let bytes = row.memory_available.then_some(row.working_set_bytes);
                Some((row.pid, Counter { start, bytes }))
            })
            .collect::<Counters>();
        if let Some(request) = self.pending.take() {
            // The dialog polls every two seconds. Drop delayed callbacks
            // instead of joining old frame data to a later navigation.
            if request.at.elapsed() <= Duration::from_secs(4) {
                let Some(summary) = request.result.take() else {
                    self.pending = Some(request);
                    return by_frame;
                };
                by_frame = account(summary, &request.counters, &counters);
            }
        }
        if counters.is_empty() {
            return by_frame;
        }
        let result = Rc::new(Cell::new(None));
        let weak = Rc::downgrade(&result);
        let handler =
            GetProcessExtendedInfosCompletedHandler::create(Box::new(move |status, infos| {
                if let Some(result) = weak.upgrade() {
                    // Discard the full frame graph before returning to the
                    // message loop. Only root counts and unique PIDs need to
                    // survive until the next process sample.
                    let summary = status
                        .ok()
                        .and(infos)
                        .and_then(|infos| collect(infos, true))
                        .and_then(summarize);
                    result.set(Some(summary.unwrap_or_default()));
                }
                Ok(())
            }));
        let at = Instant::now();
        if unsafe { runtime.GetProcessExtendedInfos(&handler) }.is_ok() {
            self.pending = Some(Request {
                at,
                counters,
                result,
            });
        }
        by_frame
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Frame {
    pid: u32,
    parent: Option<NonZeroU32>,
    root: Cell<Option<NonZeroU32>>,
    depth: Cell<u8>,
    cross_site: Option<bool>,
    other_origin: bool,
}

type Frames = HashMap<u32, Frame>;

impl Frame {
    fn new(pid: u32, parent: Option<u32>, cross_site: Option<bool>) -> Self {
        Self {
            pid,
            parent: parent.and_then(NonZeroU32::new),
            root: Cell::new(None),
            depth: Cell::new(0),
            cross_site,
            other_origin: false,
        }
    }

    // Cache the resolved root inline, preserving the immediate parent for
    // renderer comparisons. The cached depth still counts against the full
    // path limit, regardless of the order in which frames are enumerated.
    fn resolve(&self, id: u32, frames: &Frames, remaining: u8) -> Option<(u32, u8)> {
        let Some(parent) = self.parent else {
            return Some((id, 0));
        };
        if let Some(root) = self.root.get() {
            let depth = self.depth.get();
            return (depth <= remaining).then_some((root.get(), depth));
        }
        let parent = parent.get();
        let (root, depth) =
            frames
                .get(&parent)?
                .resolve(parent, frames, remaining.checked_sub(1)?)?;
        self.root.set(NonZeroU32::new(root));
        self.depth.set(depth + 1);
        Some((root, depth + 1))
    }
}

// These keys exist only inside the COM callback. Neither host names nor source
// URLs travel with the sample or appear in diagnostics.
#[derive(PartialEq, Eq)]
struct Site {
    https: bool,
    host: Box<str>,
    ip: bool,
    port: u16,
    trailing_dot: bool,
}

impl Site {
    fn parse(source: &str) -> Option<Self> {
        let url = url::Url::parse(source).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let host = url.host_str()?;
        let trailing_dot = host.ends_with('.');
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.len() > 253 || host.split('.').any(str::is_empty) {
            return None;
        }
        Some(Self {
            https: url.scheme() == "https",
            host: host.into(),
            ip: url.domain().is_none(),
            port: url.port_or_known_default()?,
            trailing_dot,
        })
    }

    fn from_frame(info: &ICoreWebView2FrameInfo2) -> Option<Self> {
        let mut raw = PWSTR::null();
        unsafe { info.Source(&mut raw).ok()? };
        let _owner = CoTaskMemPWSTR::from(raw);
        if raw.is_null() {
            return None;
        }
        // Read only the serialized HTTP(S) authority. A long path or signed
        // media query should neither exhaust the budget nor enter the parser.
        // Source returns a NUL-terminated buffer owned above. Read sequentially
        // and stop at the first NUL, including while examining the prefix.
        let starts_with = |offset: usize, prefix: &[u8]| {
            prefix.iter().enumerate().all(|(index, expected)| {
                let unit = unsafe { *raw.0.add(offset + index) };
                unit != 0 && u8::try_from(unit).is_ok_and(|ch| ch.eq_ignore_ascii_case(expected))
            })
        };
        // A blob URL can carry a serialized HTTP(S) creator origin. Only
        // inspect that authority. Opaque blob:null and nested schemes remain
        // unknown. Advance past the prefix only after reading all five units.
        let offset = if starts_with(0, b"blob:") { 5 } else { 0 };
        let start = if starts_with(offset, b"https://") {
            8
        } else if starts_with(offset, b"http://") {
            7
        } else {
            return None;
        };
        for index in offset + start..=8192 {
            let unit = unsafe { *raw.0.add(index) };
            if offset != 0 && (unit <= 32 || (*b"@\\?#").map(u16::from).contains(&unit)) {
                return None;
            }
            if unit == 0 || (*b"/?#").map(u16::from).contains(&unit) {
                let authority =
                    unsafe { std::slice::from_raw_parts(raw.0.add(offset), index - offset) };
                return Self::parse(&String::from_utf16(authority).ok()?);
            }
        }
        None
    }

    fn crosses(&self, parent: &Self) -> Option<bool> {
        if self.https != parent.https {
            return Some(true);
        }
        if self.host == parent.host {
            return Some(false);
        }
        if self.ip || parent.ip {
            return Some(true);
        }
        // Distinct final label pairs cannot share a registrable domain.
        // Matching pairs may be public or private suffixes (e.g. co.uk).
        // Single-label names can still be distinguished from unrelated TLDs.
        // Leave shared suffixes and a bare label vs its subdomain unresolved.
        self.host
            .rsplit('.')
            .zip(parent.host.rsplit('.'))
            .take(2)
            .any(|(left, right)| left != right)
            .then_some(true)
    }
}

fn info_id(info: &ICoreWebView2FrameInfo2) -> Option<u32> {
    let mut id = 0;
    unsafe { info.FrameId(&mut id).ok()? };
    (id != 0).then_some(id)
}

fn collect(
    infos: ICoreWebView2ProcessExtendedInfoCollection,
    inspect_origins: bool,
) -> Option<Frames> {
    let mut frames = Frames::new();
    let mut sites = HashMap::new();
    // Pages control frame counts. Reject partial snapshots on any error or
    // limit, since even one omitted child could conceal a shared renderer.
    let mut remaining = FRAME_LIMIT;
    unsafe {
        let mut count = 0;
        infos.Count(&mut count).ok()?;
        for index in 0..count {
            let extended = infos.GetValueAtIndex(index).ok()?;
            let process = extended.ProcessInfo().ok()?;
            let mut kind = COREWEBVIEW2_PROCESS_KIND(-1);
            process.Kind(&mut kind).ok()?;
            if kind != COREWEBVIEW2_PROCESS_KIND_RENDERER {
                continue;
            }
            let mut pid = 0;
            process.ProcessId(&mut pid).ok()?;
            if pid <= 0 {
                return None;
            }
            let iter = extended.AssociatedFrameInfos().ok()?.GetIterator().ok()?;
            let mut more = BOOL::default();
            iter.HasCurrent(&mut more).ok()?;
            while more.as_bool() {
                remaining = remaining.checked_sub(1)?;
                let info = iter
                    .GetCurrent()
                    .ok()?
                    .cast::<ICoreWebView2FrameInfo2>()
                    .ok()?;
                let id = info_id(&info)?;
                let mut kind = COREWEBVIEW2_FRAME_KIND_UNKNOWN;
                info.FrameKind(&mut kind).ok()?;
                let (parent, pair) = match kind {
                    COREWEBVIEW2_FRAME_KIND_MAIN_FRAME => (None, None),
                    COREWEBVIEW2_FRAME_KIND_IFRAME
                    | COREWEBVIEW2_FRAME_KIND_EMBED
                    | COREWEBVIEW2_FRAME_KIND_OBJECT => {
                        let parent = info.ParentFrameInfo().ok()?.cast().ok()?;
                        let parent_id = info_id(&parent)?;
                        // Spend the source budget only on actual pairs. Use
                        // the parent from this snapshot even when its renderer
                        // appears later. Standalone tabs need no URL reads.
                        for (key, source) in [(parent_id, &parent), (id, &info)] {
                            if inspect_origins && sites.len() < 1024 {
                                sites.entry(key).or_insert_with(|| Site::from_frame(source));
                            }
                        }
                        let pair = sites
                            .get(&id)
                            .and_then(Option::as_ref)
                            .zip(sites.get(&parent_id).and_then(Option::as_ref));
                        (Some(parent_id), pair)
                    }
                    _ => return None,
                };
                let cross_site = pair.and_then(|(child, parent)| child.crosses(parent));
                let mut frame = Frame::new(pid as u32, parent, cross_site);
                // Player and chat subdomains can differ in origin even when
                // their site boundary is ambiguous. Keep the two groups
                // disjoint, using the existing bounded source reads.
                frame.other_origin =
                    cross_site != Some(true) && pair.is_some_and(|(child, parent)| child != parent);
                match frames.entry(id) {
                    Entry::Vacant(entry) => {
                        entry.insert(frame);
                    }
                    Entry::Occupied(entry) if entry.get() != &frame => {
                        return None;
                    }
                    _ => {}
                }
                iter.MoveNext(&mut more).ok()?;
            }
        }
    }
    Some(frames)
}

fn summarize(frames: Frames) -> Option<Summary> {
    // Resolve cross-process children by ID. Count every root, including
    // WebViews absent from the dialog, when determining whether a PID is shared.
    // Keep the counts on each distinct (PID, root) pair. The PID order also
    // exposes shared renderers and keeps each tab's sparse counts sorted.
    let mut owners = BTreeMap::<(u32, u32), Placement>::new();
    for (&id, frame) in &frames {
        let (root, _) = frame.resolve(id, &frames, 128)?;
        let placement = owners.entry((frame.pid, root)).or_default();
        if let Some(parent) = frame.parent {
            match frame.cross_site {
                Some(true) if frames.get(&parent.get())?.pid != frame.pid => {
                    placement.separate += 1;
                }
                Some(true) => placement.together += 1,
                _ if frame.other_origin => {
                    if frames.get(&parent.get())?.pid != frame.pid {
                        placement.other_origin_separate += 1;
                    } else {
                        placement.other_origin_together += 1;
                    }
                }
                Some(false) => {}
                None => placement.unknown += 1,
            }
        }
    }

    drop(frames);
    let mut result = Summary::new();
    let mut owners = owners.into_iter().peekable();
    let mut previous = None;
    while let Some(((pid, root), placement)) = owners.next() {
        let usage = result.entry(root).or_default();
        usage.pids.push(pid);
        if placement != Placement::default() {
            usage.placements.push((pid, placement));
        }
        usage.shared |=
            previous == Some(pid) || owners.peek().is_some_and(|((next, _), _)| *next == pid);
        previous = Some(pid);
    }
    Some(result)
}

fn account(mut summary: Summary, before: &Counters, after: &Counters) -> Summary {
    summary.retain(|_, usage| {
        let Some(total) = working_set(
            usage.pids.iter().copied(),
            usage.shared,
            |pid| before.get(&pid).map(|prior| prior.start),
            |pid| after.get(&pid).copied(),
        ) else {
            return false;
        };
        usage.working_set_bytes = total;
        true
    });
    summary
}

fn working_set(
    pids: impl IntoIterator<Item = u32>,
    shared: bool,
    before: impl Fn(u32) -> Option<u64>,
    after: impl Fn(u32) -> Option<Counter>,
) -> Option<Option<u64>> {
    let mut total = (!shared).then_some(0u64);
    for pid in pids {
        // Verify every PID even when shared or unreadable. A recycled child
        // invalidates both the RAM and the placement observations.
        let sample = after(pid)?;
        if before(pid) != Some(sample.start) {
            return None;
        }
        total = total.and_then(|sum| sum.checked_add(sample.bytes?));
    }
    Some(total)
}

#[cfg(test)]
fn attribute(frames: &Frames, before: &Counters, after: &Counters) -> Option<Summary> {
    Some(account(summarize(frames.clone())?, before, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pid: u32, parent: Option<u32>) -> Frame {
        Frame::new(pid, parent, None)
    }

    fn counters() -> Counters {
        [10, 20, 30]
            .into_iter()
            .map(|pid| {
                (
                    pid,
                    Counter {
                        start: 1,
                        bytes: Some(pid as u64),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn preview_resolves_target_pids_and_detects_sharing_through_other_frames() {
        let mut frames = Frames::from([
            (1, frame(10, None)),
            (2, frame(20, Some(1))),
            (3, frame(20, Some(2))),
            (4, frame(30, None)),
        ]);
        let target = HashSet::from([10, 20]);
        assert_eq!(
            preview_renderers(frames.clone(), 1),
            Some((target.clone(), false))
        );
        frames.insert(5, frame(20, Some(4)));
        assert_eq!(preview_renderers(frames.clone(), 1), Some((target, true)));
        assert!(preview_renderers(frames.clone(), 2).is_none());
        frames.remove(&4);
        assert!(preview_renderers(frames, 1).is_none());
    }

    #[test]
    fn addresses_use_the_scheme_and_leave_ambiguous_suffixes_unclassified() {
        let crosses =
            |child: &str, parent: &str| Site::parse(child)?.crosses(&Site::parse(parent)?);
        let page = "https://example.com";
        assert_eq!(crosses("https://EXAMPLE.com:9443/path", page), Some(false));
        assert_eq!(crosses("http://example.com", page), Some(true));
        assert_eq!(crosses("https://assets.example.net", page), Some(true));
        assert_eq!(crosses("https://static.example.com", page), None);
        assert_eq!(crosses("https://one.co.uk", "https://two.co.uk"), None);
        assert_eq!(
            crosses("https://127.0.0.1", "https://127.0.0.2"),
            Some(true)
        );
        assert_eq!(crosses("about:blank", page), None);
        assert_eq!(crosses("data:text/plain,example", page), None);
    }

    #[test]
    fn cross_site_placement_compares_immediate_parents_in_stable_trees() {
        let mut frames = Frames::from([
            (1, frame(10, None)),
            (2, frame(20, Some(1))),
            (3, frame(20, Some(2))),
            (4, frame(10, Some(3))),
        ]);
        for id in [2, 3] {
            frames.get_mut(&id).unwrap().cross_site = Some(true);
        }
        let usage = attribute(&frames, &counters(), &counters()).unwrap();
        assert_eq!(
            usage[&1].placement_for(20),
            Placement {
                separate: 1,
                together: 1,
                ..Placement::default()
            }
        );
        assert_eq!(
            usage[&1].placement_for(10),
            Placement {
                unknown: 1,
                ..Placement::default()
            }
        );
        assert_eq!(usage[&1].placement_for(30), Placement::default());
        let mut recycled = counters();
        recycled.get_mut(&20).unwrap().start = 2;
        assert!(attribute(&frames, &counters(), &recycled)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn nested_frames_count_a_process_once_and_use_the_current_working_set() {
        let frames = Frames::from([
            (1, frame(20, None)),
            (2, frame(10, Some(1))),
            (3, frame(10, Some(2))),
        ]);
        let mut current = counters();
        current.get_mut(&10).unwrap().bytes = Some(99);
        let usage = attribute(&frames, &counters(), &current).unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[&1].pids, [10, 20]);
        assert_eq!(usage[&1].working_set_bytes, Some(119));
        assert!(!usage[&1].shared);
    }

    #[test]
    fn sharing_a_subframe_process_suppresses_both_totals() {
        let frames = Frames::from([
            (1, frame(20, None)),
            (2, Frame::new(10, Some(1), Some(true))),
            (3, frame(10, None)),
        ]);
        let usage = attribute(&frames, &counters(), &counters()).unwrap();
        assert_eq!(usage[&1].pids, [10, 20]);
        assert_eq!(usage[&3].pids, [10]);
        assert_eq!(usage[&1].placement_for(10).separate, 1);
        assert_eq!(usage[&1].placement_for(20), Placement::default());
        assert_eq!(usage[&3].placement_for(10), Placement::default());
        for root in [1, 3] {
            assert!(usage[&root].shared);
            assert_eq!(usage[&root].working_set_bytes, None);
        }
    }

    #[test]
    fn unreadable_counters_and_recycled_child_pids_never_show_partial_ram() {
        let frames = Frames::from([
            (1, frame(10, None)),
            (2, frame(20, Some(1))),
            (3, frame(30, None)),
        ]);
        let mut current = counters();
        current.get_mut(&20).unwrap().bytes = None;
        let usage = attribute(&frames, &counters(), &current).unwrap();
        assert_eq!(usage[&1].working_set_bytes, None);
        assert!(!usage[&1].shared);
        current.get_mut(&20).unwrap().start = 2;
        let usage = attribute(&frames, &counters(), &current).unwrap();
        assert!(!usage.contains_key(&1));
        assert_eq!(usage[&3].working_set_bytes, Some(30));
    }

    #[test]
    fn missing_or_cyclic_parent_cannot_establish_exclusive_ownership() {
        for parent in [1, 2] {
            let frames = Frames::from([(1, frame(10, Some(parent)))]);
            assert!(attribute(&frames, &counters(), &counters()).is_none());
        }
    }
}
