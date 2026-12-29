use super::*;

pub(super) const FIRST: u16 = 120;
pub(super) const DETAILS: u16 = 123;
pub(super) const SEARCH: u16 = 124;
pub(super) const END_TAB: u16 = 125;
const FILTERS: [&str; 4] = ["Tabs && extensions", "Browser", "All tasks", "Details"];
const COLUMNS: [(&str, i32); 6] = [
    ("Task", 400),
    ("Memory (MiB)", 144),
    ("CPU %", 90),
    ("Network", 135),
    ("Process ID", 112),
    ("Process priority", 160),
];

#[derive(Default)]
pub(super) struct Panel {
    filters: [HWND; 4],
    search: HWND,
    pub(super) list: HWND,
    note: HWND,
    end: HWND,
    selected: usize,
    rows: Vec<Task>,
    sort: Option<ColumnSort>,
}

#[derive(Clone, PartialEq)]
struct Task {
    title: String,
    tab: Option<u64>,
    pid: Option<u32>,
    start: Option<u64>,
    memory: Option<u64>,
    cpu: Option<f64>,
    network: Option<f64>,
    priority: Option<&'static str>,
    content: bool,
}

impl Task {
    fn new(title: String, tab: Option<u64>, row: Option<&Row>, content: bool) -> Self {
        Self {
            title,
            tab,
            content,
            pid: row.map(|r| r.pid),
            start: row.and_then(|r| r.started_at),
            memory: row.filter(|r| r.private_available).map(|r| r.private_bytes),
            cpu: row.and_then(|r| r.cpu),
            network: row.and_then(|r| r.tcp_rate),
            priority: row.and_then(|r| r.priority),
        }
    }
    fn compare(&self, other: &Self, sort: ColumnSort) -> Ordering {
        let d = sort.descending;
        match sort.index {
            1 => compare_available(self.memory, other.memory, d, |a, b| a.cmp(&b)),
            2 => compare_available(self.cpu, other.cpu, d, |a, b| a.total_cmp(&b)),
            3 => compare_available(self.network, other.network, d, |a, b| a.total_cmp(&b)),
            4 => compare_available(self.pid, other.pid, d, |a, b| a.cmp(&b)),
            5 => compare_available(self.priority, other.priority, d, |a, b| a.cmp(b)),
            _ => {
                if d {
                    other.title.cmp(&self.title)
                } else {
                    self.title.cmp(&other.title)
                }
            }
        }
        .then_with(|| self.pid.cmp(&other.pid))
        .then_with(|| self.tab.cmp(&other.tab))
    }
}

impl Panel {
    pub(super) fn handles(&self) -> impl Iterator<Item = HWND> {
        self.filters
            .into_iter()
            .chain([self.list, self.search, self.note, self.end])
    }
    pub(super) unsafe fn create(&mut self, dialog: HWND) {
        self.filters = std::array::from_fn(|i| button(dialog, FIRST + i as u16, FILTERS[i]));
        self.selected = 2;
        self.search = control(
            dialog,
            WC_EDITW,
            "",
            SEARCH,
            WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            0,
        );
        SendMessageW(
            self.search,
            EM_SETCUEBANNER,
            1,
            w!("Search tasks") as LPARAM,
        );
        SendMessageW(self.search, EM_SETLIMITTEXT, 128, 0);
        self.list = list(dialog, 126);
        self.note=label(dialog,"Private RAM per process  ·  Network shows sampled TCP traffic  ·  — unavailable or shared with the host");
        self.end = button(dialog, END_TAB, "Close tab");
    }
    pub(super) unsafe fn setup(&self, dpi: u32) {
        add_columns(self.list, &COLUMNS, dpi, |i| (1..=4).contains(&i));
    }
    pub(super) unsafe fn selected_tab(&self) -> Option<u64> {
        selected_index(self.list)
            .and_then(|i| self.rows.get(i))?
            .tab
    }
    pub(super) unsafe fn enable_close(&self) {
        set_enabled(self.end, self.selected_tab().is_some());
    }
}

impl Manager<'_> {
    pub(super) unsafe fn switch_panel(&mut self, dialog: HWND, index: usize) {
        self.panel.selected = index;
        let details = index == 3;
        for h in self.controls.all() {
            if h != self.controls.close {
                ShowWindow(h, if details { SW_SHOWNA } else { SW_HIDE });
            }
        }
        let p = &self.panel;
        for h in [p.list, p.search, p.note, p.end] {
            ShowWindow(h, if details { SW_HIDE } else { SW_SHOWNA });
        }
        for (i, h) in p.filters.iter().enumerate() {
            let title = FILTERS[i];
            let label = if i == index {
                format!("●  {title}")
            } else {
                title.to_owned()
            };
            SetWindowTextW(*h, wide(&label).as_ptr());
        }
        self.layout(dialog);
        self.refresh_panel();
    }

    pub(super) unsafe fn layout_panel(&self, dialog: HWND) -> bool {
        let mut r = RECT::default();
        GetClientRect(dialog, &mut r);
        let d = |v| scale(v, self.dpi);
        let p = &self.panel;
        let mut x = d(16);
        for (h, width) in p.filters.into_iter().zip([166, 106, 104, 90]) {
            MoveWindow(h, x, d(12), d(width), d(32), 1);
            x += d(width + 5);
        }
        if p.selected == 3 {
            return false;
        }
        let right = r.right - d(16);
        let bottom = r.bottom - d(48);
        let field = (right - x).min(d(280)).max(0);
        MoveWindow(p.search, right - field, d(12), field, d(32), 1);
        MoveWindow(
            p.list,
            d(16),
            d(58),
            right - d(16),
            (bottom - d(70)).max(0),
            1,
        );
        let mut bounds = RECT::default();
        GetClientRect(p.list, &mut bounds);
        let rest: i32 = (1..COLUMNS.len())
            .map(|i| SendMessageW(p.list, LVM_GETCOLUMNWIDTH, i, 0) as i32)
            .sum();
        SendMessageW(
            p.list,
            LVM_SETCOLUMNWIDTH,
            0,
            (bounds.right - rest).max(d(235)) as isize,
        );
        SendMessageW(p.search, EM_SETMARGINS, 1, d(9) as isize);
        MoveWindow(p.note, d(18), bottom, (right - d(236)).max(0), d(42), 1);
        MoveWindow(p.end, right - d(202), bottom, d(106), d(32), 1);
        MoveWindow(self.controls.close, right - d(88), bottom, d(88), d(32), 1);
        true
    }

    pub(super) unsafe fn sort_panel(&mut self, column: usize) {
        if column < COLUMNS.len() {
            self.panel.sort = Some(ColumnSort::clicked(
                self.panel.sort,
                column,
                (1..=3).contains(&column),
            ));
            self.refresh_panel();
        }
    }

    pub(super) unsafe fn refresh_panel(&mut self) {
        let p = &mut self.panel;
        if p.selected == 3 {
            return;
        }
        let mut buf = [0u16; 129];
        let len = GetWindowTextW(p.search, buf.as_mut_ptr(), 129).max(0) as usize;
        let query = String::from_utf16_lossy(&buf[..len]).trim().to_lowercase();
        let mut rows = Vec::new();
        let mut mapped = std::collections::HashSet::new();
        for row in &self.processes {
            let host = if row.role == "Native player" {
                metrics::players::host(row.pid, row.started_at)
            } else {
                None
            };
            let native = host.and_then(|h| self.player_tabs.get(&h).copied());
            let tabs: Vec<_> = self
                .tabs
                .iter()
                .filter(|t| native == Some(t.id) || t.usage.pids.contains(&row.pid))
                .collect();
            mapped.extend(tabs.iter().map(|t| t.id));
            let role = process_role(&self.extension_roles, row);
            let (mut title, tab) = match tabs.as_slice() {
                [] => (role.to_owned(), None),
                [t] if !t.usage.shared || native.is_some() => (
                    format!(
                        "{}: {}",
                        if native.is_some() {
                            "Native player"
                        } else {
                            "Tab"
                        },
                        t.title.strip_suffix(" · Native player").unwrap_or(t.title)
                    ),
                    Some(t.id),
                ),
                _ => (
                    format!(
                        "Shared renderer: {}",
                        tabs.iter().map(|t| t.title).collect::<Vec<_>>().join(" · ")
                    ),
                    None,
                ),
            };
            if extension_frame_role(&self.extension_roles, row).is_some() {
                if let Some(names) = self.extension_names.get(&row.pid) {
                    title = if tabs.is_empty() {
                        format!("Extension: {names}")
                    } else {
                        format!("{title} · {names}")
                    };
                }
            }
            let content = !tabs.is_empty()
                || matches!(
                    row.role.as_str(),
                    "Native player" | "WebRust2 Servo" | "Extension renderer"
                )
                || extension_frame_role(&self.extension_roles, row).is_some();
            rows.push(Task::new(title, tab, Some(row), content));
        }
        for t in &self.tabs {
            if !mapped.contains(&t.id) {
                rows.push(Task::new(
                    format!("Tab: {} · {}", t.title, t.state),
                    Some(t.id),
                    None,
                    true,
                ));
            }
        }
        rows.retain(|r| {
            (p.selected == 2 || r.content == (p.selected == 0))
                && (query.is_empty()
                    || r.title.to_lowercase().contains(&query)
                    || r.pid.is_some_and(|pid| pid.to_string().contains(&query)))
        });
        let sort = p.sort.unwrap_or(ColumnSort {
            index: 1,
            descending: true,
        });
        rows.sort_by(|a, b| a.compare(b, sort));
        update_sort_arrow(p.list, COLUMNS.len(), sort);
        if rows == p.rows {
            return;
        }
        let selection = selected_index(p.list)
            .and_then(|i| p.rows.get(i))
            .and_then(|old| {
                rows.iter()
                    .position(|r| (r.tab, r.pid, r.start) == (old.tab, old.pid, old.start))
            });
        SendMessageW(p.list, WM_SETREDRAW, 0, 0);
        let mut writer = ListWriter::new(p.list);
        for (i, r) in rows.iter().enumerate() {
            if p.rows.get(i) == Some(r) {
                continue;
            }
            writer.set_row(
                i,
                i >= p.rows.len(),
                [
                    &r.title,
                    &memory_label(r.memory),
                    &utilization_label(r.cpu),
                    &r.network
                        .map(format_byte_rate)
                        .unwrap_or_else(|| "—".into()),
                    &r.pid.map(|id| id.to_string()).unwrap_or_else(|| "—".into()),
                    r.priority.unwrap_or("—"),
                ],
            );
        }
        for i in (rows.len()..p.rows.len()).rev() {
            SendMessageW(p.list, LVM_DELETEITEM, i, 0);
        }
        p.rows = rows;
        select_row(p.list, None);
        if selection.is_some() {
            select_row(p.list, selection);
        }
        SendMessageW(p.list, WM_SETREDRAW, 1, 0);
        InvalidateRect(p.list, std::ptr::null(), 0);
        p.enable_close();
    }
}
