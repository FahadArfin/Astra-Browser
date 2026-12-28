//! On-demand GPU memory and engine usage, independent of Task Manager.
#[path = "composition.rs"]
mod composition;

use super::{instance_pid, players, processes, GpuMap, GpuQuery, GpuUsage, Process};
use std::{
    collections::{BTreeMap, HashMap},
    mem::size_of,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{sync_channel, Receiver},
    },
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use windows::core::PWSTR;
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{Performance::*, SystemInformation::GetSystemTimePreciseAsFileTime},
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
const INTERVAL: Duration = Duration::from_millis(400);
const BUDGET: Duration = Duration::from_millis(750);
type Engines = BTreeMap<&'static str, f64>;
type EngineMap = HashMap<u32, Engines>;

struct WorkerSlot;

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

pub(crate) struct Snapshot {
    pub gpu: Option<Receiver<(String, String)>>,
    pub commit_mib: u64,
    pub system_load: u32,
    pub resident: String,
}

#[derive(Default)]
struct Resident {
    by_role: [u64; 5],
    read: usize,
}

impl Resident {
    fn record(&mut self, role: &str, bytes: usize) {
        if bytes == usize::MAX {
            return;
        }
        self.read += 1;
        let i = match role {
            "Browser UI" => 0,
            "Renderer" => 1,
            "GPU" => 2,
            players::ROLE => 3,
            _ => 4,
        };
        self.by_role[i] += bytes as u64;
    }

    fn describe(&self, count: usize) -> String {
        if self.read == 0 {
            return "Private working set unavailable".into();
        }
        let mib = |bytes: u64| bytes as f64 / 1048576.0;
        let [host, render, gpu, servo, other] = self.by_role.map(mib);
        let player = if self.by_role[3] == 0 {
            String::new()
        } else {
            format!(" · WebRust2 {servo:.1}")
        };
        let total = mib(self.by_role.iter().sum());
        let coverage = if self.read == count { "" } else { " (partial)" };
        format!("Private working set{coverage}    {total:.1} MiB across {}/{count} listed processes\n    Host {host:.1} · Renderers {render:.1} · GPU process {gpu:.1}{player} · Other {other:.1} MiB\n    Counts private resident RAM only. GPU allocations are reported separately.",self.read)
    }
}

// Use the same enumeration for memory and GPU counters. In particular,
// never add per-tab working sets for tabs sharing a renderer process.
pub(crate) fn sample(env: Option<&ICoreWebView2Environment>) -> Snapshot {
    // Keep WebView2 on its apartment. Reject PIDs created after enumeration began,
    // including reuse before the worker first opens the process.
    let mut now = FILETIME::default();
    unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
    let cutoff = (u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime);
    let listed = processes(env);
    let count = listed.len();
    let mut pids = Vec::new();
    let mut resident = Resident::default();
    let mut commit = 0u64;
    for (pid, listing) in listed {
        let role = listing.description.0;
        let Some(process) = listing.open(pid) else {
            continue;
        };
        let Some(sample) = process.times().filter(|sample| sample.start <= cutoff) else {
            continue;
        };
        if role == "GPU" || role == players::ROLE {
            let label = if role == "GPU" {
                "WebView2 GPU"
            } else {
                players::ROLE
            };
            pids.push((pid, sample.start, label));
        }
        if let Some(c) = process.counters() {
            commit += c.PrivateUsage as u64;
            resident.record(role, c.PrivateWorkingSetSize);
        }
    }
    Snapshot {
        gpu: start_worker(pids),
        commit_mib: commit / 1048576,
        system_load: super::system_memory_load(),
        resident: resident.describe(count),
    }
}

fn start_worker(pids: Vec<(u32, u64, &'static str)>) -> Option<Receiver<(String, String)>> {
    ACTIVE
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .ok()?;
    let slot = WorkerSlot;
    // Desktop composition remains measurable without a WebView2 GPU process.
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new()
        .name("gpu-memory-snapshot".into())
        .spawn(move || {
            let _slot = slot;
            let mut targets: GpuMap = pids
                .iter()
                .map(|&(pid, start, _)| (pid, (start, GpuUsage::default())))
                .collect();
            let composition_start = composition::sample();
            let engines = collect(&mut targets).unwrap_or_default();
            let mut lines: Vec<_> = pids
                .into_iter()
                .map(|(pid, _, label)| {
                    report(
                        label,
                        pid,
                        targets.get(&pid),
                        started(pid),
                        engines.get(&pid),
                    )
                })
                .collect();
            if lines.is_empty() {
                lines.push("WebView2 GPU process counters unavailable.".into());
            }
            lines.push(composition::report(composition_start));
            // Device creation and adapter enumeration can wait on the graphics
            // driver. Keep them off the UI thread and outside the sample window.
            let adapters = super::adapter::report();
            let _ = tx.try_send((lines.join("\r\n"), adapters));
        })
        .ok()?;
    Some(rx)
}

fn started(pid: u32) -> Option<u64> {
    Some(Process::open(pid)?.times()?.start)
}

fn collect(targets: &mut GpuMap) -> Option<EngineMap> {
    if targets.is_empty() {
        return None;
    }
    let begin = Instant::now();
    let query = GpuQuery::open()?;
    // The memory sample primes the rate counter too. Read only engines on
    // the second collection, since memory values accumulate across adapters.
    if !query.sample(targets, false)
        || query.engines.is_null()
        || begin.elapsed() + INTERVAL >= BUDGET
    {
        return None;
    }
    std::thread::sleep(INTERVAL);
    if begin.elapsed() >= BUDGET {
        return None;
    }
    if unsafe { PdhCollectQueryData(query.query) } != 0 || begin.elapsed() >= BUDGET {
        return None;
    }
    let mut engines = EngineMap::new();
    let mut bytes = 0;
    let mut count = 0;
    type Item = PDH_FMT_COUNTERVALUE_ITEM_W;
    // PDH stores the item array and its NUL-terminated UTF-16 names in the
    // same buffer. The query owns all counter handles until it drops here.
    let read = |bytes: &mut u32, count: &mut u32, buffer| unsafe {
        PdhGetFormattedCounterArrayW(query.engines, PDH_FMT_DOUBLE, bytes, count, buffer)
    };
    if read(&mut bytes, &mut count, null_mut()) != PDH_MORE_DATA
        || !(1..=16 * 1024 * 1024).contains(&bytes)
        || begin.elapsed() >= BUDGET
    {
        return None;
    }
    let mut items = vec![Item::default(); (bytes as usize).div_ceil(size_of::<Item>())];
    if read(&mut bytes, &mut count, items.as_mut_ptr()) != 0 || count as usize > items.len() {
        return None;
    }
    for item in items.iter().take(count as usize) {
        if begin.elapsed() >= BUDGET {
            return None;
        }
        if item.szName.is_null()
            || !matches!(
                item.FmtValue.CStatus,
                PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
            )
        {
            continue;
        }
        // The array remains alive, and PDH_FMT_DOUBLE selects this union member.
        if let Ok(name) = unsafe { PWSTR(item.szName).to_string() } {
            let percent = unsafe { item.FmtValue.Anonymous.doubleValue };
            record(&mut engines, targets, &name, percent);
        }
    }
    (begin.elapsed() < BUDGET).then_some(engines)
}

fn record(engines: &mut EngineMap, targets: &GpuMap, name: &str, percent: f64) {
    if !(0.0..=100.0).contains(&percent) {
        return;
    }
    let Some(pid) = instance_pid(name).filter(|pid| targets.contains_key(pid)) else {
        return;
    };
    let Some((instance, kind)) = name.split_once("_engtype_") else {
        return;
    };
    let Some((_, index)) = instance.rsplit_once("_eng_") else {
        return;
    };
    if index.parse::<u32>().is_err() {
        return;
    }
    // Windows can suffix duplicate instances with #n. Drivers also vary
    // spaces and numbering, including AMD's combined Video Codec Engine.
    let kind = match kind.split_once('#') {
        Some((kind, suffix)) if suffix.parse::<u32>().is_ok() => kind,
        Some(_) => return,
        None => kind,
    };
    let kind = kind.replace([' ', '_', '-'], "").to_ascii_lowercase();
    let label = match kind.trim_end_matches(|ch: char| ch.is_ascii_digit()) {
        "3d" => "3D",
        "compute" => "Compute",
        "copy" => "Copy",
        "videodecode" | "videodecodeengine" => "Video decode",
        "videoencode" | "videoencodeengine" => "Video encode",
        "videocodec" | "videocodecengine" => "Video codec (combined)",
        "videoprocessing" => "Video processing",
        _ => return,
    };
    // Engines can run concurrently. Show the busiest instance of each type
    // across adapters for this PID, never the sum of their percentages.
    let peak = engines.entry(pid).or_default().entry(label).or_default();
    *peak = peak.max(percent);
}

fn report(
    label: &str,
    pid: u32,
    reading: Option<&(u64, GpuUsage)>,
    current_start: Option<u64>,
    engines: Option<&Engines>,
) -> String {
    let usage = reading
        .filter(|(start, _)| Some(*start) == current_start)
        .map(|(_, usage)| usage);
    let amount = |bytes: Option<u64>| match bytes {
        Some(bytes) => format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0)),
        None => "Unknown".into(),
    };
    let summary = format!(
        "{label} (PID {pid})    {} dedicated · {} shared",
        amount(usage.and_then(|u| u.dedicated)),
        amount(usage.and_then(|u| u.shared))
    );
    let Some(engines) = usage.and(engines).filter(|e| !e.is_empty()) else {
        return format!("{summary}\r\nGPU engine usage unavailable for this process.");
    };
    let rates = engines
        .iter()
        .map(|(label, percent)| format!("{label} {percent:.1}%"))
        .collect::<Vec<_>>()
        .join(" · ");
    let mut text =
        format!("{summary}\r\nGPU engines (busiest per type for this process)    {rates}");
    if engines.contains_key("Video codec (combined)") {
        text.push_str("\r\nCombined codec usage can include both encoding and decoding.");
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn resident_summary_omits_unreadable_rows_and_marks_partial_coverage() {
        let mut resident = super::Resident::default();
        assert!(resident.describe(2).contains("unavailable"));
        resident.record("Renderer", 1048576);
        resident.record("GPU", usize::MAX);
        resident.record("Browser UI", 524288);
        let summary = resident.describe(3);
        assert!(summary.contains("(partial)"));
        assert!(summary.contains("1.5 MiB across 2/3"));
        assert!(summary.contains("Renderers 1.0"));
        resident.record(players::ROLE, 2 * 1024 * 1024);
        let with_player = resident.describe(3);
        assert!(with_player.contains("3.5 MiB across 3/3"));
        assert!(with_player.contains("WebRust2 2.0"));
    }

    use super::*;

    #[test]
    fn reports_each_counter_independently_and_rejects_pid_reuse() {
        let engines = Engines::from([("3D", 8.5)]);
        let reading = (
            42,
            GpuUsage {
                dedicated: Some(3 * 1024 * 1024 / 2),
                ..Default::default()
            },
        );
        let text = report("WebView2 GPU", 7, Some(&reading), Some(42), Some(&engines));
        assert_eq!(
            text.lines().next(),
            Some("WebView2 GPU (PID 7)    1.5 MiB dedicated · Unknown shared")
        );
        assert!(text.contains("3D 8.5%"));
        for start in [None, Some(43)] {
            assert_eq!(
                report("WebView2 GPU", 7, Some(&reading), start, Some(&engines)),
                "WebView2 GPU (PID 7)    Unknown dedicated · Unknown shared\r\n\
                 GPU engine usage unavailable for this process."
            );
        }
    }

    #[test]
    fn combined_codec_is_distinct_from_decode_and_duplicate_engines_never_sum() {
        let targets = GpuMap::from([(7, (42, GpuUsage::default()))]);
        let mut engines = EngineMap::new();
        for (name, rate) in [
            (
                "pid_7_luid_0x0_0x1_phys_0_eng_7_engtype_Video Codec Engine",
                34.5,
            ),
            ("pid_7_luid_0x0_0x1_phys_0_eng_7_engtype_VideoCodec#1", 34.5),
            ("pid_7_luid_0x0_0x2_phys_0_eng_7_engtype_VideoCodec0", 12.0),
            ("pid_7_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 0.0),
            ("pid_70_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 90.0),
        ] {
            record(&mut engines, &targets, name, rate);
        }
        assert_eq!(engines.len(), 1);
        let text = report(
            "WebView2 GPU",
            7,
            targets.get(&7),
            Some(42),
            engines.get(&7),
        );
        assert!(text.contains("3D 0.0% · Video codec (combined) 34.5%"));
        assert!(!text.contains("Video decode"));
        for (kind, rate) in [("VideoDecode", 13.5), ("Video Decode 1", 42.0)] {
            let name = format!("pid_7_luid_0x0_0x1_phys_0_eng_2_engtype_{kind}");
            record(&mut engines, &targets, &name, rate);
        }
        assert_eq!(engines[&7]["Video decode"], 42.0);
        assert_eq!(engines[&7]["Video codec (combined)"], 34.5);
    }

    #[test]
    fn failed_engine_readings_preserve_memory_and_do_not_imply_zero() {
        let usage = GpuUsage {
            shared: Some(1024 * 1024),
            ..Default::default()
        };
        let targets = GpuMap::from([(7, (42, usage))]);
        let mut engines = EngineMap::new();
        let name = "pid_7_luid_0x0_0x1_phys_0_eng_0_engtype_3D";
        for rate in [f64::NAN, f64::INFINITY, -1.0, 100.1] {
            record(&mut engines, &targets, name, rate);
        }
        record(&mut engines, &targets, &format!("{name}#bad"), 22.0);
        assert!(engines.is_empty());
        let text = report(
            "WebView2 GPU",
            7,
            targets.get(&7),
            Some(42),
            engines.get(&7),
        );
        assert!(text.contains("1.0 MiB shared"));
        assert!(text.contains("GPU engine usage unavailable"));
        assert!(!text.contains('%'));
    }
}
