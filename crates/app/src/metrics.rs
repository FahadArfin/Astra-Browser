//! Count the UI, this WebView2 environment and our active Servo hosts. A renderer
//! can serve several tabs, and multiple renderers can serve a single tab.
pub mod adapter;
pub mod attribution;
pub mod gpu_snapshot;
mod isolation;
mod network;
pub(crate) mod players;
mod roles;
pub mod trend;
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
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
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
    pub dedicated_gpu_bytes: Option<u64>,
    pub shared_gpu_bytes: Option<u64>,
    pub tcp_connections: Option<u32>,
}

impl Row {
    /// Only the PID inspector requests token information. A refresh or memory
    /// pressure sample never opens a token or retains token information.
    pub fn inspection_detail(&self, env: Option<&ICoreWebView2Environment>) -> String {
        let mut detail = self.detail.clone();
        if matches!(self.role.as_str(), "Renderer" | "Extension renderer") {
            detail.push_str("\r\n\r\n");
            detail.push_str(
                self.renderer_token(env)
                    .as_deref()
                    .unwrap_or("Renderer token information unavailable."),
            );
        }
        detail
    }

    fn renderer_token(&self, env: Option<&ICoreWebView2Environment>) -> Option<String> {
        let start = self.started_at?;
        // Reconfirm ownership in this environment, then reject PID reuse.
        // Both the creation time and the token come from the same handle.
        if processes(env).get(&self.pid)?.description.0 != "Renderer" {
            return None;
        }
        let process = Process::open(self.pid)?;
        if process.times()?.start != start {
            return None;
        }
        isolation::observation(&process)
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
    let mut result = BTreeMap::from([(
        std::process::id(),
        Listing::new("Browser UI", "Astra native host"),
    )]);
    players::extend(&mut result);
    let Some(runtime) = env.and_then(|e| e.cast::<ICoreWebView2Environment8>().ok()) else {
        return result;
    };
    // Keep COM enumeration on the owning UI apartment. Processes may exit
    // between enumeration and querying individual counters.
    unsafe {
        let Ok(infos) = runtime.GetProcessInfos() else {
            return result;
        };
        let mut count = 0;
        if infos.Count(&mut count).is_err() {
            return result;
        }
        for index in 0..count {
            let Ok(info) = infos.GetValueAtIndex(index) else {
                continue;
            };
            let mut pid = 0;
            if info.ProcessId(&mut pid).is_err() || pid <= 0 {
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
    }
    result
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

/// Total readable private commit in MiB and system physical memory load in %.
/// The pressure monitor never starts GPU sampling or resets CPU baselines.
pub fn memory(env: Option<&ICoreWebView2Environment>) -> (u64, u32) {
    let total = processes(env)
        .into_iter()
        .filter_map(|(pid, listing)| listing.open(pid)?.counters())
        .map(|c| c.PrivateUsage as u64)
        .sum::<u64>();
    (total / (1024 * 1024), system_memory_load())
}

fn system_memory_load() -> u32 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        status.dwMemoryLoad
    } else {
        0
    }
}

struct Sample {
    start: u64,
    cpu_ticks: u64,
    at: Instant,
    tcp: network::Snapshot,
}

const MAX_AGE: Duration = Duration::from_secs(10);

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
    gpu: Option<GpuWorker>,
    network_table: network::Table,
}

impl ProcessSampler {
    pub fn new() -> Self {
        Self {
            previous: HashMap::new(),
            gpu: GpuWorker::start(),
            network_table: network::Table::default(),
        }
    }

    pub fn rows(&mut self, env: Option<&ICoreWebView2Environment>) -> Vec<Row> {
        let processes = processes(env);
        let mut result = Vec::with_capacity(processes.len());
        let mut current = HashMap::with_capacity(processes.len());
        let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        for (pid, listing) in processes {
            let (role, detail) = listing.description;
            let mut row = Row {
                pid,
                role: role.into(),
                detail: detail.into(),
                ..Row::default()
            };
            if let Some(process) = listing.open(pid) {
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
        roles::update(&current, &mut result);
        if let Some(worker) = self.gpu.as_mut() {
            worker.refresh(&current, &mut result);
        }
        network::collect(
            &mut current,
            &self.previous,
            &mut result,
            &mut self.network_table,
        );
        self.previous = current;
        result
    }
}

#[derive(Default)]
struct GpuUsage {
    dedicated: Option<u64>,
    shared: Option<u64>,
    decode: Option<f64>,
    codec: Option<f64>,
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
                while let Ok(mut targets) = incoming.recv() {
                    let at = Instant::now();
                    let rate_ready =
                        previous.is_some_and(|last| at.duration_since(last) <= MAX_AGE);
                    previous = query.sample(&mut targets, rate_ready).then_some(at);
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
        if at.elapsed() > MAX_AGE {
            return;
        }
        for row in rows {
            let Some((start, usage)) = readings.get(&row.pid) else {
                continue;
            };
            if samples.get(&row.pid).map(|s| s.start) == Some(*start) {
                row.dedicated_gpu_bytes = usage.dedicated;
                row.shared_gpu_bytes = usage.shared;
                if let Some(percent) = usage.decode {
                    row.detail.push_str(&format!(
                        "\r\nBusiest video decode engine for this process {percent:.1}%"
                    ));
                } else if let Some(percent) = usage.codec {
                    row.detail.push_str(&format!("\r\nBusiest video codec engine for this process {percent:.1}% (decoder status unavailable)"));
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
        read_counter(self.dedicated, Counter::Dedicated, targets);
        read_counter(self.shared, Counter::Shared, targets);
        if rate_ready {
            read_counter(self.engines, Counter::Engine, targets);
        }
        true
    }
}

fn instance_pid(name: &str) -> Option<u32> {
    let (pid, _) = name.strip_prefix("pid_")?.split_once("_luid_")?;
    pid.parse().ok()
}

enum Counter {
    Dedicated,
    Shared,
    Engine,
}

fn record_engine(usage: &mut GpuUsage, name: &str, percent: f64) {
    if !(0.0..=100.0).contains(&percent) {
        return;
    }
    let Some((_, kind)) = name.rsplit_once("_engtype_") else {
        return;
    };
    // Several engines can run simultaneously. Their sum isn't a percentage.
    let peak =
        if kind.eq_ignore_ascii_case("VideoDecode") || kind.eq_ignore_ascii_case("Video Decode") {
            &mut usage.decode
        } else if kind.eq_ignore_ascii_case("Video Codec Engine") {
            &mut usage.codec
        } else {
            return;
        };
    *peak = Some(percent.max(peak.unwrap_or_default()));
}

fn read_counter(counter: PDH_HCOUNTER, kind: Counter, targets: &mut GpuMap) {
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
        let mut items = vec![Item::default(); (bytes as usize).div_ceil(size_of::<Item>())];
        if PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, items.as_mut_ptr())
            != 0
        {
            return;
        }
        for item in items.iter().take(count as usize) {
            if item.szName.is_null()
                || !matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                )
            {
                continue;
            }
            let Ok(name) = PWSTR(item.szName).to_string() else {
                continue;
            };
            let Some((_, usage)) = instance_pid(&name).and_then(|pid| targets.get_mut(&pid)) else {
                continue;
            };
            let value = item.FmtValue.Anonymous;
            let counter = match kind {
                Counter::Engine => {
                    record_engine(usage, &name, value.doubleValue);
                    continue;
                }
                Counter::Dedicated => &mut usage.dedicated,
                Counter::Shared => &mut usage.shared,
            };
            if let Ok(bytes) = u64::try_from(value.largeValue) {
                *counter = Some(counter.unwrap_or_default().saturating_add(bytes));
            }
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
    fn codec_activity_is_not_evidence_of_decode() {
        let mut usage = GpuUsage::default();
        record_engine(&mut usage, "pid_42_engtype_Video Codec Engine", 70.0);
        record_engine(&mut usage, "pid_42_engtype_3D", 55.0);
        assert_eq!(usage.decode, None);
        assert_eq!(usage.codec, Some(70.0));
        record_engine(&mut usage, "pid_42_engtype_VideoDecode", 30.0);
        record_engine(&mut usage, "pid_42_engtype_VideoDecode", 20.0);
        assert_eq!(usage.decode, Some(30.0));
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
        assert!(memory(None).1 <= 100);
        assert!(sampler.rows(None)[0]
            .cpu
            .is_some_and(|cpu| (0.0..=100.0).contains(&cpu)));
    }
}
