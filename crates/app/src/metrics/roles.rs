//! Classify only the WebView2 renderer and utility PIDs in this snapshot.
//! WMI stays off the UI apartment. Only static role labels leave the worker.
use super::{Description, Process, Row, Sample};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::mpsc::{sync_channel, Receiver, TryRecvError},
};
use windows::{
    core::{w, BSTR, PCWSTR},
    Win32::System::{
        Com::*,
        Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE},
        Variant::VARIANT,
        Wmi::*,
    },
};
use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Utility,
    Renderer,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Target {
    pid: u32,
    start: u64,
    kind: Kind,
}

type Labels = HashMap<Target, Option<Description>>;

#[derive(Default)]
struct Cache {
    known: Labels,
    pending: Option<Receiver<Labels>>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

pub(super) fn update(samples: &HashMap<u32, Sample>, rows: &mut [Row]) {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(rx) = &cache.pending {
            match rx.try_recv() {
                Ok(labels) => {
                    cache.known.extend(labels);
                    cache.pending = None;
                }
                Err(TryRecvError::Disconnected) => cache.pending = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        cache
            .known
            .retain(|key, _| samples.get(&key.pid).is_some_and(|s| s.start == key.start));
        let mut missing = Labels::new();
        for row in rows {
            let kind = match row.role.as_str() {
                "Utility" => Kind::Utility,
                "Renderer" => Kind::Renderer,
                _ => continue,
            };
            let Some(sample) = samples.get(&row.pid) else {
                continue;
            };
            let key = Target {
                pid: row.pid,
                start: sample.start,
                kind,
            };
            match cache.known.get(&key).copied() {
                Some(Some((role, detail))) => {
                    row.role = role.into();
                    row.detail = detail.into();
                }
                None => {
                    missing.insert(key, None);
                }
                _ => {}
            }
        }
        if cache.pending.is_none() && !missing.is_empty() {
            let (tx, rx) = sync_channel(1);
            // One detached batch at a time. Never join a slow WMI call at exit.
            let spawned = std::thread::Builder::new()
                .name("webview-roles".into())
                .spawn(move || {
                    unsafe {
                        if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                            if let Ok(service) = connect() {
                                for (&key, role) in &mut missing {
                                    *role = query(&service, key);
                                }
                            }
                            CoUninitialize();
                        }
                    }
                    let _ = tx.send(missing);
                });
            if spawned.is_ok() {
                cache.pending = Some(rx);
            }
        }
    });
}

fn connect() -> windows::core::Result<IWbemServices> {
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let empty = BSTR::new();
        let service = locator.ConnectServer(
            &BSTR::from(r"ROOT\CIMV2"),
            &empty,
            &empty,
            &empty,
            WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
            &empty,
            None,
        )?;
        CoSetProxyBlanket(
            &service,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        Ok(service)
    }
}

fn query(service: &IWbemServices, key: Target) -> Option<Description> {
    // Verify creation time on both sides of the query to reject PID reuse.
    if Process::open(key.pid)?.times()?.start != key.start {
        return None;
    }
    let mut object = None;
    let mut value = VARIANT::default();
    unsafe {
        service
            .GetObject(
                &BSTR::from(format!("Win32_Process.Handle=\"{}\"", key.pid)),
                WBEM_FLAG_RETURN_WBEM_COMPLETE,
                None,
                Some(&mut object),
                None,
            )
            .ok()?;
        object?
            .Get(w!("CommandLine"), 0, &mut value, None, None)
            .ok()?;
    }
    let line = BSTR::try_from(&value).ok()?;
    if line.is_empty() || line.contains(&0) || Process::open(key.pid)?.times()?.start != key.start {
        return None;
    }
    // Parse Windows quoting before matching switches. Titles, path fragments
    // and URLs containing the same words must never alter classification.
    let mut count = 0;
    let args = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if args.is_null() {
        return None;
    }
    let mut flags = Flags::default();
    unsafe {
        for i in 0..count {
            let arg = PCWSTR(*args.add(i as usize));
            let Ok(text) = arg.to_string() else {
                flags.conflict = true;
                break;
            };
            if i == 0 {
                if !text
                    .rsplit(['\\', '/'])
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("msedgewebview2.exe"))
                {
                    break;
                }
            } else if text == "--" {
                break;
            } else {
                flags.observe(&text);
            }
        }
        LocalFree(args.cast());
    }
    flags.description(key.kind)
}

#[derive(Default)]
struct Flags {
    utility: bool,
    renderer: bool,
    network: bool,
    extension: bool,
    conflict: bool,
}

impl Flags {
    fn observe(&mut self, token: &str) {
        match token {
            "--type=utility" => self.utility = true,
            "--type=renderer" => self.renderer = true,
            "--utility-sub-type=network.mojom.NetworkService" => self.network = true,
            "--extension-process" => self.extension = true,
            _ if token.starts_with("--type=") || token.starts_with("--utility-sub-type=") => {
                self.conflict = true
            }
            _ => {}
        }
    }

    fn description(&self, kind: Kind) -> Option<Description> {
        if self.conflict || self.utility == self.renderer || self.network == self.extension {
            return None;
        }
        match kind {
            Kind::Utility if self.utility && self.network => {
                Some(("Network service", "Shared WebView2 network service"))
            }
            Kind::Renderer if self.renderer && self.extension => Some((
                "Extension renderer",
                "WebView2 extension process. Totals may cover multiple extensions.",
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_exact_switches_matching_the_runtime_kind() {
        let mut flags = Flags::default();
        flags.observe("--type=renderer");
        flags.observe("--label=--extension-process");
        assert!(flags.description(Kind::Renderer).is_none());
        flags.observe("--extension-process");
        assert_eq!(
            flags.description(Kind::Renderer).unwrap().0,
            "Extension renderer"
        );
        assert!(flags.description(Kind::Utility).is_none());
    }

    #[test]
    fn conflicting_subtypes_stay_generic() {
        let mut flags = Flags::default();
        flags.observe("--type=utility");
        flags.observe("--utility-sub-type=network.mojom.NetworkService");
        assert_eq!(
            flags.description(Kind::Utility).unwrap().0,
            "Network service"
        );
        flags.observe("--utility-sub-type=audio.mojom.AudioService");
        assert!(flags.description(Kind::Utility).is_none());
    }
}
