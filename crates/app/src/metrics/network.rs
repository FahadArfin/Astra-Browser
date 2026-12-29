//! Read-only IP Helper sampling, only when Task Manager refreshes.
//! Retains per-family endpoint counts and bounded, session-local TCP samples.
use super::{Process, Row, Sample};
use std::{
    cmp::Ordering,
    collections::{hash_map::RandomState, HashMap},
    ffi::c_void,
    fmt::Write,
    hash::{BuildHasher, Hash},
    mem::{offset_of, size_of},
    num::NonZeroU32,
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER},
    NetworkManagement::IpHelper::*,
    Networking::WinSock::{AF_INET, AF_INET6, IN6_ADDR, IN6_ADDR_0},
};

const MAX_READS_PER_FAMILY: usize = 32;
const MAX_READS_PER_PID_AND_FAMILY: usize = 8;
const MAX_IDENTITIES_PER_PID_AND_FAMILY: u32 = 64;
const RATE_SMOOTHING_SECONDS: f64 = 4.0;
const ESTABLISHED: u32 = MIB_TCP_STATE_ESTAB as u32;
const UNKNOWN_PROCESS: &str =
    "\r\nNetwork activity unavailable · Process identity could not be verified";

thread_local! {
    static CONNECTION_KEYS: RandomState = RandomState::new();
}

#[derive(Default, Eq, Hash, PartialEq)]
struct Connection<A> {
    created: i64,
    local: A,
    remote: A,
}

struct Counters {
    received: u64,
    sent: u64,
    at: Instant,
}

pub(super) fn sample_interval(now: Instant, previous: Instant) -> Option<Duration> {
    let elapsed = now.checked_duration_since(previous)?;
    (Duration::from_millis(250)..=Duration::from_secs(5))
        .contains(&elapsed)
        .then_some(elapsed)
}

impl Counters {
    fn rates(&self, old: &Self) -> Option<(f64, f64)> {
        let elapsed = sample_interval(self.at, old.at)?;
        let received = self.received.checked_sub(old.received)?;
        let sent = self.sent.checked_sub(old.sent)?;
        let seconds = elapsed.as_secs_f64();
        Some((received as f64 / seconds, sent as f64 / seconds))
    }
}

struct Observation {
    counters: Counters,
    smoothed: Option<(f64, f64)>,
}

impl Observation {
    fn update(&mut self, old: &Self) -> Option<(f64, f64)> {
        let (received, sent) = self.counters.rates(&old.counters)?;
        let smoothed = old.smoothed.map_or((received, sent), |(old_rx, old_tx)| {
            let seconds = self
                .counters
                .at
                .duration_since(old.counters.at)
                .as_secs_f64();
            let weight = 1.0 - (-seconds / RATE_SMOOTHING_SECONDS).exp();
            (
                old_rx + weight * (received - old_rx),
                old_tx + weight * (sent - old_tx),
            )
        });
        self.smoothed = Some(smoothed);
        Some(smoothed)
    }
}

#[derive(Debug, Default, PartialEq)]
struct Rates {
    connections: usize,
    received: f64,
    sent: f64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TcpTable {
    #[default]
    Unavailable,
    Counts,
    Connections,
}

#[derive(Debug)]
enum CounterError {
    Disabled,
    AccessDenied,
    ReadFailed,
}

#[derive(Default)]
struct TcpFamily {
    table: TcpTable,
    count: u32,
    missing_identity: u32,
    defer_counter_reads: bool,
    tracking: Option<Box<TcpTracking>>,
}

#[derive(Default)]
struct TcpTracking {
    // Each counter is bounded by MAX_READS_PER_PID_AND_FAMILY per refresh.
    reads: u8,
    disabled: u8,
    denied: u8,
    failed: u8,
    // Both collections are small and bounded. Sorted vectors store the values
    // without hash table overhead and support a linear churn comparison.
    identities: Vec<u64>,
    counters: Vec<(u64, Observation)>,
}

impl TcpFamily {
    fn count(&self) -> Option<u32> {
        (self.table != TcpTable::Unavailable).then_some(self.count)
    }

    fn counters_unavailable(&self) -> bool {
        self.tracking.as_ref().is_some_and(|tracking| {
            tracking.reads > 0 && tracking.disabled + tracking.denied == tracking.reads
        })
    }

    fn observe<A: Hash>(
        &mut self,
        connection: Connection<A>,
        remaining: &mut usize,
        read: impl FnOnce() -> Result<Counters, CounterError>,
    ) {
        self.count += 1;
        let missing_identity = connection.created <= 0;
        if self.count == MAX_IDENTITIES_PER_PID_AND_FAMILY + 1
            || (missing_identity && self.missing_identity == 0)
        {
            // An incomplete identity set cannot support churn. Drop it while
            // keeping any independently sampled byte counters for rates.
            let previous_tracking = self.tracking.take();
            if let Some(mut tracking) = previous_tracking.filter(|tracking| tracking.reads > 0) {
                tracking.identities = Vec::new();
                self.tracking = Some(tracking);
            }
        }
        if missing_identity {
            self.missing_identity += 1;
            return;
        }
        let track_identity =
            self.missing_identity == 0 && self.count <= MAX_IDENTITIES_PER_PID_AND_FAMILY;
        let read_counters = !self.defer_counter_reads
            && *remaining > 0
            && self
                .tracking
                .as_ref()
                .is_none_or(|tracking| usize::from(tracking.reads) < MAX_READS_PER_PID_AND_FAMILY);
        if !track_identity && !read_counters {
            return;
        }
        let tracking = self.tracking.get_or_insert_default();
        // Endpoint addresses exist only while parsing the OS table. Keep opaque
        // identities in memory to compare snapshots without retaining addresses.
        let identity = CONNECTION_KEYS.with(|keys| keys.hash_one(connection));
        if track_identity {
            let position = tracking.identities.binary_search(&identity);
            if let Err(index) = position {
                tracking.identities.insert(index, identity);
            }
        }
        if !read_counters {
            return;
        }
        *remaining -= 1;
        tracking.reads += 1;
        match read() {
            Ok(counters) => {
                let observation = Observation {
                    counters,
                    smoothed: None,
                };
                match tracking
                    .counters
                    .binary_search_by_key(&identity, |entry| entry.0)
                {
                    Ok(index) => tracking.counters[index].1 = observation,
                    Err(index) => tracking.counters.insert(index, (identity, observation)),
                }
            }
            Err(CounterError::Disabled) => tracking.disabled += 1,
            Err(CounterError::AccessDenied) => tracking.denied += 1,
            Err(CounterError::ReadFailed) => tracking.failed += 1,
        }
    }

    fn churn(&self, previous: &Self) -> Option<(usize, usize)> {
        let now_count = self.count()? as usize;
        let old_count = previous.count()? as usize;
        let mut now = self
            .tracking
            .as_ref()
            .map_or(&[][..], |tracking| tracking.identities.as_slice());
        let mut old = previous
            .tracking
            .as_ref()
            .map_or(&[][..], |tracking| tracking.identities.as_slice());
        if now_count != now.len() || old_count != old.len() {
            return None;
        }
        let mut continuing = 0;
        while let (Some((now_id, next_now)), Some((old_id, next_old))) =
            (now.split_first(), old.split_first())
        {
            match now_id.cmp(old_id) {
                Ordering::Less => now = next_now,
                Ordering::Greater => old = next_old,
                Ordering::Equal => {
                    now = next_now;
                    old = next_old;
                    continuing += 1;
                }
            }
        }
        Some((now_count - continuing, old_count - continuing))
    }

    fn accumulate(&mut self, old: &Self, rates: &mut Rates) {
        let (Some(now), Some(old)) = (&mut self.tracking, &old.tracking) else {
            return;
        };
        for (identity, observation) in &mut now.counters {
            let Ok(index) = old.counters.binary_search_by_key(identity, |entry| entry.0) else {
                continue;
            };
            if let Some((received, sent)) = observation.update(&old.counters[index].1) {
                rates.connections += 1;
                rates.received += received;
                rates.sent += sent;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Snapshot {
    ipv4: TcpFamily,
    ipv6: TcpFamily,
    udp: UdpSnapshot,
}

impl Snapshot {
    fn rates(&mut self, old: &Self) -> Option<Rates> {
        let mut rates = Rates::default();
        self.ipv4.accumulate(&old.ipv4, &mut rates);
        self.ipv6.accumulate(&old.ipv6, &mut rates);
        (rates.connections > 0).then_some(rates)
    }

    fn append_churn(&self, detail: &mut String, previous: &Self) {
        let ipv4 = self.ipv4.churn(&previous.ipv4);
        let ipv6 = self.ipv6.churn(&previous.ipv6);
        let (appeared, disappeared, coverage) = match (ipv4, ipv6) {
            (Some((a4, d4)), Some((a6, d6))) => (a4 + a6, d4 + d6, "IPv4 and IPv6"),
            (Some((a4, d4)), None) => (a4, d4, "IPv4 only"),
            (None, Some((a6, d6))) => (a6, d6, "IPv6 only"),
            (None, None) => {
                detail.push_str(
                    "\r\nTCP changes unavailable · Connection identity coverage incomplete",
                );
                return;
            }
        };
        let _ = write!(
            detail,
            "\r\nTCP snapshot changes · {appeared} appeared, {disappeared} disappeared ({coverage})"
        );
    }

    fn append_counter_coverage(&self, detail: &mut String, covered: usize, has_previous: bool) {
        let families = [&self.ipv4, &self.ipv6];
        let (mut usable, mut disabled, mut denied, mut failed) = (0, 0, 0, 0);
        for tracking in families
            .iter()
            .filter_map(|family| family.tracking.as_deref())
        {
            usable += tracking.counters.len();
            disabled += usize::from(tracking.disabled);
            denied += usize::from(tracking.denied);
            failed += usize::from(tracking.failed);
        }
        let missing_identity = families
            .iter()
            .map(|family| family.missing_identity)
            .sum::<u32>();
        let count_only = families
            .iter()
            .filter(|family| family.table == TcpTable::Counts)
            .map(|family| family.count)
            .sum::<u32>();
        let mut limited = 0;
        let mut deferred = 0;
        for family in families
            .iter()
            .filter(|family| family.table == TcpTable::Connections)
        {
            let identifiable = (family.count - family.missing_identity) as usize;
            if family.defer_counter_reads {
                deferred += identifiable;
            } else {
                let reads = family
                    .tracking
                    .as_ref()
                    .map_or(0, |tracking| usize::from(tracking.reads));
                limited += identifiable - reads;
            }
        }
        let unmatched = if has_previous {
            "No comparable counter sample"
        } else {
            "Waiting for a second counter sample"
        };
        for (count, reason) in [
            (disabled, "Windows counters disabled"),
            (denied, "Windows denied counter access"),
            (failed, "Windows counter reads failed"),
            (
                missing_identity as usize + count_only as usize,
                "Connection identity unavailable",
            ),
            (limited, "Counter sampling limit reached"),
            (deferred, "Windows counter retry deferred"),
            (usable.saturating_sub(covered), unmatched),
        ] {
            if count > 0 {
                let _ = write!(detail, "\r\n{reason} · {count}");
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Counts {
    ipv4: Option<u32>,
    ipv6: Option<u32>,
}

impl Counts {
    fn total(self) -> Option<u32> {
        self.ipv4?.checked_add(self.ipv6?)
    }

    fn is_nonzero(self) -> bool {
        self.ipv4.unwrap_or(0) > 0 || self.ipv6.unwrap_or(0) > 0
    }

    fn append_to(self, detail: &mut String, label: &str, previous: Option<Self>) {
        let _ = write!(detail, "\r\n{label} · ");
        let previous = previous.unwrap_or_default();
        for (prefix, count, old_count) in [
            ("IPv4 ", self.ipv4, previous.ipv4),
            (", IPv6 ", self.ipv6, previous.ipv6),
        ] {
            detail.push_str(prefix);
            if let Some(count) = count {
                let _ = write!(detail, "{count}");
                if let Some(old_count) = old_count.filter(|old| *old != count) {
                    let change = i64::from(count) - i64::from(old_count);
                    let _ = write!(detail, " ({change:+})");
                }
            } else {
                detail.push_str("unavailable");
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct UdpFamily {
    // Encode availability and the count in four bytes. An available table's
    // row count is bounded by the scratch limit, well below u32::MAX.
    count_plus_one: Option<NonZeroU32>,
    fingerprint: u32,
}

impl UdpFamily {
    fn count(self) -> Option<u32> {
        self.count_plus_one.map(|count| count.get() - 1)
    }

    fn observe(&mut self, binding: impl Hash) {
        let count = self.count().unwrap_or_default() + 1;
        self.count_plus_one = NonZeroU32::new(count + 1);
        let binding = CONNECTION_KEYS.with(|keys| keys.hash_one(binding) as u32);
        // Sum opaque keys so IP Helper row order has no effect and repeated
        // bindings remain part of the comparison. Retain no endpoint tuples.
        self.fingerprint = self.fingerprint.wrapping_add(binding);
    }

    fn finish(&mut self, available: bool) {
        if available {
            self.count_plus_one.get_or_insert(NonZeroU32::MIN);
        } else {
            *self = Self::default();
        }
    }

    fn changed_at_same_count(self, old: Self) -> bool {
        self.count_plus_one == old.count_plus_one
            && self.count().is_some_and(|count| count > 0)
            && self.fingerprint != old.fingerprint
    }
}

#[derive(Clone, Copy, Default)]
struct UdpSnapshot {
    ipv4: UdpFamily,
    ipv6: UdpFamily,
}

impl UdpSnapshot {
    fn counts(self) -> Counts {
        Counts {
            ipv4: self.ipv4.count(),
            ipv6: self.ipv6.count(),
        }
    }

    fn append_binding_changes(self, detail: &mut String, old: Self) {
        let families = match (
            self.ipv4.changed_at_same_count(old.ipv4),
            self.ipv6.changed_at_same_count(old.ipv6),
        ) {
            (true, true) => "IPv4 and IPv6",
            (true, false) => "IPv4",
            (false, true) => "IPv6",
            (false, false) => return,
        };
        let _ = write!(
            detail,
            "\r\nUDP bindings changed at the same count · {families}"
        );
    }
}

pub(super) fn collect(
    current: &mut HashMap<u32, Sample>,
    old: &HashMap<u32, Sample>,
    rows: &mut [Row],
    table: &mut Table,
) {
    if current.is_empty() {
        for row in rows {
            row.detail.push_str(UNKNOWN_PROCESS);
        }
        return;
    }
    for (pid, sample) in current.iter_mut() {
        let Some(previous) = old.get(pid).filter(|previous| {
            previous.start == sample.start && sample_interval(sample.at, previous.at).is_some()
        }) else {
            continue;
        };
        // Pause for one refresh after a wholly unavailable sample. A deferred
        // refresh records no failed reads, so the following refresh retries.
        sample.tcp.ipv4.defer_counter_reads = previous.tcp.ipv4.counters_unavailable();
        sample.tcp.ipv6.defer_counter_reads = previous.tcp.ipv6.counters_unavailable();
    }
    let tcp_ipv4 = scan_tcp_ipv4(current, table).unwrap_or_default();
    let tcp_ipv6 = scan_tcp_ipv6(current, table).unwrap_or_default();
    let udp_ipv4 = scan_udp_ipv4(current, table).is_some();
    let udp_ipv6 = scan_udp_ipv6(current, table).is_some();
    table.finish_refresh();
    for row in rows {
        let Some(now) = current.get_mut(&row.pid) else {
            row.detail.push_str(UNKNOWN_PROCESS);
            continue;
        };
        now.tcp.ipv4.table = tcp_ipv4;
        now.tcp.ipv6.table = tcp_ipv6;
        let tcp = Counts {
            ipv4: now.tcp.ipv4.count(),
            ipv6: now.tcp.ipv6.count(),
        };
        now.tcp.udp.ipv4.finish(udp_ipv4);
        now.tcp.udp.ipv6.finish(udp_ipv6);
        let udp = now.tcp.udp.counts();
        let previous = old
            .get(&row.pid)
            .filter(|previous| previous.start == now.start);
        let comparable = previous.filter(|previous| sample_interval(now.at, previous.at).is_some());
        let had_tcp =
            comparable.is_some_and(|sample| sample.tcp.ipv4.count > 0 || sample.tcp.ipv6.count > 0);
        let had_udp = comparable.is_some_and(|sample| sample.tcp.udp.counts().is_nonzero());
        // Share one creation-time check across the four tables when there are
        // endpoints to attribute or a recent nonempty snapshot to compare.
        if (tcp.is_nonzero() || udp.is_nonzero() || had_tcp || had_udp)
            && !Process::open(row.pid)
                .and_then(|process| process.times())
                .is_some_and(|verified| verified.start == now.start)
        {
            now.tcp = Snapshot::default();
            row.detail.push_str(UNKNOWN_PROCESS);
            continue;
        }
        row.tcp_connections = tcp.total();
        tcp.append_to(&mut row.detail, "TCP established", None);
        udp.append_to(
            &mut row.detail,
            "UDP endpoints",
            comparable.map(|sample| sample.tcp.udp.counts()),
        );
        if let Some(previous) = comparable {
            now.tcp
                .udp
                .append_binding_changes(&mut row.detail, previous.tcp.udp);
        }
        if udp.is_nonzero() {
            row.detail
                .push_str("\r\nUDP and QUIC transfer rates unavailable");
        }
        if let Some(previous) = comparable.filter(|_| tcp.is_nonzero() || had_tcp) {
            now.tcp.append_churn(&mut row.detail, &previous.tcp);
        }
        if !tcp.is_nonzero() {
            continue;
        }
        let rates = previous.and_then(|previous| now.tcp.rates(&previous.tcp));
        row.tcp_rate = rates.as_ref().map(|r| r.received + r.sent);
        if let Some(rates) = &rates {
            let Rates {
                connections,
                received,
                sent,
            } = rates;
            let _ = write!(
                row.detail,
                "\r\nSmoothed TCP payload · {received:.0} B/s received, {sent:.0} B/s acknowledged outbound across {connections}"
            );
            if let Some(total) = row.tcp_connections {
                let _ = write!(row.detail, " of {total} established connections");
            } else {
                row.detail.push_str(" continuing connections");
            }
        } else {
            row.detail.push_str("\r\nTCP transfer rate unavailable");
        }
        now.tcp.append_counter_coverage(
            &mut row.detail,
            rates.map_or(0, |rates| rates.connections),
            previous.is_some(),
        );
    }
}

fn tcp_sample(current: &mut HashMap<u32, Sample>, pid: u32, state: u32) -> Option<&mut Snapshot> {
    if state != ESTABLISHED {
        return None;
    }
    Some(&mut current.get_mut(&pid)?.tcp)
}

fn scan_tcp_ipv4(current: &mut HashMap<u32, Sample>, table: &mut Table) -> Option<TcpTable> {
    if scan_tcp_ipv4_counters(current, table).is_some() {
        return Some(TcpTable::Connections);
    }
    // The smaller owner-PID table still provides counts if module data is unavailable.
    table.tcp(AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS)?;
    let rows = unsafe {
        records::<MIB_TCPROW_OWNER_PID>(table, offset_of!(MIB_TCPTABLE_OWNER_PID, table))?
    };
    for row in rows {
        if let Some(sample) = tcp_sample(current, row.dwOwningPid, row.dwState) {
            sample.ipv4.count += 1;
        }
    }
    Some(TcpTable::Counts)
}

fn scan_tcp_ipv4_counters(current: &mut HashMap<u32, Sample>, table: &mut Table) -> Option<()> {
    table.tcp(AF_INET, TCP_TABLE_OWNER_MODULE_CONNECTIONS)?;
    let rows = unsafe {
        records::<MIB_TCPROW_OWNER_MODULE>(table, offset_of!(MIB_TCPTABLE_OWNER_MODULE, table))?
    };
    let mut remaining = MAX_READS_PER_FAMILY;
    for r in rows {
        let Some(sample) = tcp_sample(current, r.dwOwningPid, r.dwState) else {
            continue;
        };
        let local_port = r.dwLocalPort & u32::from(u16::MAX);
        let remote_port = r.dwRemotePort & u32::from(u16::MAX);
        let connection = Connection {
            created: r.liCreateTimestamp,
            local: (r.dwLocalAddr, local_port),
            remote: (r.dwRemoteAddr, remote_port),
        };
        sample.ipv4.observe(connection, &mut remaining, || {
            let row = MIB_TCPROW_LH {
                Anonymous: MIB_TCPROW_LH_0 { dwState: r.dwState },
                dwLocalAddr: r.dwLocalAddr,
                dwLocalPort: local_port,
                dwRemoteAddr: r.dwRemoteAddr,
                dwRemotePort: remote_port,
            };
            stats(|rw, rod, size| unsafe {
                GetPerTcpConnectionEStats(
                    &row,
                    TcpConnectionEstatsData,
                    rw,
                    0,
                    1,
                    null_mut(),
                    0,
                    0,
                    rod,
                    0,
                    size,
                )
            })
        });
    }
    Some(())
}

fn scan_tcp_ipv6(current: &mut HashMap<u32, Sample>, table: &mut Table) -> Option<TcpTable> {
    if scan_tcp_ipv6_counters(current, table).is_some() {
        return Some(TcpTable::Connections);
    }
    table.tcp(AF_INET6, TCP_TABLE_OWNER_PID_CONNECTIONS)?;
    let rows = unsafe {
        records::<MIB_TCP6ROW_OWNER_PID>(table, offset_of!(MIB_TCP6TABLE_OWNER_PID, table))?
    };
    for row in rows {
        if let Some(sample) = tcp_sample(current, row.dwOwningPid, row.dwState) {
            sample.ipv6.count += 1;
        }
    }
    Some(TcpTable::Counts)
}

fn scan_tcp_ipv6_counters(current: &mut HashMap<u32, Sample>, table: &mut Table) -> Option<()> {
    table.tcp(AF_INET6, TCP_TABLE_OWNER_MODULE_CONNECTIONS)?;
    let rows = unsafe {
        records::<MIB_TCP6ROW_OWNER_MODULE>(table, offset_of!(MIB_TCP6TABLE_OWNER_MODULE, table))?
    };
    let mut remaining = MAX_READS_PER_FAMILY;
    for r in rows {
        let Some(sample) = tcp_sample(current, r.dwOwningPid, r.dwState) else {
            continue;
        };
        let local_port = r.dwLocalPort & u32::from(u16::MAX);
        let remote_port = r.dwRemotePort & u32::from(u16::MAX);
        let connection = Connection {
            created: r.liCreateTimestamp,
            local: (r.ucLocalAddr, r.dwLocalScopeId, local_port),
            remote: (r.ucRemoteAddr, r.dwRemoteScopeId, remote_port),
        };
        sample.ipv6.observe(connection, &mut remaining, || {
            let row = MIB_TCP6ROW {
                State: MIB_TCP_STATE_ESTAB,
                LocalAddr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: r.ucLocalAddr,
                    },
                },
                dwLocalPort: local_port,
                dwLocalScopeId: r.dwLocalScopeId,
                RemoteAddr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: r.ucRemoteAddr,
                    },
                },
                dwRemotePort: remote_port,
                dwRemoteScopeId: r.dwRemoteScopeId,
            };
            stats(|rw, rod, size| unsafe {
                GetPerTcp6ConnectionEStats(
                    &row,
                    TcpConnectionEstatsData,
                    rw,
                    0,
                    1,
                    null_mut(),
                    0,
                    0,
                    rod,
                    0,
                    size,
                )
            })
        });
    }
    Some(())
}

fn scan_udp_ipv4(current: &mut HashMap<u32, Sample>, table: &mut Table) -> Option<()> {
    table.udp(AF_INET)?;
    let rows = unsafe {
        records::<MIB_UDPROW_OWNER_PID>(table, offset_of!(MIB_UDPTABLE_OWNER_PID, table))?
    };
    for row in rows {
        if let Some(sample) = current.get_mut(&row.dwOwningPid) {
            let port = row.dwLocalPort & u32::from(u16::MAX);
            sample.tcp.udp.ipv4.observe((row.dwLocalAddr, port));
        }
    }
    Some(())
}

fn scan_udp_ipv6(current: &mut HashMap<u32, Sample>, table: &mut Table) -> Option<()> {
    table.udp(AF_INET6)?;
    let rows = unsafe {
        records::<MIB_UDP6ROW_OWNER_PID>(table, offset_of!(MIB_UDP6TABLE_OWNER_PID, table))?
    };
    for row in rows {
        if let Some(sample) = current.get_mut(&row.dwOwningPid) {
            let port = row.dwLocalPort & u32::from(u16::MAX);
            sample
                .tcp
                .udp
                .ipv6
                .observe((row.ucLocalAddr, row.dwLocalScopeId, port));
        }
    }
    Some(())
}

// Never enable EStats. Even a successful call may return undefined data
// when Windows has not enabled collection for this connection.
fn stats(read: impl FnOnce(*mut u8, *mut u8, u32) -> u32) -> Result<Counters, CounterError> {
    let mut enabled = 0u8;
    let mut data = TCP_ESTATS_DATA_ROD_v0::default();
    let status = read(
        &mut enabled,
        std::ptr::addr_of_mut!(data).cast(),
        size_of::<TCP_ESTATS_DATA_ROD_v0>() as u32,
    );
    match status {
        0 if enabled == 1 => {}
        0 => return Err(CounterError::Disabled),
        ERROR_ACCESS_DENIED => return Err(CounterError::AccessDenied),
        _ => return Err(CounterError::ReadFailed),
    }
    Ok(Counters {
        // Sequence-space throughput excludes duplicate bytes caused by
        // retransmission. The outbound count follows cumulative TCP ACKs.
        received: data.ThruBytesReceived,
        sent: data.ThruBytesAcked,
        at: Instant::now(),
    })
}

#[derive(Default)]
pub(super) struct Table {
    // u64 supplies the alignment required by the creation timestamp.
    storage: Vec<u64>,
    bytes: usize,
}

impl Table {
    fn finish_refresh(&mut self) {
        const MAX_RETAINED_WORDS: usize = 64 * 1024 / size_of::<u64>();
        self.bytes = 0;
        if self.storage.capacity() > MAX_RETAINED_WORDS {
            self.storage = Vec::new();
        } else {
            // Reuse ordinary allocations without keeping endpoint addresses.
            self.storage.fill(0);
        }
    }

    fn tcp(&mut self, family: u16, class: TCP_TABLE_CLASS) -> Option<()> {
        self.read(|buffer, bytes| unsafe {
            GetExtendedTcpTable(buffer, bytes, 0, family.into(), class, 0)
        })
    }

    fn udp(&mut self, family: u16) -> Option<()> {
        self.read(|buffer, bytes| unsafe {
            GetExtendedUdpTable(buffer, bytes, 0, family.into(), UDP_TABLE_OWNER_PID, 0)
        })
    }

    fn read(&mut self, read: impl Fn(*mut c_void, &mut u32) -> u32) -> Option<()> {
        const MAX_ATTEMPTS: usize = 3;
        const MAX_BYTES: u32 = 8 * 1024 * 1024;
        const WORD_BYTES: usize = size_of::<u64>();
        if self.storage.is_empty() {
            self.storage.resize(4096 / WORD_BYTES, 0);
        }
        self.bytes = 0;
        for attempt in 1..=MAX_ATTEMPTS {
            let capacity = (self.storage.len() * WORD_BYTES) as u32;
            let mut bytes = capacity;
            match read(self.storage.as_mut_ptr().cast(), &mut bytes) {
                0 if bytes <= capacity => {
                    self.bytes = bytes as usize;
                    return Some(());
                }
                ERROR_INSUFFICIENT_BUFFER
                    if attempt < MAX_ATTEMPTS && bytes > capacity && bytes <= MAX_BYTES =>
                {
                    let words = (bytes as usize).div_ceil(WORD_BYTES);
                    self.storage
                        .try_reserve_exact(words - self.storage.len())
                        .ok()?;
                    self.storage.resize(words, 0);
                }
                _ => return None,
            }
        }
        None
    }
}

// Caller selects R and the row offset matching the table class and address family.
unsafe fn records<R>(table: &Table, offset: usize) -> Option<&[R]> {
    if table.bytes < size_of::<u32>()
        || table.bytes > std::mem::size_of_val(table.storage.as_slice())
    {
        return None;
    }
    let base = table.storage.as_ptr().cast::<u8>();
    let count = unsafe { base.cast::<u32>().read() } as usize;
    if count == 0 {
        return Some(&[]);
    }
    if count > table.bytes.checked_sub(offset)? / size_of::<R>() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(base.add(offset).cast(), count) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_rates_use_payload_counters_instead_of_segment_bytes() {
        let sample = |segment_bytes, payload_received, payload_acked| {
            stats(|enabled, data, _| {
                // The sampler supplies writable, aligned storage for both outputs.
                unsafe {
                    enabled.write(1);
                    data.cast::<TCP_ESTATS_DATA_ROD_v0>()
                        .write(TCP_ESTATS_DATA_ROD_v0 {
                            DataBytesIn: segment_bytes,
                            DataBytesOut: segment_bytes,
                            ThruBytesReceived: payload_received,
                            ThruBytesAcked: payload_acked,
                            ..TCP_ESTATS_DATA_ROD_v0::default()
                        });
                }
                0
            })
            .unwrap()
        };
        let old = sample(6_000, 600, 80);
        let mut now = sample(12_000, 800, 100);
        now.at = old.at + Duration::from_secs(2);
        assert_eq!(now.rates(&old), Some((100.0, 10.0)));
    }

    #[test]
    fn rates_match_the_tuple_and_creation_time_across_connection_churn() {
        let at = Instant::now();
        let interval = Duration::from_secs(2);
        let mut old = Snapshot::default();
        let mut now = Snapshot::default();
        let mut remaining = MAX_READS_PER_FAMILY;
        let v4 = |created, port| Connection {
            created,
            local: (1, port),
            remote: (2, 443),
        };
        let v6 = |scope| Connection {
            created: 5,
            local: ([1; 16], scope, 123),
            remote: ([2; 16], 0, 443),
        };
        let old_counters = || {
            Ok(Counters {
                received: 100,
                sent: 200,
                at,
            })
        };
        let new_counters = || {
            Ok(Counters {
                received: 140,
                sent: 300,
                at: at + interval,
            })
        };
        old.ipv4.observe(v4(5, 123), &mut remaining, old_counters);
        old.ipv4.observe(v4(5, 124), &mut remaining, old_counters);
        old.ipv4.observe(v4(5, 125), &mut remaining, old_counters);
        old.ipv6.observe(v6(2), &mut remaining, old_counters);
        old.ipv6.observe(v6(3), &mut remaining, old_counters);
        now.ipv4.observe(v4(5, 123), &mut remaining, new_counters);
        now.ipv4.observe(v4(6, 124), &mut remaining, new_counters);
        now.ipv4.observe(v4(5, 126), &mut remaining, new_counters);
        now.ipv6.observe(v6(2), &mut remaining, new_counters);
        now.ipv6.observe(v6(4), &mut remaining, new_counters);
        old.ipv4.table = TcpTable::Connections;
        now.ipv4.table = TcpTable::Connections;
        old.ipv6.table = TcpTable::Connections;
        now.ipv6.table = TcpTable::Connections;
        assert_eq!(now.ipv4.churn(&old.ipv4), Some((2, 2)));
        assert_eq!(now.ipv6.churn(&old.ipv6), Some((1, 1)));
        assert_eq!(
            now.rates(&old),
            Some(Rates {
                connections: 2,
                received: 40.0,
                sent: 100.0
            })
        );
    }

    #[test]
    fn connection_churn_is_unavailable_when_either_identity_set_is_incomplete() {
        let mut old = TcpFamily::default();
        let mut now = TcpFamily::default();
        old.table = TcpTable::Connections;
        now.table = TcpTable::Connections;
        let mut remaining = 0;
        for port in 0..=MAX_IDENTITIES_PER_PID_AND_FAMILY {
            now.observe(
                Connection {
                    created: 1,
                    local: port,
                    remote: 443,
                },
                &mut remaining,
                || panic!("counter budget exhausted"),
            );
        }
        assert!(now.tracking.is_none());
        assert_eq!(now.churn(&old), None);
        assert_eq!(old.churn(&now), None);
    }

    #[test]
    fn smoothing_uses_only_the_same_connections_consecutive_intervals() {
        let at = Instant::now();
        let observation = |received, at| Observation {
            counters: Counters {
                received,
                sent: 0,
                at,
            },
            smoothed: None,
        };
        let elapsed = Duration::from_secs(2);
        let first = observation(0, at);
        let mut second = observation(200, at + elapsed);
        let mut third = observation(200, at + elapsed * 2);
        assert_eq!(second.update(&first), Some((100.0, 0.0)));
        let (received, sent) = third.update(&second).unwrap();
        assert!(received > 0.0 && received < 100.0);
        assert_eq!(sent, 0.0);
    }

    #[test]
    fn counter_rates_reject_resets_and_stale_intervals() {
        let at = Instant::now();
        let old = Counters {
            received: 100,
            sent: 200,
            at,
        };
        let interval = Duration::from_secs(2);
        let now = Counters {
            received: 100,
            sent: 200,
            at: at + interval,
        };
        assert_eq!(now.rates(&old), Some((0.0, 0.0)));
        assert_eq!(
            Counters {
                received: 99,
                ..now
            }
            .rates(&old),
            None
        );
        assert_eq!(Counters { sent: 199, ..now }.rates(&old), None);
        assert_eq!(
            Counters {
                at: at + Duration::from_secs(15),
                ..now
            }
            .rates(&old),
            None
        );
        assert_eq!(Counters { at, ..now }.rates(&old), None);
    }

    #[test]
    fn disabled_stats_and_read_limits_do_not_prevent_counting() {
        let mut sample = TcpFamily::default();
        let mut remaining = MAX_READS_PER_FAMILY;
        for port in 0..MAX_READS_PER_PID_AND_FAMILY + 1 {
            let connection = Connection {
                created: 1,
                local: port as u32,
                remote: 443,
            };
            sample.observe(connection, &mut remaining, || {
                assert!(port < MAX_READS_PER_PID_AND_FAMILY);
                stats(|_, _, _| 0)
            });
        }
        assert_eq!(
            remaining,
            MAX_READS_PER_FAMILY - MAX_READS_PER_PID_AND_FAMILY
        );
        assert_eq!(sample.count as usize, MAX_READS_PER_PID_AND_FAMILY + 1);
        assert!(sample.tracking.as_ref().unwrap().counters.is_empty());

        let mut another_pid = TcpFamily::default();
        another_pid.observe(Connection::<u32>::default(), &mut remaining, || {
            panic!("missing timestamp")
        });
        remaining = 0;
        let connection = Connection {
            created: 1,
            local: 42,
            remote: 443,
        };
        another_pid.observe(connection, &mut remaining, || {
            panic!("read budget exhausted")
        });
        assert_eq!(another_pid.count, 2);
    }

    #[test]
    fn missing_families_preserve_partial_counts_without_reporting_a_total() {
        let partial = Counts {
            ipv4: Some(2),
            ipv6: None,
        };
        assert!(partial.is_nonzero());
        assert_eq!(partial.total(), None);
        let complete = Counts {
            ipv4: Some(2),
            ipv6: Some(0),
        };
        assert_eq!(complete.total(), Some(2));
    }

    #[test]
    fn table_parser_uses_returned_bytes_and_accepts_an_empty_aligned_table() {
        let offset = offset_of!(MIB_TCPTABLE_OWNER_MODULE, table);
        let table_with_count = |count, bytes| Table {
            storage: vec![count; 64],
            bytes,
        };
        let empty = table_with_count(0, size_of::<u32>());
        assert_eq!(
            unsafe { records::<MIB_TCPROW_OWNER_MODULE>(&empty, offset) }
                .unwrap()
                .len(),
            0
        );
        let truncated = table_with_count(1, offset + size_of::<MIB_TCPROW_OWNER_MODULE>() - 1);
        assert!(unsafe { records::<MIB_TCPROW_OWNER_MODULE>(&truncated, offset) }.is_none());
        let full = table_with_count(1, offset + size_of::<MIB_TCPROW_OWNER_MODULE>());
        assert_eq!(
            unsafe { records::<MIB_TCPROW_OWNER_MODULE>(&full, offset) }
                .unwrap()
                .len(),
            1
        );
    }
}
