//! Register WebRust2 MSE and embedded mpv children started by this Astra instance.
//! Their launch workers own the leases. Sampling opens no URL or command line.
use super::{Listing, Process};
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard},
};
use windows_sys::Win32::Foundation::HANDLE;

pub(super) const ROLE: &str = "WebRust2 Servo";
const DETAIL: &str = "Servo runs the page, JavaScript, media and graphics in a single-process job with your Windows user permissions.";
const APP_CONTAINER_DETAIL: &str = "Servo runs the page, JavaScript, media and graphics in one process. Astra checked the Windows AppContainer token and single-process job at launch.";

struct Registration {
    host: Option<usize>,
    start: u64,
    detail: &'static str,
}

static LIVE: Mutex<BTreeMap<u32, Registration>> = Mutex::new(BTreeMap::new());

fn registry() -> MutexGuard<'static, BTreeMap<u32, Registration>> {
    LIVE.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) struct Lease {
    pid: u32,
    start: u64,
}

pub(crate) fn host(pid: u32, start: Option<u64>) -> Option<usize> {
    let live = registry();
    let entry = live.get(&pid)?;
    (Some(entry.start) == start).then_some(entry.host).flatten()
}

impl Lease {
    pub(crate) fn mpv(child: &std::process::Child, host: usize) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        let start = Process::read_times(child.as_raw_handle())?.start;
        let pid = child.id();
        registry().insert(
            pid,
            Registration {
                start,
                host: Some(host),
                detail: "Embedded native video player",
            },
        );
        Some(Self { pid, start })
    }

    pub(crate) fn new(pid: u32, process: HANDLE, app_container_attested: bool) -> Option<Self> {
        let start = Process::read_times(process)?.start;
        let detail = if app_container_attested {
            APP_CONTAINER_DETAIL
        } else {
            DETAIL
        };
        registry().insert(
            pid,
            Registration {
                start,
                detail,
                host: None,
            },
        );
        Some(Self { pid, start })
    }
}

fn retire(live: &mut BTreeMap<u32, Registration>, pid: u32, start: u64) {
    if live.get(&pid).is_some_and(|entry| entry.start == start) {
        live.remove(&pid);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        retire(&mut registry(), self.pid, self.start);
    }
}

pub(super) fn extend(listings: &mut BTreeMap<u32, Listing>) {
    for (&pid, entry) in &*registry() {
        listings.entry(pid).or_insert(Listing {
            description: (
                if entry.host.is_some() {
                    "Native player"
                } else {
                    ROLE
                },
                entry.detail,
            ),
            launched_at: Some(entry.start),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_host_cannot_remove_a_newer_player_with_the_same_pid() {
        let mut live = BTreeMap::from([
            (
                42,
                Registration {
                    host: None,
                    start: 10,
                    detail: APP_CONTAINER_DETAIL,
                },
            ),
            (
                92,
                Registration {
                    host: None,
                    start: 24,
                    detail: DETAIL,
                },
            ),
        ]);
        retire(&mut live, 42, 9);
        assert_eq!(live[&42].start, 10);
        assert_eq!(live[&42].detail, APP_CONTAINER_DETAIL);
        retire(&mut live, 42, 10);
        assert_eq!(live.len(), 1);
        assert_eq!(live[&92].start, 24);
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
