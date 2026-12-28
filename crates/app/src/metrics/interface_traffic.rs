//! Passive, system-wide rates from operational physical network interfaces.
use super::network::sample_interval;
use std::{mem, ptr::NonNull, time::Instant};
use windows_sys::Win32::NetworkManagement::{
    IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2},
    Ndis::IfOperStatusUp,
};

const MAX_ACTIVE_ADAPTERS: usize = 64;
// First bit of the Windows MIB_IF_ROW2 InterfaceAndOperStatusFlags bitfield.
const HARDWARE_INTERFACE: u8 = 1;

#[derive(Default)]
pub(crate) struct Sampler {
    previous: Option<Snapshot>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Reading {
    Unavailable,
    NoActiveAdapters,
    Waiting,
    Rate { received: f64, sent: f64 },
}

impl Sampler {
    pub(crate) fn sample(&mut self) -> Reading {
        self.update(Snapshot::read())
    }

    fn update(&mut self, current: Option<Snapshot>) -> Reading {
        let previous = mem::replace(&mut self.previous, current);
        let Some(current) = &self.previous else {
            return Reading::Unavailable;
        };
        if current.adapters.is_empty() {
            return Reading::NoActiveAdapters;
        }
        previous
            .and_then(|previous| current.rates(&previous))
            .unwrap_or(Reading::Waiting)
    }
}

struct Snapshot {
    at: Instant,
    // The LUID is local to Windows. Keep only it and the two byte counters.
    adapters: Vec<Adapter>,
}

struct Adapter {
    luid: u64,
    received: u64,
    sent: u64,
}

impl Snapshot {
    fn read() -> Option<Self> {
        let mut table = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) } != 0 {
            return None;
        }
        let at = Instant::now();
        let table = InterfaceTable(NonNull::new(table)?);
        let mut adapters = Vec::new();
        // The OS owns an aligned table of NumEntries flexible-array rows.
        // Keep references within the lifetime of the FreeMibTable guard.
        let count = unsafe { (*table.0.as_ptr()).NumEntries } as usize;
        if count > 0 {
            let first =
                unsafe { std::ptr::addr_of!((*table.0.as_ptr()).Table) }.cast::<MIB_IF_ROW2>();
            let rows = unsafe { std::slice::from_raw_parts(first, count) };
            for row in rows {
                if row.OperStatus != IfOperStatusUp
                    || row.InterfaceAndOperStatusFlags._bitfield & HARDWARE_INTERFACE == 0
                {
                    continue;
                }
                if adapters.len() == MAX_ACTIVE_ADAPTERS {
                    return None;
                }
                adapters.try_reserve(1).ok()?;
                adapters.push(Adapter {
                    luid: unsafe { row.InterfaceLuid.Value },
                    received: row.InOctets,
                    sent: row.OutOctets,
                });
            }
        }
        adapters.sort_unstable_by_key(|adapter| adapter.luid);
        if adapters.windows(2).any(|pair| pair[0].luid == pair[1].luid) {
            return None;
        }
        Some(Self { at, adapters })
    }

    fn rates(&self, previous: &Self) -> Option<Reading> {
        let seconds = sample_interval(self.at, previous.at)?.as_secs_f64();
        if self.adapters.len() != previous.adapters.len() {
            return None;
        }
        let mut received = 0u64;
        let mut sent = 0u64;
        for (now, old) in self.adapters.iter().zip(&previous.adapters) {
            if now.luid != old.luid {
                return None;
            }
            received = received.checked_add(now.received.checked_sub(old.received)?)?;
            sent = sent.checked_add(now.sent.checked_sub(old.sent)?)?;
        }
        Some(Reading::Rate {
            received: received as f64 / seconds,
            sent: sent as f64 / seconds,
        })
    }
}

struct InterfaceTable(NonNull<MIB_IF_TABLE2>);

impl Drop for InterfaceTable {
    fn drop(&mut self) {
        unsafe { FreeMibTable(self.0.as_ptr().cast()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn snapshot(at: Instant, adapters: &[(u64, u64, u64)]) -> Option<Snapshot> {
        Some(Snapshot {
            at,
            adapters: adapters
                .iter()
                .map(|&(luid, received, sent)| Adapter {
                    luid,
                    received,
                    sent,
                })
                .collect(),
        })
    }

    #[test]
    fn computes_rate_across_stable_adapters_and_distinguishes_idle() {
        let mut sampler = Sampler::default();
        let at = Instant::now();
        let interval = Duration::from_secs(2);
        assert_eq!(
            sampler.update(snapshot(at, &[(1, 100, 250), (2, 1000, 10)])),
            Reading::Waiting
        );
        let counters = [(1, 200, 300), (2, 1400, 160)];
        assert_eq!(
            sampler.update(snapshot(at + interval, &counters)),
            Reading::Rate {
                received: 250.0,
                sent: 100.0,
            }
        );
        assert_eq!(
            sampler.update(snapshot(at + interval * 2, &counters)),
            Reading::Rate {
                received: 0.0,
                sent: 0.0,
            }
        );
    }

    #[test]
    fn waits_after_adapter_replacement_counter_reset_or_missing_snapshot() {
        let mut sampler = Sampler::default();
        let at = Instant::now();
        let interval = Duration::from_secs(2);
        sampler.update(snapshot(at, &[(1, 100, 0), (2, 100, 0)]));
        assert_eq!(
            sampler.update(snapshot(at + interval, &[(1, 200, 0), (3, 200, 0)])),
            Reading::Waiting
        );
        assert_eq!(
            sampler.update(snapshot(at + interval * 2, &[(1, 1000, 0), (3, 10, 0)])),
            Reading::Waiting
        );
        assert_eq!(sampler.update(None), Reading::Unavailable);
        assert_eq!(
            sampler.update(snapshot(at + interval * 4, &[(1, 2000, 0), (3, 200, 0)])),
            Reading::Waiting
        );
        assert_eq!(
            sampler.update(snapshot(at + interval * 8, &[(1, 3000, 0), (3, 300, 0)])),
            Reading::Waiting
        );
        assert_eq!(
            sampler.update(snapshot(at + interval * 9, &[])),
            Reading::NoActiveAdapters
        );
    }
}
