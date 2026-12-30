use super::{
    select_row, Manager, Row, SendMessageW, SetFocus, TabRow, Usage, HWND, LVM_ENSUREVISIBLE,
};
use std::{cell::RefCell, collections::HashMap, fmt::Write};

const LEADERS_PER_METRIC: usize = 3;
const MAX_RENDERER_LINKS: usize = 5;
const MAX_MAPPED_TABS: usize = 12;
const BACKGROUND_TITLE: &str = "Background tabs by renderer usage";

#[derive(Clone, Copy, PartialEq, Eq)]
struct ProcessKey {
    pid: u32,
    started_at: Option<u64>,
    sample: u64,
}

impl ProcessKey {
    fn matches(self, row: &Row, sample: u64) -> bool {
        self.pid == row.pid
            && self.started_at == row.started_at
            && (self.started_at.is_some() || self.sample == sample)
    }
}

#[derive(Clone, Copy)]
enum Target {
    Coverage,
    BackgroundTabs,
    Process(ProcessKey),
    Tab(u64),
    MappedTabs(ProcessKey),
}

pub(super) struct Investigation {
    labels: Vec<String>,
    targets: Vec<Target>,
    coverage: String,
    background: BackgroundTabs,
}

impl Investigation {
    fn push(&mut self, label: String, target: Target) {
        self.labels.push(label);
        self.targets.push(target);
    }
}

struct ProcessMetric {
    label: &'static str,
    cpu: bool,
    value: fn(&Row) -> Option<f64>,
}

const PROCESS_METRICS: [ProcessMetric; 5] = [
    ProcessMetric {
        label: "Private commit",
        cpu: false,
        value: |row| row.memory_available.then_some(row.committed_bytes as f64),
    },
    ProcessMetric {
        label: "Private working set",
        cpu: false,
        value: |row| row.private_available.then_some(row.private_bytes as f64),
    },
    ProcessMetric {
        label: "CPU",
        cpu: true,
        value: sampled_cpu,
    },
    ProcessMetric {
        label: "Dedicated GPU memory",
        cpu: false,
        value: |row| {
            row.dedicated_gpu
                .and_then(super::GpuMemory::measured)
                .map(|bytes| bytes as f64)
        },
    },
    ProcessMetric {
        label: "Shared GPU memory",
        cpu: false,
        value: |row| {
            row.shared_gpu
                .and_then(super::GpuMemory::measured)
                .map(|bytes| bytes as f64)
        },
    },
];

struct Leader {
    value: f64,
    id: u64,
    index: usize,
}

fn record_leader(leaders: &mut Vec<Leader>, value: f64, id: u64, index: usize) {
    // Omit zero readings from the ranking while counting them in coverage.
    if value <= 0.0 {
        return;
    }
    let position = leaders.partition_point(|leader| {
        leader.value > value || (leader.value == value && leader.id < id)
    });
    if position < LEADERS_PER_METRIC {
        if leaders.len() == LEADERS_PER_METRIC {
            leaders.pop();
        }
        leaders.insert(position, Leader { value, id, index });
    }
}

#[derive(Default)]
struct BackgroundTabs {
    labels: Vec<String>,
    ids: Vec<u64>,
}

impl BackgroundTabs {
    fn rank(tabs: &[TabRow<'_>], processes: &[Row], coverage: &mut String) -> Self {
        let mut ranking = Self::default();
        let mut hidden = tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.hidden)
            .peekable();
        if hidden.peek().is_none() {
            coverage.push_str("No loaded tabs were hidden when Task Manager opened.\r\n\r\n");
            return ranking;
        }
        let cpu_by_pid: HashMap<_, _> = processes
            .iter()
            .filter(|row| row.role == "Renderer" && row.started_at.is_some())
            .filter_map(|row| Some((row.pid, sampled_cpu(row)?)))
            .collect();
        let mut memory = Vec::with_capacity(LEADERS_PER_METRIC);
        let mut cpu = Vec::with_capacity(LEADERS_PER_METRIC);
        let mut total = 0;
        let mut shared = 0;
        let mut measured_memory = 0;
        let mut measured_cpu = 0;
        for (index, tab) in hidden {
            total += 1;
            if tab.usage.shared {
                shared += 1;
                continue;
            }
            if let Some(bytes) = tab.usage.working_set_bytes {
                measured_memory += 1;
                record_leader(&mut memory, bytes as f64, tab.id, index);
            }
            if let Some(percent) = renderer_cpu(&tab.usage, &cpu_by_pid) {
                measured_cpu += 1;
                record_leader(&mut cpu, percent, tab.id, index);
            }
        }
        for (label, leaders, reading) in [
            ("Renderer RAM", memory, mib as fn(f64) -> String),
            ("Renderer CPU", cpu, |percent| {
                if percent < 0.1 {
                    "<0.1%".into()
                } else {
                    format!("{percent:.1}%")
                }
            }),
        ] {
            for leader in leaders {
                ranking.labels.push(format!(
                    "{label} · {} · {}",
                    reading(leader.value),
                    tab_label(&tabs[leader.index]),
                ));
                ranking.ids.push(leader.id);
            }
        }
        let _ = write!(
            coverage,
            "Background tabs · {total} hidden when Task Manager opened · {shared} share a renderer\r\n\
             Renderer RAM · {measured_memory} measured · {} unavailable\r\n\
             Renderer CPU · {measured_cpu} measured · {} unavailable\r\n\r\n\
             Background rankings use the latest readings for renderers mapped exclusively to a listed hidden tab. \
             CPU covers the whole mapped renderer processes over the sample interval. Each tab's CPU entry requires a reading for every mapped renderer.\r\n\r\n",
            total - shared - measured_memory,
            total - shared - measured_cpu,
        );
        ranking
    }
}

fn sampled_cpu(row: &Row) -> Option<f64> {
    row.cpu.filter(|value| value.is_finite() && *value >= 0.0)
}

fn renderer_cpu(usage: &Usage, cpu_by_pid: &HashMap<u32, f64>) -> Option<f64> {
    if usage.shared || usage.pids.is_empty() {
        return None;
    }
    usage
        .pids
        .iter()
        .try_fold(0.0, |total, pid| Some(total + cpu_by_pid.get(pid)?))
}

impl Manager<'_> {
    pub(super) fn resource_investigation(&self) -> Investigation {
        let mut investigation = Investigation {
            labels: Vec::new(),
            targets: Vec::new(),
            coverage: format!(
                "Latest Task Manager sample\r\n{} listed processes · {} listed tabs\r\n\r\n",
                self.processes.len(),
                self.tabs.len(),
            ),
            background: BackgroundTabs::default(),
        };
        investigation.push("Sample coverage and attribution".into(), Target::Coverage);
        investigation.push(BACKGROUND_TITLE.into(), Target::BackgroundTabs);

        let mut renderer_links = Vec::with_capacity(MAX_RENDERER_LINKS);
        let mut leaders = Vec::with_capacity(LEADERS_PER_METRIC);
        for metric in PROCESS_METRICS {
            leaders.clear();
            let mut measured = 0;
            for (index, row) in self.processes.iter().enumerate() {
                if let Some(value) = (metric.value)(row) {
                    measured += 1;
                    record_leader(&mut leaders, value, row.pid.into(), index);
                }
            }
            let _ = write!(
                investigation.coverage,
                "{} · {measured} processes measured\r\n",
                metric.label,
            );
            for leader in &leaders {
                let row = &self.processes[leader.index];
                let key = ProcessKey {
                    pid: row.pid,
                    started_at: row.started_at,
                    sample: self.process_sample,
                };
                let reading = if metric.cpu {
                    format!("{:.1}%", leader.value)
                } else {
                    mib(leader.value)
                };
                investigation.push(
                    format!(
                        "{} · {reading} · {} (PID {})",
                        metric.label, row.role, row.pid,
                    ),
                    Target::Process(key),
                );
                if row.role == "Renderer"
                    && renderer_links.len() < MAX_RENDERER_LINKS
                    && !renderer_links.contains(&key)
                    && self.tabs.iter().any(|tab| maps_to(tab, key.pid))
                {
                    renderer_links.push(key);
                }
            }
        }

        leaders.clear();
        let mut measured_tabs = 0;
        let mut shared_tabs = 0;
        for (index, tab) in self.tabs.iter().enumerate() {
            if tab.usage.shared {
                shared_tabs += 1;
            } else if let Some(bytes) = tab.usage.working_set_bytes {
                measured_tabs += 1;
                record_leader(&mut leaders, bytes as f64, tab.id, index);
            }
        }
        for leader in &leaders {
            investigation.push(
                format!(
                    "Tab renderer RAM · {} · {}",
                    mib(leader.value),
                    tab_label(&self.tabs[leader.index]),
                ),
                Target::Tab(leader.id),
            );
        }
        for key in renderer_links {
            investigation.push(
                format!("Find tabs mapped to renderer PID {}", key.pid),
                Target::MappedTabs(key),
            );
        }

        let unknown_tabs = self.tabs.len() - measured_tabs - shared_tabs;
        let _ = write!(
            investigation.coverage,
            "Tab renderer RAM · {measured_tabs} measured · {shared_tabs} share a renderer · {unknown_tabs} unavailable\r\n\r\n\
             The rankings show up to three positive readings per metric. Select one to locate its row. \
             CPU is a share of total system CPU. \
             Private commit describes committed virtual memory. Private working set describes resident private RAM. \
             GPU rankings use measured process allocations. Lower-bound readings appear in the process list. Memory counters can overlap.\r\n\r\n\
             Tab renderer RAM includes the working set of renderers mapped exclusively to that tab. \
             Shared renderer RAM is reported on its process row. Choose a renderer link to find listed tabs using it.\r\n\r\n"
        );
        investigation.background =
            BackgroundTabs::rank(&self.tabs, &self.processes, &mut investigation.coverage);
        if let Some(trend) = &self.trend {
            let _ = write!(
                investigation.coverage,
                "\r\n\r\nBrowser memory trend\r\n{trend}",
            );
        }
        investigation
    }

    fn process_index(&self, key: ProcessKey) -> Option<usize> {
        self.processes
            .iter()
            .position(|row| key.matches(row, self.process_sample))
    }

    unsafe fn focus_ranked_row(&self, target: Target) -> bool {
        let (list, index) = match target {
            Target::Process(key) => (self.controls.processes, self.process_index(key)),
            Target::Tab(id) => (
                self.controls.tabs,
                self.tabs.iter().position(|tab| tab.id == id),
            ),
            _ => return false,
        };
        let Some(index) = index else {
            return false;
        };
        select_row(list, None);
        select_row(list, Some(index));
        SendMessageW(list, LVM_ENSUREVISIBLE, index, 0);
        SetFocus(list);
        self.update_buttons();
        true
    }
}

fn mib(bytes: f64) -> String {
    format!("{:.1} MiB", bytes / 1_048_576.0)
}

fn maps_to(tab: &TabRow<'_>, pid: u32) -> bool {
    tab.usage.pids.contains(&pid)
}

fn tab_label(tab: &TabRow<'_>) -> String {
    let mut chars = tab.title.chars().map(|ch| {
        if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            ' '
        } else {
            ch
        }
    });
    let title: String = chars.by_ref().take(56).collect();
    let suffix = if chars.next().is_some() { "…" } else { "" };
    format!("{title}{suffix} (window {}, tab {})", tab.window, tab.id)
}

pub(super) unsafe fn show(
    dialog: HWND,
    state: &RefCell<Manager<'_>>,
    investigation: Investigation,
) {
    let Some(target) = ui::dialog::pick(dialog, "Investigate resources", &investigation.labels)
        .and_then(|index| investigation.targets.get(index).copied())
    else {
        return;
    };
    let target = match target {
        Target::Coverage => {
            ui::dialog::report(dialog, "Resource sample coverage", &investigation.coverage);
            return;
        }
        Target::BackgroundTabs => {
            if investigation.background.labels.is_empty() {
                ui::dialog::info(
                    dialog,
                    BACKGROUND_TITLE,
                    "This sample has no positive renderer readings for tabs that were hidden when Task Manager opened. See Sample coverage and attribution for details.",
                );
                return;
            }
            let Some(id) =
                ui::dialog::pick(dialog, BACKGROUND_TITLE, &investigation.background.labels)
                    .and_then(|index| investigation.background.ids.get(index).copied())
            else {
                return;
            };
            Target::Tab(id)
        }
        Target::MappedTabs(key) => {
            show_mapped_tabs(dialog, state, key);
            return;
        }
        target => target,
    };
    let focused = state.borrow().focus_ranked_row(target);
    if !focused {
        ui::dialog::info(
            dialog,
            "Investigate resources",
            "The selected row has left the current sample. Reopen Investigate resources to see the latest rankings.",
        );
    }
}

unsafe fn show_mapped_tabs(dialog: HWND, state: &RefCell<Manager<'_>>, key: ProcessKey) {
    let mut labels = Vec::with_capacity(MAX_MAPPED_TABS);
    let mut ids = Vec::with_capacity(MAX_MAPPED_TABS);
    let mut count = 0;
    {
        let manager = state.borrow();
        if manager.process_index(key).is_some() {
            for tab in manager.tabs.iter().filter(|tab| maps_to(tab, key.pid)) {
                count += 1;
                if labels.len() < MAX_MAPPED_TABS {
                    labels.push(tab_label(tab));
                    ids.push(tab.id);
                }
            }
        }
    }
    if labels.is_empty() {
        ui::dialog::info(
            dialog,
            "Investigate resources",
            "Renderer tab mapping is unavailable in the latest sample. Reopen Investigate resources to see the latest rankings.",
        );
        return;
    }
    let title = if count > MAX_MAPPED_TABS {
        format!(
            "Tabs mapped to PID {} · first {MAX_MAPPED_TABS} of {count}",
            key.pid
        )
    } else {
        format!("Tabs mapped to renderer PID {}", key.pid)
    };
    let Some(id) =
        ui::dialog::pick(dialog, &title, &labels).and_then(|index| ids.get(index).copied())
    else {
        return;
    };
    let focused = {
        let manager = state.borrow();
        manager.process_index(key).is_some()
            && manager
                .tabs
                .iter()
                .any(|tab| tab.id == id && maps_to(tab, key.pid))
            && manager.focus_ranked_row(Target::Tab(id))
    };
    if !focused {
        ui::dialog::info(
            dialog,
            "Investigate resources",
            "The tab's renderer mapping changed or became unavailable. Reopen Investigate resources to see the latest rankings.",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_cpu_requires_complete_exclusive_mappings() {
        let readings = HashMap::from([(10, 0.25), (20, 0.5), (30, 0.0)]);
        let mut usage = Usage {
            pids: vec![10, 20],
            ..Usage::default()
        };
        assert_eq!(renderer_cpu(&usage, &readings), Some(0.75));
        usage.shared = true;
        assert_eq!(renderer_cpu(&usage, &readings), None);
        usage.shared = false;
        usage.pids.push(40);
        assert_eq!(renderer_cpu(&usage, &readings), None);
        usage.pids.clear();
        assert_eq!(renderer_cpu(&usage, &readings), None);
        usage.pids.push(30);
        assert_eq!(renderer_cpu(&usage, &readings), Some(0.0));
    }
}
