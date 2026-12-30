//! Count the UI, this WebView2 environment and our active Servo hosts. A renderer
//! can serve several tabs, and multiple renderers can serve a single tab.
pub mod adapter;
pub mod attribution;
pub mod gpu_snapshot;
pub(crate) mod interface_traffic;
mod isolation;
mod network;
pub(crate) mod players;
pub(super) mod reclaim;
mod roles;
pub mod trend;
use model::lifecycle::SystemMemory;
use std::{
    collections::{BTreeMap, HashMap},
    mem::size_of,
    ptr::{null, null_mut},
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{Interface, PWSTR};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE},
    System::{
        Performance::*,
        ProcessStatus::{
            K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
            PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
        },
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{
            GetActiveProcessorCount, GetProcessTimes, OpenProcess, ALL_PROCESSOR_GROUPS,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub pid: u32,
    pub started_at: Option<u64>,
    pub role: String,
    pub detail: String,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub committed_bytes: u64,
    pub memory_available: bool,
    pub private_available: bool,
    pub cpu: Option<f64>,
    pub dedicated_gpu: Option<GpuMemory>,
    pub shared_gpu: Option<GpuMemory>,
    pub video_decode: Option<f64>,
    pub video_codec: Option<f64>,
    pub gpu_sampled_at: Option<Instant>,
    pub tcp_connections: Option<u32>,
    pub tcp_rate: Option<f64>,
    pub priority: Option<&'static str>,
}

impl Row {
    /// Only the PID inspector requests token information. A refresh or memory
    /// pressure sample never opens a token or retains token information.
    pub fn inspection_detail(&self, env: Option<&ICoreWebView2Environment>) -> String {
        let mut detail = self.detail.clone();
        if let Some(role) = isolation::Role::from_label(&self.role) {
            detail.push_str("\r\n\r\n");
            match self
                .started_at
                .and_then(|start| isolation::inspect(env, self.pid, start, role))
            {
                Some(observations) => detail.push_str(&observations),
                None => detail.push_str(role.unavailable()),
            }
        }
        detail
    }
}

type Description = (&'static str, &'static str);

fn describe(kind: COREWEBVIEW2_PROCESS_KIND) -> Description {
    match kind {
        COREWEBVIEW2_PROCESS_KIND_BROWSER => ("Browser", "Shared WebView2 runtime"),
        COREWEBVIEW2_PROCESS_KIND_RENDERER => ("Renderer", "May serve multiple tabs or frames"),
        COREWEBVIEW2_PROCESS_KIND_GPU => ("GPU", "Shared graphics and media services"),
        COREWEBVIEW2_PROCESS_KIND_UTILITY => ("Utility", "Shared service, subtype unavailable"),
        COREWEBVIEW2_PROCESS_KIND_SANDBOX_HELPER => ("Sandbox helper", "WebView2 security"),
        COREWEBVIEW2_PROCESS_KIND_PPAPI_BROKER => ("Plugin broker", "WebView2 PPAPI"),
        COREWEBVIEW2_PROCESS_KIND_PPAPI_PLUGIN => ("Plugin", "WebView2 PPAPI"),
        _ => ("WebView2", "Process type unavailable"),
    }
}

struct Listing {
    description: Description,
    // Servo observations belong to this exact child. No search by image name.
    launched_at: Option<u64>,
}

impl Listing {
    fn new(role: &'static str, detail: &'static str) -> Self {
        Self {
            description: (role, detail),
            launched_at: None,
        }
    }

    fn open(&self, pid: u32) -> Option<Process> {
        let process = Process::open(pid)?;
        if let Some(expected) = self.launched_at {
            if process.times()?.start != expected {
                return None;
            }
        }
        Some(process)
    }
}

fn processes(env: Option<&ICoreWebView2Environment>) -> BTreeMap<u32, Listing> {
    process_listing(env).0
}

fn process_listing(env: Option<&ICoreWebView2Environment>) -> (BTreeMap<u32, Listing>, bool) {
    let mut result = BTreeMap::from([(
        std::process::id(),
        Listing::new("Browser UI", "Astra native host"),
    )]);
    players::extend(&mut result);
    let Some(runtime) = env.and_then(|e| e.cast::<ICoreWebView2Environment8>().ok()) else {
        return (result, env.is_none());
    };
    // Keep COM enumeration on the owning UI apartment. Processes may exit
    // between enumeration and querying individual counters.
    unsafe {
        let Ok(infos) = runtime.GetProcessInfos() else {
            return (result, false);
        };
        let mut count = 0;
        if infos.Count(&mut count).is_err() {
            return (result, false);
        }
        let mut complete = true;
        for index in 0..count {
            let Ok(info) = infos.GetValueAtIndex(index) else {
                complete = false;
                continue;
            };
            let mut pid = 0;
            if info.ProcessId(&mut pid).is_err() || pid <= 0 {
                complete = false;
                continue;
            }
            let mut kind = COREWEBVIEW2_PROCESS_KIND(-1);
            let description = if info.Kind(&mut kind).is_ok() {
                describe(kind)
            } else {
                describe(COREWEBVIEW2_PROCESS_KIND(-1))
            };
            result
                .entry(pid as u32)
                .or_insert_with(|| Listing::new(description.0, description.1));
        }
        (result, complete)
    }
}

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Process {
    fn open(pid: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        (!handle.is_null()).then(|| Self(handle))
    }

    fn committed_bytes(&self) -> Option<u64> {
        let bytes = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: bytes,
            ..Default::default()
        };
        let data = std::ptr::addr_of_mut!(counters).cast();
        (unsafe { K32GetProcessMemoryInfo(self.0, data, bytes) } != 0)
            .then_some(counters.PrivateUsage as u64)
    }

    fn counters(&self) -> Option<PROCESS_MEMORY_COUNTERS_EX2> {
        // Older Windows builds support only the EX prefix. Preserve a sentinel
        // for private working set instead of treating the full working set as private.
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
            PrivateWorkingSetSize: usize::MAX,
            ..Default::default()
        };
        let data = std::ptr::addr_of_mut!(counters).cast();
        for bytes in [
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>(),
        ] {
            if unsafe { K32GetProcessMemoryInfo(self.0, data, bytes as u32) } != 0 {
                if counters.cb < size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32 {
                    counters.PrivateWorkingSetSize = usize::MAX;
                }
                return Some(counters);
            }
        }
        None
    }

    fn times(&self) -> Option<Sample> {
        Self::read_times(self.0)
    }

    fn read_times(handle: HANDLE) -> Option<Sample> {
        fn ticks(t: FILETIME) -> u64 {
            (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
        }
        let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
        // Exit time is unspecified for a running process.
        if unsafe { GetProcessTimes(handle, &mut start, &mut end, &mut kernel, &mut user) } == 0 {
            return None;
        }
        Some(Sample {
            start: ticks(start),
            cpu_ticks: ticks(kernel) + ticks(user),
            at: Instant::now(),
            tcp: network::Snapshot::default(),
        })
    }
}

/// Total readable private commit in MiB and current Windows memory counters.
pub fn memory(env: Option<&ICoreWebView2Environment>) -> (u64, SystemMemory) {
    let total = processes(env)
        .into_iter()
        .filter_map(|(pid, listing)| listing.open(pid)?.committed_bytes())
        .fold(0u64, u64::saturating_add);
    (total / (1024 * 1024), system_memory())
}

/// System commit can approach its limit while physical RAM is still available.
pub(super) fn system_memory() -> SystemMemory {
    let mut system = physical_memory();
    let bytes = size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut info = PERFORMANCE_INFORMATION {
        cb: bytes,
        ..Default::default()
    };
    if unsafe { K32GetPerformanceInfo(&mut info, bytes) } == 0 || info.CommitLimit == 0 {
        return system;
    }
    // Both counters use pages. Compare the ratio directly and clamp before
    // conversion in case the limit moves during sampling.
    let commit = info.CommitTotal.min(info.CommitLimit) as u128;
    system.commit_used_percent = (commit * 100 / info.CommitLimit as u128) as u32;
    system
}

fn physical_memory() -> SystemMemory {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        SystemMemory {
            physical_used_percent: status.dwMemoryLoad,
            physical_total_bytes: status.ullTotalPhys,
            physical_available_bytes: status.ullAvailPhys,
            ..Default::default()
        }
    } else {
        SystemMemory::default()
    }
}

struct Sample {
    start: u64,
    cpu_ticks: u64,
    at: Instant,
    tcp: network::Snapshot,
}

const MAX_AGE: Duration = Duration::from_secs(10);
const MAX_GPU_AGE: Duration = Duration::from_secs(5);

impl Sample {
    fn cpu_percent(&self, previous: &Self, cores: u32) -> Option<f64> {
        let elapsed = self.at.checked_duration_since(previous.at)?;
        if previous.start != self.start || cores == 0 || elapsed.is_zero() || elapsed > MAX_AGE {
            return None;
        }
        let ticks = self.cpu_ticks.checked_sub(previous.cpu_ticks)?;
        // GetProcessTimes uses 100 ns units summed across logical processors.
        Some((ticks as f64 / (100_000.0 * elapsed.as_secs_f64() * cores as f64)).min(100.0))
    }
}

/// The dialog owns both baselines and the PDH channel. Closing it releases
/// network identities and lets the worker exit without blocking the UI.
pub struct ProcessSampler {
    previous: HashMap<u32, Sample>,
    current: HashMap<u32, Sample>,
    gpu: Option<GpuWorker>,
    network_table: network::Table,
}

impl ProcessSampler {
    pub fn new() -> Self {
        Self {
            previous: HashMap::new(),
            current: HashMap::new(),
            gpu: GpuWorker::start(),
            network_table: network::Table::default(),
        }
    }

    pub fn rows(&mut self, env: Option<&ICoreWebView2Environment>) -> Vec<Row> {
        let processes = processes(env);
        let mut result = Vec::with_capacity(processes.len());
        let current = &mut self.current;
        current.reserve(processes.len());
        let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        for (pid, listing) in processes {
            let process = listing.open(pid);
            // An owned launch description only applies to the original process.
            if listing.launched_at.is_some() && process.is_none() {
                continue;
            }
            let (role, detail) = listing.description;
            let mut row = Row {
                pid,
                role: role.into(),
                detail: detail.into(),
                ..Row::default()
            };
            if let Some(process) = process {
                use windows_sys::Win32::System::Threading::*;
                row.priority = match unsafe { GetPriorityClass(process.0) } {
                    IDLE_PRIORITY_CLASS => Some("Low"),
                    BELOW_NORMAL_PRIORITY_CLASS => Some("Below normal"),
                    NORMAL_PRIORITY_CLASS => Some("Normal"),
                    ABOVE_NORMAL_PRIORITY_CLASS => Some("Above normal"),
                    HIGH_PRIORITY_CLASS => Some("High"),
                    REALTIME_PRIORITY_CLASS => Some("Realtime"),
                    _ => None,
                };
                if let Some(c) = process.counters() {
                    row.memory_available = true;
                    row.working_set_bytes = c.WorkingSetSize as u64;
                    row.committed_bytes = c.PrivateUsage as u64;
                    if c.PrivateWorkingSetSize != usize::MAX {
                        row.private_available = true;
                        row.private_bytes = c.PrivateWorkingSetSize as u64;
                    }
                }
                if let Some(sample) = process.times() {
                    row.started_at = Some(sample.start);
                    row.cpu = self
                        .previous
                        .get(&pid)
                        .and_then(|last| sample.cpu_percent(last, cores));
                    current.insert(pid, sample);
                }
            }
            result.push(row);
        }
        roles::update(current, &mut result);
        if let Some(worker) = self.gpu.as_mut() {
            worker.refresh(current, &mut result);
        }
        network::collect(
            current,
            &self.previous,
            &mut result,
            &mut self.network_table,
        );
        // Keep both buffers for the next refresh. Retain samples only for the
        // immediately preceding refresh so exited PIDs cannot supply baselines.
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuMemory {
    Measured(u64),
    AtLeast(u64),
}

impl GpuMemory {
    pub fn bytes(self) -> u64 {
        match self {
            Self::Measured(bytes) | Self::AtLeast(bytes) => bytes,
        }
    }

    pub fn mib_label(self) -> String {
        match self {
            Self::Measured(bytes) => format!("{:.1}", bytes as f64 / 1_048_576.0),
            Self::AtLeast(bytes) => {
                // Round down so the displayed bound never exceeds the sample.
                let tenths = u128::from(bytes) * 10 / 1_048_576;
                format!("≥{}.{:01}", tenths / 10, tenths % 10)
            }
        }
    }

    pub fn measured(self) -> Option<u64> {
        match self {
            Self::Measured(bytes) => Some(bytes),
            Self::AtLeast(_) => None,
        }
    }
}

#[derive(Default)]
struct GpuMemoryCounter {
    largest: Option<u64>,
    uncertain: bool,
}

impl GpuMemoryCounter {
    fn record(&mut self, bytes: Option<u64>) {
        if let Some(bytes) = bytes {
            self.uncertain |= bytes > 0 && self.largest.is_some_and(|largest| largest > 0);
            self.largest = Some(bytes.max(self.largest.unwrap_or_default()));
        } else {
            self.uncertain = true;
        }
    }

    fn reading(&self) -> Option<GpuMemory> {
        let bytes = self.largest?;
        if self.uncertain {
            // Allocations may occur in more than one counter instance.
            // The largest instance is a conservative bound without duplication.
            (bytes > 0).then_some(GpuMemory::AtLeast(bytes))
        } else {
            Some(GpuMemory::Measured(bytes))
        }
    }
}

#[derive(Default)]
struct GpuUsage {
    dedicated: GpuMemoryCounter,
    shared: GpuMemoryCounter,
    decode: Option<f64>,
    codec: Option<f64>,
}

fn retain_video_rate(usage: &mut GpuUsage, start: u64, previous_start: Option<u64>) {
    if previous_start != Some(start) {
        usage.decode = None;
        usage.codec = None;
    }
}

// A sample can arrive after process termination. Check both PID and creation
// time before displaying it, even if the OS has already recycled that PID.
type GpuMap = HashMap<u32, (u64, GpuUsage)>;

struct GpuWorker {
    request: SyncSender<GpuMap>,
    response: Receiver<(Instant, GpuMap)>,
    latest: Option<(Instant, GpuMap)>,
}

impl GpuWorker {
    fn start() -> Option<Self> {
        let (request, incoming) = sync_channel(1);
        let (outgoing, response) = sync_channel(1);
        std::thread::Builder::new()
            .name("gpu-counters".into())
            .spawn(move || {
                let Some(query) = GpuQuery::open() else {
                    return;
                };
                let mut previous = None;
                let mut baseline = HashMap::new();
                while let Ok(mut targets) = incoming.recv() {
                    let at = Instant::now();
                    let rate_ready =
                        previous.is_some_and(|last| at.duration_since(last) <= MAX_GPU_AGE);
                    let collected = query.sample(&mut targets, rate_ready);
                    if rate_ready && collected {
                        for (&pid, (start, usage)) in &mut targets {
                            retain_video_rate(usage, *start, baseline.get(&pid).copied());
                        }
                    }
                    baseline.clear();
                    if collected {
                        baseline.extend(targets.iter().map(|(&pid, &(start, _))| (pid, start)));
                    }
                    previous = collected.then_some(at);
                    if outgoing.send((at, targets)).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            request,
            response,
            latest: None,
        })
    }

    fn refresh(&mut self, samples: &HashMap<u32, Sample>, rows: &mut [Row]) {
        while let Ok(reading) = self.response.try_recv() {
            self.latest = Some(reading);
        }
        let targets = samples
            .iter()
            .map(|(&pid, s)| (pid, (s.start, GpuUsage::default())))
            .collect();
        let _ = self.request.try_send(targets);
        let Some((at, readings)) = &self.latest else {
            return;
        };
        if at.elapsed() > MAX_GPU_AGE {
            return;
        }
        for row in rows {
            let Some((start, usage)) = readings.get(&row.pid) else {
                continue;
            };
            if samples.get(&row.pid).map(|s| s.start) == Some(*start) {
                row.dedicated_gpu = usage.dedicated.reading();
                row.shared_gpu = usage.shared.reading();
                row.video_decode = usage.decode;
                row.video_codec = usage.codec;
                if row.dedicated_gpu.is_some()
                    || row.shared_gpu.is_some()
                    || row.video_decode.is_some()
                    || row.video_codec.is_some()
                {
                    row.gpu_sampled_at = Some(*at);
                }
            }
        }
    }
}

struct GpuQuery {
    query: PDH_HQUERY,
    dedicated: PDH_HCOUNTER,
    shared: PDH_HCOUNTER,
    engines: PDH_HCOUNTER,
}

impl Drop for GpuQuery {
    fn drop(&mut self) {
        // PDH closes the counters owned by the query too.
        unsafe { PdhCloseQuery(self.query) };
    }
}

impl GpuQuery {
    fn open() -> Option<Self> {
        let mut query = null_mut();
        if unsafe { PdhOpenQueryW(null(), 0, &mut query) } != 0 {
            return None;
        }
        let counter = |path: &str| {
            let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
            let mut handle = null_mut();
            if unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut handle) } == 0 {
                handle
            } else {
                null_mut()
            }
        };
        Some(Self {
            query,
            dedicated: counter(r"\GPU Process Memory(*)\Dedicated Usage"),
            shared: counter(r"\GPU Process Memory(*)\Shared Usage"),
            engines: counter(r"\GPU Engine(*)\Utilization Percentage"),
        })
    }

    fn sample(&self, targets: &mut GpuMap, rate_ready: bool) -> bool {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return false;
        }
        // Reuse scratch across counters and release it after each refresh.
        let mut items = Vec::new();
        read_counter(self.dedicated, Counter::Dedicated, targets, &mut items);
        read_counter(self.shared, Counter::Shared, targets, &mut items);
        if rate_ready {
            read_counter(self.engines, Counter::Engine, targets, &mut items);
        }
        true
    }
}

fn instance_pid(name: &str) -> Option<u32> {
    let (pid, _) = name.strip_prefix("pid_")?.split_once('_')?;
    if !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    pid.parse().ok().filter(|&pid| pid != 0)
}

fn strip_instance_suffix(name: &str) -> Option<&str> {
    match name.split_once('#') {
        Some((base, suffix)) if suffix.parse::<u32>().is_ok() => Some(base),
        Some(_) => None,
        None => Some(name),
    }
}

fn adapter_instance(name: &str) -> Option<()> {
    let (_, instance) = name.strip_prefix("pid_")?.split_once('_')?;
    let adapter = instance.strip_prefix("luid_")?;
    let (luid, index) = adapter.split_once("_phys_")?;
    let (high, low) = luid.split_once('_')?;
    u32::from_str_radix(high.strip_prefix("0x")?, 16).ok()?;
    u32::from_str_radix(low.strip_prefix("0x")?, 16).ok()?;
    index.parse::<u32>().ok()?;
    Some(())
}

fn gpu_engine_label(name: &str) -> Option<&'static str> {
    let (instance, kind) = name.split_once("_engtype_")?;
    let (adapter, index) = instance.rsplit_once("_eng_")?;
    adapter_instance(adapter)?;
    index.parse::<u32>().ok()?;
    let kind = strip_instance_suffix(kind)?
        .trim()
        .trim_end_matches(|ch: char| ch.is_ascii_digit());
    // These provider names are ASCII. Normalize the short known spellings
    // without allocating a second String for every matching PDH engine.
    let mut normalized = [0; 32];
    let mut len = 0;
    for byte in kind.bytes().filter(|b| !matches!(b, b' ' | b'_' | b'-')) {
        *normalized.get_mut(len)? = byte.to_ascii_lowercase();
        len += 1;
    }
    match &normalized[..len] {
        b"3d" => Some("3D"),
        b"compute" => Some("Compute"),
        b"copy" => Some("Copy"),
        b"videodecode" | b"videodecodeengine" => Some("Video decode"),
        b"videoencode" | b"videoencodeengine" => Some("Video encode"),
        b"videocodec" | b"videocodecengine" => Some("Video codec (combined)"),
        b"videoprocessing" => Some("Video processing"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Counter {
    Dedicated,
    Shared,
    Engine,
}

fn record_engine(usage: &mut GpuUsage, name: &str, percent: f64) {
    if !(0.0..=100.0).contains(&percent) {
        return;
    }
    let peak = match gpu_engine_label(name) {
        Some("Video decode") => &mut usage.decode,
        Some("Video codec (combined)") => &mut usage.codec,
        _ => return,
    };
    // Several engines can run simultaneously. Report the busiest one.
    *peak = Some(percent.max(peak.unwrap_or_default()));
}

fn read_counter(
    counter: PDH_HCOUNTER,
    kind: Counter,
    targets: &mut GpuMap,
    items: &mut Vec<PDH_FMT_COUNTERVALUE_ITEM_W>,
) {
    if counter.is_null() {
        return;
    }
    let mut bytes = 0;
    let mut count = 0;
    // Defined in pdh.h, absent from windows-sys 0.61. Preserve raw bytes.
    const PDH_FMT_NOSCALE: u32 = 0x1000;
    let format = match kind {
        Counter::Engine => PDH_FMT_DOUBLE,
        _ => PDH_FMT_LARGE | PDH_FMT_NOSCALE,
    };
    // The buffer contains aligned items followed by their UTF-16 names. Keep
    // it alive until all valid names have been read. Skip failed snapshots.
    unsafe {
        if PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, null_mut())
            != PDH_MORE_DATA
            || bytes == 0
            || bytes > 16 * 1024 * 1024
        {
            return;
        }
        type Item = PDH_FMT_COUNTERVALUE_ITEM_W;
        items.resize(
            (bytes as usize).div_ceil(size_of::<Item>()),
            Item::default(),
        );
        if PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, items.as_mut_ptr())
            != 0
            || count as usize > items.len()
        {
            return;
        }
        for item in items.iter().take(count as usize) {
            if item.szName.is_null() {
                continue;
            }
            let Ok(name) = PWSTR(item.szName).to_string() else {
                continue;
            };
            let Some((_, usage)) = instance_pid(&name).and_then(|pid| targets.get_mut(&pid)) else {
                continue;
            };
            let valid = matches!(
                item.FmtValue.CStatus,
                PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
            );
            let value = item.FmtValue.Anonymous;
            let counter = match kind {
                Counter::Engine => {
                    if valid {
                        record_engine(usage, &name, value.doubleValue);
                    }
                    continue;
                }
                Counter::Dedicated => &mut usage.dedicated,
                Counter::Shared => &mut usage.shared,
            };
            let bytes = (valid
                && strip_instance_suffix(&name)
                    .and_then(adapter_instance)
                    .is_some())
            .then(|| u64::try_from(value.largeValue).ok())
            .flatten();
            counter.record(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_cpu_accounts_for_cores_and_pid_reuse() {
        let previous = Sample {
            start: 3,
            cpu_ticks: 0,
            at: Instant::now(),
            tcp: network::Snapshot::default(),
        };
        let mut current = Sample {
            start: 3,
            cpu_ticks: 10_000_000,
            at: previous.at + Duration::from_secs(1),
            tcp: network::Snapshot::default(),
        };
        assert_eq!(current.cpu_percent(&previous, 4), Some(25.0));
        current.start += 1;
        assert_eq!(current.cpu_percent(&previous, 4), None);
    }

    #[test]
    fn only_accept_exact_gpu_process_prefixes() {
        assert_eq!(
            instance_pid("pid_123_luid_0x00000000_0x00013807_phys_0"),
            Some(123)
        );
        assert_eq!(instance_pid("_Total"), None);
        assert_eq!(instance_pid("pid_1234bad_luid_0x00000000"), None);
    }

    #[test]
    fn video_rates_use_independent_engines_and_a_stable_process_baseline() {
        let instance = "pid_42_luid_0x0_0xf_phys_0_eng_0_engtype_";
        let mut usage = GpuUsage::default();
        record_engine(&mut usage, &format!("{instance}VideoCodecEngine#2"), 70.0);
        record_engine(&mut usage, &format!("{instance}3D"), 55.0);
        assert_eq!(usage.decode, None);
        assert_eq!(usage.codec, Some(70.0));
        record_engine(&mut usage, &format!("{instance}Video Decode 1"), 30.0);
        record_engine(&mut usage, &format!("{instance}VideoDecode"), 20.0);
        retain_video_rate(&mut usage, 100, Some(100));
        assert_eq!(usage.decode, Some(30.0));
        assert_eq!(usage.codec, Some(70.0));
        retain_video_rate(&mut usage, 100, Some(99));
        assert_eq!(usage.decode, None);
        assert_eq!(usage.codec, None);
    }

    #[test]
    fn gpu_memory_reports_only_supported_totals_or_lower_bounds() {
        let mut counter = GpuMemoryCounter::default();
        assert_eq!(counter.reading(), None);
        counter.record(Some(0));
        assert_eq!(counter.reading(), Some(GpuMemory::Measured(0)));
        counter.record(Some(512));
        assert_eq!(counter.reading(), Some(GpuMemory::Measured(512)));
        counter.record(Some(1024));
        assert_eq!(counter.reading(), Some(GpuMemory::AtLeast(1024)));

        let mut partial = GpuMemoryCounter::default();
        partial.record(None);
        partial.record(Some(0));
        assert_eq!(partial.reading(), None);
        partial.record(Some(512));
        assert_eq!(partial.reading(), Some(GpuMemory::AtLeast(512)));
        assert_eq!(GpuMemory::AtLeast(1_110_000).mib_label(), "≥1.0");
    }

    #[test]
    fn native_host_is_measured_without_webview() {
        let mut sampler = ProcessSampler::new();
        let snapshot = sampler.rows(None);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].pid, std::process::id());
        assert!(snapshot[0].memory_available);
        assert!(snapshot[0].committed_bytes > 0);
        assert!(snapshot[0].working_set_bytes > 0);
        assert_eq!(snapshot[0].cpu, None);
        let (_, system) = memory(None);
        assert!(system.physical_used_percent <= 100 && system.commit_used_percent <= 100);
        assert!(system.physical_available_bytes <= system.physical_total_bytes);
        assert!(sampler.rows(None)[0]
            .cpu
            .is_some_and(|cpu| (0.0..=100.0).contains(&cpu)));
    }
}
