//! Register only pinned WebRust2 MSE children started by this Astra instance.
//! Their launch workers own the leases. Sampling opens no URL or command line.
use super::{Listing, Process};
use std::{
    collections::BTreeMap,
    os::windows::io::AsRawHandle,
    process::Child,
    sync::{Mutex, MutexGuard},
};

pub(super) const ROLE: &str = "WebRust2 Servo";
const DETAIL: &str = "Separate Servo window launched by Astra. Includes the page, JavaScript, media and graphics in one process. It has no browser security sandbox.";
static LIVE: Mutex<BTreeMap<u32, u64>> = Mutex::new(BTreeMap::new());

fn registry() -> MutexGuard<'static, BTreeMap<u32, u64>> {
    LIVE.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) struct Lease {
    pid: u32,
    start: u64,
}

impl Lease {
    pub(crate) fn new(child: &Child) -> Option<Self> {
        let pid = child.id();
        let start = Process::read_times(child.as_raw_handle())?.start;
        registry().insert(pid, start);
        Some(Self { pid, start })
    }
}

fn retire(live: &mut BTreeMap<u32, u64>, pid: u32, start: u64) {
    if live.get(&pid) == Some(&start) {
        live.remove(&pid);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        retire(&mut registry(), self.pid, self.start);
    }
}

pub(super) fn extend(listings: &mut BTreeMap<u32, Listing>) {
    for (&pid, &start) in &*registry() {
        listings.entry(pid).or_insert(Listing {
            description: (ROLE, DETAIL),
            launched_at: Some(start),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_host_cannot_remove_a_newer_player_with_the_same_pid() {
        let mut live = BTreeMap::from([(42, 10), (92, 24)]);
        retire(&mut live, 42, 9);
        assert_eq!(live[&42], 10);
        retire(&mut live, 42, 10);
        assert_eq!(live, BTreeMap::from([(92, 24)]));
    }

    #[test]
    fn process_sample_requires_original_creation_time() {
        let pid = std::process::id();
        let current = Process::open(pid).unwrap().times().unwrap().start;
        let mut listing = Listing {
            description: (ROLE, DETAIL),
            launched_at: Some(current),
        };
        assert!(listing.open(pid).is_some());
        listing.launched_at = Some(current.wrapping_sub(1));
        assert!(listing.open(pid).is_none());
    }
}
