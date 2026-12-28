//! Desktop-wide telemetry for the on-demand GPU report. WebView2 retains
//! ownership of its visuals, swap chains and input routing.
use std::{fmt::Write, mem::size_of, ptr::null_mut, time::Instant};
use windows::Win32::Graphics::DirectComposition::{
    COMPOSITION_FRAME_ID_COMPLETED, COMPOSITION_FRAME_ID_TYPE, COMPOSITION_FRAME_STATS,
    COMPOSITION_STATS_MAX_TARGETS, COMPOSITION_TARGET_ID, COMPOSITION_TARGET_STATS,
};
use windows_sys::{
    core::{s, w},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO, UNSIGNED_RATIO},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

pub(super) struct Sample {
    at: Instant,
    id: u64,
    targets: Vec<(COMPOSITION_TARGET_ID, Option<COMPOSITION_TARGET_STATS>)>,
}

pub(super) fn report(before: Option<Sample>) -> String {
    let after = sample();
    let mut timing = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // Windows requires a null HWND for desktop timing. Copy packed fields by value.
    let rates = if unsafe { DwmGetCompositionTimingInfo(null_mut(), &mut timing) } == 0 {
        format!(
            "DWM composition {} · refresh {}",
            rate(timing.rateCompose),
            rate(timing.rateRefresh),
        )
    } else {
        "DWM timing unavailable".into()
    };
    let frame = after.map_or_else(
        || "DirectComposition statistics unavailable".into(),
        |end| describe(before.as_ref(), &end),
    );
    format!(
        "Desktop composition (all apps)    {rates}\r\n{frame}\r\n\
         WebView2 chooses the presentation path for each surface. \
         Desktop counters cannot identify a tab’s path or video frame rate."
    )
}

fn rate(value: UNSIGNED_RATIO) -> String {
    match (value.uiNumerator, value.uiDenominator) {
        (0, _) | (_, 0) => "unknown".into(),
        (n, d) => format!("{:.2} Hz", f64::from(n) / f64::from(d)),
    }
}

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

pub(super) fn sample() -> Option<Sample> {
    // These exports are optional on older Windows versions. Resolve only the
    // system DLL and retain the loader reference for the entire query.
    let handle =
        unsafe { LoadLibraryExW(w!("dcomp.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if handle.is_null() {
        return None;
    }
    let library = Library(handle);
    type Proc = unsafe extern "system" fn() -> isize;
    type GetId = unsafe extern "system" fn(COMPOSITION_FRAME_ID_TYPE, *mut u64) -> i32;
    type GetFrame = unsafe extern "system" fn(
        u64,
        *mut COMPOSITION_FRAME_STATS,
        u32,
        *mut COMPOSITION_TARGET_ID,
        *mut u32,
    ) -> i32;
    type GetTarget = unsafe extern "system" fn(
        u64,
        *const COMPOSITION_TARGET_ID,
        *mut COMPOSITION_TARGET_STATS,
    ) -> i32;
    // The signatures match dcomp.h. No function pointer leaves this scope.
    let (get_id, get_frame, get_target) = unsafe {
        (
            std::mem::transmute::<Proc, GetId>(GetProcAddress(
                library.0,
                s!("DCompositionGetFrameId"),
            )?),
            std::mem::transmute::<Proc, GetFrame>(GetProcAddress(
                library.0,
                s!("DCompositionGetStatistics"),
            )?),
            GetProcAddress(library.0, s!("DCompositionGetTargetStatistics"))
                .map(|p| std::mem::transmute::<Proc, GetTarget>(p)),
        )
    };
    let mut id = 0;
    if unsafe { get_id(COMPOSITION_FRAME_ID_COMPLETED, &mut id) } != 0 || id == 0 {
        return None;
    }
    let at = Instant::now();
    let mut frame = COMPOSITION_FRAME_STATS::default();
    let mut targets = [COMPOSITION_TARGET_ID::default(); COMPOSITION_STATS_MAX_TARGETS as usize];
    let mut count = 0;
    let status = unsafe {
        get_frame(
            id,
            &mut frame,
            COMPOSITION_STATS_MAX_TARGETS,
            targets.as_mut_ptr(),
            &mut count,
        )
    };
    if status != 0 || count == 0 {
        return None;
    }
    let targets = targets.get(..count as usize)?;
    let targets = targets
        .iter()
        .map(|&target| {
            let stats = get_target.and_then(|read| {
                let mut stats = COMPOSITION_TARGET_STATS::default();
                (unsafe { read(id, &target, &mut stats) } == 0).then_some(stats)
            });
            (target, stats)
        })
        .collect();
    Some(Sample { at, id, targets })
}

fn describe(before: Option<&Sample>, end: &Sample) -> String {
    let count = end.targets.len();
    let mut same = 0;
    let mut split = 0;
    let mut peak = None;
    let mut sampled = 0;
    let mut timestamped = 0;
    for (target, stats) in &end.targets {
        let display = target.displayAdapterLuid;
        let render = target.renderAdapterLuid;
        if display != Default::default() && render != Default::default() {
            if display == render {
                same += 1;
            } else {
                split += 1;
            }
        }
        if let Some(stats) = stats {
            sampled += 1;
            timestamped += usize::from(stats.presentTime != 0);
            peak = Some(stats.outstandingPresents.max(peak.unwrap_or_default()));
        }
    }
    let unknown = count - same - split;
    let presents = match peak {
        Some(n) => format!(
            "Most outstanding presents on one target    {n} ({sampled}/{count} targets sampled)\r\n\
             Targets with a present timestamp in this desktop frame    {timestamped}/{sampled}"
        ),
        None => "Outstanding presents unavailable".into(),
    };
    let mut report = format!(
        "DirectComposition · last completed desktop frame\r\n\
         Render and display adapters by target    same {same} · different {split} · unknown {unknown}\r\n\
         {presents}"
    );
    // Reuse the GPU counter interval. A missing GPU process or a failed
    // counter query may leave almost no time between the two observations.
    let Some(start) = before else {
        return report;
    };
    let ms = end.at.saturating_duration_since(start.at).as_millis();
    if ms < 50 {
        return report;
    }
    if start.id == end.id {
        let _ = write!(
            report,
            "\r\nSame completed desktop frame at both samples ({ms} ms apart)"
        );
        return report;
    }
    if end.id < start.id {
        let _ = write!(
            report,
            "\r\nCompleted desktop frame ID moved backwards ({ms} ms apart). Counter changes unavailable."
        );
        return report;
    }
    let _ = write!(
        report,
        "\r\nDesktop counter changes (samples {ms} ms apart)"
    );
    let mut matched = 0;
    for (index, (target, stats)) in end.targets.iter().enumerate().take(8) {
        let Some(current) = stats else {
            continue;
        };
        // Match the entire target identity, including both adapter LUIDs.
        // Display order can change while the worker is sampling.
        let Some((_, Some(previous))) = start.targets.iter().find(|(id, _)| id == target) else {
            continue;
        };
        let old = previous.completedStats;
        let new = current.completedStats;
        if old.time == 0 || new.time < old.time {
            continue;
        }
        let (Some(completed), Some(refreshes)) = (
            new.presentCount.checked_sub(old.presentCount),
            new.refreshCount.checked_sub(old.refreshCount),
        ) else {
            continue;
        };
        matched += 1;
        let _ = write!(
            report,
            "\r\n    Target {} · {completed} completed presents · {refreshes} refreshes · outstanding {} → {}",
            index + 1,
            previous.outstandingPresents,
            current.outstandingPresents
        );
    }
    if matched < count {
        let _ = write!(
            report,
            "\r\n    Showing {matched}/{count} targets with comparable counters (limit 8)"
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn counts_present_timestamps_only_on_queried_desktop_targets() {
        let present = COMPOSITION_TARGET_STATS {
            presentTime: 123,
            ..Default::default()
        };
        let end = Sample {
            at: Instant::now(),
            id: 1,
            targets: vec![
                (Default::default(), Some(present)),
                (
                    Default::default(),
                    Some(COMPOSITION_TARGET_STATS::default()),
                ),
                (Default::default(), None),
            ],
        };
        let report = describe(None, &end);
        assert!(report.contains("2/3 targets sampled"));
        assert!(report.contains("Targets with a present timestamp in this desktop frame    1/2"));
    }

    #[test]
    fn backwards_composition_frame_id_does_not_report_target_deltas() {
        let at = Instant::now();
        let start = Sample {
            at,
            id: 10,
            targets: vec![],
        };
        let end = Sample {
            at: at + Duration::from_millis(400),
            id: 1,
            targets: vec![],
        };
        let report = describe(Some(&start), &end);
        assert!(report.contains("Counter changes unavailable"));
        assert!(!report.contains("Desktop counter changes"));
    }
}
