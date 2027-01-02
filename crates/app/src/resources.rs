//! Resource policies for shell-owned memory. WebView2 owns GPU scheduling,
//! decoding surfaces and compositor memory in separate processes.
use super::{metrics, queue, App, Msg, HWND};
use model::lifecycle::Pressure;
use std::{
    cell::Cell,
    ptr::null_mut,
    rc::Rc,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::core::HSTRING;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsWindow, KillTimer, SetTimer,
};

// Opt-in, foreground only. Never count idle feeds or shared renderer totals.
pub(super) fn sample_active_x(app: &App, seconds: u64) {
    use std::io::Write;
    let foreground = unsafe { GetForegroundWindow() };
    let Some(tab) = app
        .state
        .session
        .windows
        .iter()
        .filter_map(|w| w.active_tab())
        .find(|t| {
            app.live
                .get(&t.id)
                .is_some_and(|v| v.shown && v.parent == foreground)
                && model::navigation::web_url(&t.url)
                    .as_ref()
                    .is_some_and(engine::is_x_timeline)
                && !app.state.settings.compatibility_mode(&t.url)
        })
    else {
        return;
    };
    let view = &app.live[&tab.id].view;
    let Some(stamp) = view.document_stamp_for_source(&tab.url) else {
        return;
    };
    let (Some(env), Some(frame)) = (app.env.as_ref(), metrics::attribution::frame_id(&view.core))
    else {
        return;
    };
    let env = env.raw.clone();
    let start = Instant::now();
    let done = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        if status.is_ok() && json == "true" && stamp.is_current() {
            metrics::attribution::sample_main_renderer(&env, frame, move |info| {
                let Some(info) = info else { return };
                if info.other_tabs == Some(0)
                    && stamp.is_current()
                    && start.elapsed() < Duration::from_millis(350)
                    && unsafe { GetForegroundWindow() } == foreground
                {
                    let _ = writeln!(
                        std::io::stdout().lock(),
                        "X active t={seconds}s {}",
                        info.memory_report()
                    );
                }
            });
        }
        Ok(())
    }));
    let script = "document.hasFocus() && !document.hidden && !!document[Symbol.for('astra.lightweightX')]?.activePreview";
    let _ = unsafe { view.core.ExecuteScript(&HSTRING::from(script), &done) };
}

// A bounded developer comparison. Pin the first tab, document and unshared
// renderer. Do not retain a controller or attach a remote debugging endpoint.
pub(super) struct XRetention {
    start: Instant,
    step: usize,
    target: Option<(u64, engine::DocumentStamp)>,
    pid: Rc<Cell<Option<u32>>>,
}

impl XRetention {
    pub(super) fn new() -> Self {
        Self {
            start: Instant::now(),
            step: 0,
            target: None,
            pid: Rc::default(),
        }
    }

    pub(super) fn finished(&mut self, app: &App) -> bool {
        use std::io::Write;
        use webview2_com::CallDevToolsProtocolMethodCompletedHandler as Done;
        use windows::core::w;
        const AT: [u64; 4] = [8, 22, 27, 34];
        let seconds = self.start.elapsed().as_secs();
        let due = AT[self.step];
        if seconds < due {
            return false;
        }
        if app.profile.private || seconds > due + 3 {
            return true;
        }
        let tab = app
            .state
            .session
            .windows
            .iter()
            .filter_map(|win| win.active_tab())
            .find(|tab| {
                self.target.as_ref().is_none_or(|(id, _)| *id == tab.id)
                    && model::navigation::web_url(&tab.url)
                        .as_ref()
                        .is_some_and(engine::is_x_timeline)
                    && !app.state.settings.compatibility_mode(&tab.url)
                    && app.live.get(&tab.id).is_some_and(|live| live.shown)
            });
        let Some(tab) = tab else { return true };
        let view = &app.live[&tab.id].view;
        let Some(stamp) = view.document_stamp_for_source(&tab.url) else {
            return true;
        };
        if let Some((_, original)) = &self.target {
            if !original.is_current() || self.pid.get().is_none() {
                return true;
            }
        } else {
            self.target = Some((tab.id, stamp.clone()));
        }
        let core = view.core.clone();
        let (Some(env), Some(frame)) = (app.env.as_ref(), metrics::attribution::frame_id(&core))
        else {
            return true;
        };
        let pid = self.pid.clone();
        self.step += 1;
        let scheduled = metrics::attribution::sample_main_renderer(&env.raw, frame, move |info| {
            let Some(info) = info else { return };
            if info.other_tabs != Some(0)
                || !stamp.is_current()
                || pid.get().is_some_and(|v| v != info.pid)
            {
                return;
            }
            pid.set(Some(info.pid));
            if due == 27 {
                let start = Instant::now();
                let done = Done::create(Box::new(move |status, _| {
                    let _ = writeln!(
                        std::io::stdout().lock(),
                        "X collection    completed={} elapsed_ms={}",
                        status.is_ok(),
                        start.elapsed().as_millis()
                    );
                    Ok(())
                }));
                let _ = unsafe {
                    core.CallDevToolsProtocolMethod(
                        w!("HeapProfiler.collectGarbage"),
                        w!("{}"),
                        &done,
                    )
                };
                return;
            }
            // Read Windows counters before walking the DOM or requesting a dump.
            let summary = info.memory_report();
            let trace = std::env::var("ASTRA_X_ALLOCATIONS_ONCE").as_deref() == Ok("1");
            let probe = core.clone();
            engine::x_diagnostics::sample(&core, move |body| {
                if stamp.is_current() {
                    let _ = writeln!(
                        std::io::stdout().lock(),
                        "X retention    t={seconds}s\n{summary}\n{body}"
                    );
                    if trace {
                        let _ = engine::x_allocations::sample(&probe, info.pid);
                    }
                }
            });
        });
        scheduled.is_none() || self.step == AT.len()
    }
}

pub(super) struct GpuReport {
    pub timer: usize,
    start: Instant,
    hwnd: HWND,
    summary: String,
    tab: u64,
    document: Option<engine::DocumentStamp>,
    sampled: Option<(String, String)>,
    gpu: Option<Receiver<(String, String)>>,
    codecs: Rc<Cell<Option<String>>>,
    timeline: Option<Rc<Cell<Option<String>>>>,
}

impl Drop for GpuReport {
    fn drop(&mut self) {
        if self.timer != 0 {
            unsafe {
                KillTimer(null_mut(), self.timer);
            }
        }
    }
}

use ui::{icons, previews};

const KIB: usize = 1024;

fn budgets(pressure: Pressure, savings: bool, previews_enabled: bool) -> (usize, usize) {
    let (images, icons) = match pressure {
        Pressure::Critical => (0, 128 * KIB),
        Pressure::Elevated => (512 * KIB, 512 * KIB),
        Pressure::Normal if savings => (1024 * KIB, 512 * KIB),
        Pressure::Normal => (previews::DEFAULT_BUDGET, 1024 * KIB),
    };
    (if previews_enabled { images } else { 0 }, icons)
}

fn cache(label: &str, (entries, bytes): (usize, usize)) -> String {
    let unit = if entries == 1 { "entry" } else { "entries" };
    format!("{label}    {entries} {unit} · {bytes} bytes")
}

const SLICKDEALS_DOM: &str = r#"(() => {
    const root = document.getElementById("astra-lite");
    const deals = 'li[data-item-type="deal"]';
    return [!!root, root?.querySelectorAll(deals).length ?? 0,
        document.querySelectorAll(deals).length, document.getElementsByTagName("*").length,
        document.title === "Slickdeals Lite"];
})()"#;

fn write_slickdeals_report(report: String) {
    use std::io::Write;
    let _ = std::thread::Builder::new()
        .name("slickdeals-report".into())
        .spawn(move || {
            let _ = writeln!(std::io::stdout().lock(), "ASTRA_SLICKDEALS {report}");
        });
}

fn sample_x(
    allocations: bool,
    core: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
    env: Option<&engine::Environment>,
    done: impl FnOnce(String) + 'static,
) {
    let frame = metrics::attribution::frame_id(core);
    let env = env.map(|environment| environment.raw.clone());
    let probe = allocations.then(|| core.clone());
    engine::x_diagnostics::sample(core, move |report| {
        let complete = Rc::new(Cell::new(Some(done)));
        if let Some((env, frame)) = env.zip(frame) {
            let callback = complete.clone();
            let body = report.clone();
            if metrics::attribution::sample_main_renderer(&env, frame, move |renderer| {
                let summary = renderer.map_or_else(
                    || "X main renderer    unavailable".into(),
                    |info| {
                        if let Some(view) = probe {
                            let _ = engine::x_allocations::sample(&view, info.pid);
                        }
                        info.memory_report()
                    },
                );
                if let Some(done) = callback.take() {
                    done(format!("{summary}\n{body}"));
                }
            })
            .is_some()
            {
                return;
            }
        }
        if let Some(done) = complete.take() {
            done(report);
        }
    });
}

impl App {
    pub(super) fn cache_policy(&mut self) {
        let s = &self.state.settings;
        let (preview, icon) = budgets(
            self.pressure,
            s.lean_streaming
                || self.compact_once
                || self.compact_requested.unwrap_or(s.compact_javascript)
                || s.mode.trim().to_ascii_lowercase().starts_with("maximum"),
            s.tab_previews && !self.profile.private,
        );
        if preview == 0 {
            self.stop_capture();
        }
        previews::set_budget(preview);
        self.retire_missing_restore_previews();
        icons::set_budget(icon);
        self.prune_favicon_uploads();
    }

    pub(super) fn retire_missing_restore_previews(&self) {
        for (&window, frame) in &self.frames {
            if frame.retire_missing_restore_preview() {
                queue(Msg::RestorePreview(window));
            }
        }
    }

    pub(super) fn prune_favicon_uploads(&self) {
        for frame in self.frames.values() {
            frame.prune_favicons();
        }
    }

    // Explicit, one-shot diagnostic for a normal launch with redirected stdout.
    // Never open a tab, change focus, or start browser-wide remote debugging.
    pub(super) fn sample_visible_x(&self) {
        use std::io::Write;
        if self.profile.private {
            return;
        }
        // When multiple windows show X, profile the foreground feed first.
        let foreground = unsafe { GetForegroundWindow() };
        let windows = &self.state.session.windows;
        let focused = windows.iter().find(|w| {
            w.active_tab()
                .and_then(|t| self.live.get(&t.id))
                .is_some_and(|v| v.parent == foreground && v.shown)
        });
        for window in focused.into_iter().chain(windows.iter()) {
            let Some(tab) = window.active_tab() else {
                continue;
            };
            if self.state.settings.compatibility_mode(&tab.url)
                || !model::navigation::web_url(&tab.url)
                    .as_ref()
                    .is_some_and(engine::is_x_timeline)
            {
                continue;
            }
            let Some(live) = self.live.get(&tab.id).filter(|l| l.shown) else {
                continue;
            };
            let Some(stamp) = live.view.document_stamp_for_source(&tab.url) else {
                continue;
            };
            let started = Instant::now();
            sample_x(
                std::env::var("ASTRA_X_ALLOCATIONS_ONCE").as_deref() == Ok("1"),
                &live.view.core,
                self.env.as_ref(),
                move |report| {
                    if started.elapsed() < Duration::from_secs(4) && stamp.is_current() {
                        let _ =
                            std::thread::Builder::new()
                                .name("x-report".into())
                                .spawn(move || {
                                    let _ = writeln!(std::io::stdout().lock(), "{report}");
                                });
                    }
                },
            );
            break;
        }
    }

    // Compare a real Lite or full document during an explicit diagnostic launch.
    // The callback exports only counters and the known Lite title comparison.
    pub(super) fn sample_visible_slickdeals(&self, last_attempt: bool) -> bool {
        let foreground = unsafe { GetForegroundWindow() };
        let candidate = self
            .state
            .session
            .windows
            .iter()
            .filter_map(|window| {
                let tab = window.active_tab()?;
                let url = model::navigation::web_url(&tab.url)?;
                if url.scheme() != "https"
                    || url.port().is_some()
                    || !matches!(
                        url.host_str(),
                        Some("slickdeals.net" | "www.slickdeals.net")
                    )
                {
                    return None;
                }
                let live = self.live.get(&tab.id).filter(|live| live.shown)?;
                let stamp = live.view.document_stamp_for_source(&tab.url)?;
                Some((live, stamp))
            })
            .min_by_key(|(live, _)| live.parent != foreground);
        let Some((live, stamp)) = candidate else {
            if last_attempt {
                write_slickdeals_report("status=no_active_document".into());
            }
            return last_attempt;
        };
        let frame = metrics::attribution::frame_id(&live.view.core);
        let env = self.env.as_ref().map(|env| env.raw.clone());
        let callback = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
            let dom = status
                .ok()
                .filter(|_| json.len() < 128)
                .and_then(|_| serde_json::from_str::<(bool, u32, u32, u32, bool)>(&json).ok());
            let report = move |renderer: Option<metrics::attribution::MainRenderer>| {
                if !stamp.is_current() {
                    write_slickdeals_report("status=document_changed".into());
                    return;
                }
                let renderer = renderer.map_or_else(
                    || {
                        "main_renderer_pid=unavailable other_tabs_sharing_main_renderer=unavailable"
                            .into()
                    },
                    |renderer| {
                        let shared = renderer
                            .other_tabs
                            .map_or_else(|| "unavailable".into(), |count| count.to_string());
                        format!(
                            "main_renderer_pid={} other_tabs_sharing_main_renderer={shared}",
                            renderer.pid
                        )
                    },
                );
                let dom = dom.map_or_else(
                    || "dom=unavailable".into(),
                    |(lite, lite_deals, page_deals, elements, title_is_lite)| {
                        format!(
                            "lite_dom={lite} lite_deals={lite_deals} page_deals={page_deals} \
                             dom_elements={elements} title_is_lite={title_is_lite}"
                        )
                    },
                );
                write_slickdeals_report(format!("{renderer} {dom}"));
            };
            if env.as_ref().zip(frame).is_none_or(|(env, frame)| {
                metrics::attribution::sample_main_renderer(env, frame, report.clone()).is_none()
            }) {
                report(None);
            }
            Ok(())
        }));
        if unsafe {
            live.view
                .core
                .ExecuteScript(&HSTRING::from(SLICKDEALS_DOM), &callback)
        }
        .is_err()
        {
            write_slickdeals_report("status=script_start_failed".into());
        }
        true
    }

    pub(super) fn gpu_memory(&mut self, hwnd: HWND, id: u64) {
        if self.gpu_report.is_some() {
            return;
        }
        let address_paint = self
            .frames
            .values()
            .find(|frame| frame.hwnd == hwnd)
            .map_or_else(
                || "Native address background unavailable.".into(),
                |frame| frame.address_paint_summary(),
            );
        let metrics::gpu_snapshot::Snapshot {
            gpu,
            commit_mib: mb,
            system_memory: system,
            resident,
        } = metrics::gpu_snapshot::sample(self.env.as_ref().map(|e| &e.raw), hwnd);
        let status = Pressure::from_usage(&self.state.settings, mb, system);
        let ram = if system.physical_total_bytes == 0 {
            "system RAM reading unavailable".into()
        } else {
            format!(
                "system RAM in use {}% · {} MiB available",
                system.physical_used_percent,
                system.physical_available_bytes / (1024 * 1024),
            )
        };
        let suspended = self
            .live
            .values()
            .filter(|v| v.suspended_at.is_some())
            .count();
        let unloaded = self
            .state
            .session
            .windows
            .iter()
            .flat_map(|w| w.tabs.iter())
            .filter(|t| t.discarded)
            .count();
        let skipped = self
            .live
            .values()
            .map(|l| l.view.skipped_artwork())
            .sum::<u64>();
        let lean = if self.state.settings.lean_streaming {
            "On"
        } else {
            "Off"
        };
        let preference = self.state.settings.compact_javascript;
        let compact = match self.compact_requested {
            _ if self.memory_saver => "Requested with V8 memory saver for this session",
            _ if self.compact_once => "Requested by --compact-js for this launch",
            None if preference => "Will request on first site",
            None => "Off",
            Some(true) if !preference => "Requested · off after restart",
            Some(false) if preference => "Off · will request after restart",
            Some(true) => "Requested for this profile",
            Some(false) => "Off",
        };
        let summary=format!(
            "{resident}\nCompact JavaScript    {compact}\nLean streaming    {lean} · {skipped} artwork requests skipped across loaded tabs\nBrowser private commit    {mb} MiB · {ram}\nPressure    {status:?} · {suspended} suspended · {unloaded} unloaded\n{}\n{}\n\n{address_paint}",
            cache("Previews",previews::stats()),cache("Icons",icons::stats())
        );
        let codecs = Rc::new(Cell::new(None));
        let document = self
            .live
            .get(&id)
            .filter(|l| l.shown)
            .and_then(|l| l.view.document_stamp());
        self.gpu_report = Some(GpuReport {
            hwnd,
            tab: id,
            document,
            sampled: None,
            start: Instant::now(),
            timer: unsafe { SetTimer(null_mut(), 0, 40, None) },
            gpu,
            summary,
            codecs,
            timeline: None,
        });
        self.poll_gpu_report();
    }

    // Keep native window input and the WebView2 apartment responsive while
    // waiting for the independent codec checks and Windows counter snapshot.
    pub(super) fn poll_gpu_report(&mut self) {
        let Some(r) = self.gpu_report.as_mut() else {
            return;
        };
        if unsafe { IsWindow(r.hwnd) } == 0 || !self.frames.values().any(|f| f.hwnd == r.hwnd) {
            self.gpu_report = None;
            return;
        }
        // Sample normal page activity before the on-demand WebGL draw. Both
        // stages have independent deadlines and run without blocking input.
        if r.sampled.is_none() {
            let sample = match r.gpu.as_ref().map(|rx| rx.try_recv()) {
                Some(Ok(pair)) => pair,
                Some(Err(TryRecvError::Empty)) if r.start.elapsed() < Duration::from_secs(3) => {
                    return
                }
                _ => (
                    "WebView2 GPU process counters unavailable.".into(),
                    "Adapter snapshot unavailable.".into(),
                ),
            };
            r.sampled = Some(sample);
            r.start = Instant::now();
            if let Some(live) = self.live.get(&r.tab).filter(|l| {
                l.shown && l.parent == r.hwnd && r.document.as_ref().is_some_and(|d| d.is_current())
            }) {
                if self.state.session.tab(r.tab).is_some_and(|tab| {
                    !self.state.settings.compatibility_mode(&tab.url)
                        && model::navigation::web_url(&tab.url)
                            .as_ref()
                            .is_some_and(engine::is_x_timeline)
                }) {
                    let slot = Rc::new(Cell::new(None));
                    r.timeline = Some(slot.clone());
                    sample_x(false, &live.view.core, self.env.as_ref(), move |report| {
                        slot.set(Some(report))
                    });
                }
                let slot = r.codecs.clone();
                engine::gpu_capabilities::inspect(&live.view.core, move |report| {
                    slot.set(Some(report))
                });
            } else {
                r.codecs.set(Some(
                    "Open a web page to check WebView2 file decoding estimates.".into(),
                ));
            }
        }
        if let Some(slot) = &r.timeline {
            if r.document.as_ref().is_some_and(|d| d.is_current()) {
                match slot.take() {
                    Some(report) => r.summary.push_str(&format!("\n\n{report}")),
                    None if r.start.elapsed() < Duration::from_secs(4) => return,
                    None => r.summary.push_str("\nX memory counters unavailable."),
                }
            }
            r.timeline = None;
        }
        let caps = match r.codecs.take() {
            _ if r.document.as_ref().is_some_and(|d| !d.is_current()) => {
                "The page changed. Reopen GPU and memory to check the current page.".into()
            }
            Some(caps) => caps,
            None if r.start.elapsed() < Duration::from_secs(6) => return,
            None => "WebView2 decoding estimates unavailable.".into(),
        };
        let Some((gpu, adapters)) = &r.sampled else {
            return;
        };
        let hwnd = r.hwnd;
        let savings = self.reclaim.summary();
        let text=format!("{gpu}\n{}\n\n{savings}\n\n{caps}\n\nUse Playback statistics (Ctrl+Shift+U) to check the current decoder. Task Manager (Shift+Esc) shows GPU memory by process.\n\nGraphics adapter (DXGI)\n{}",r.summary,adapters);
        queue(Msg::Exec(Box::new(move || {
            if unsafe { IsWindow(hwnd) } != 0 {
                ui::dialog::report(hwnd, "GPU and memory", &text);
            }
        })));
        self.gpu_report = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_budgets_follow_pressure_and_disable_policy() {
        for savings in [false, true] {
            let (normal, icons) = budgets(Pressure::Normal, savings, true);
            let (elevated, limited) = budgets(Pressure::Elevated, savings, true);
            assert!(normal > elevated && icons >= limited);
            assert_eq!(budgets(Pressure::Critical, savings, true), (0, 128 * KIB));
            for pressure in [Pressure::Normal, Pressure::Elevated, Pressure::Critical] {
                assert_eq!(budgets(pressure, savings, false).0, 0);
            }
        }
    }
}
