//! In-memory private commit history for the existing 15-second pressure sweep.
//! Tab counts are the only context retained. No URLs, titles or process IDs.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HOUR: Duration = Duration::from_secs(3_600);
const MAX_SAMPLES: usize = 3_600 / 15 + 1; // Include both endpoints.
const MAX_GAP: Duration = Duration::from_secs(45);
const WARMUP: Duration = Duration::from_secs(5 * 60);
const TREND_WINDOW: Duration = Duration::from_secs(15 * 60);
const RETENTION_WINDOW: Duration = Duration::from_secs(40 * 60);

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    mib: u64,
    tabs: usize,
}

pub struct Trend {
    started: Instant,
    history: VecDeque<Sample>,
    peak_mib: u64,
}

impl Default for Trend {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            history: VecDeque::new(),
            peak_mib: 0,
        }
    }
}

impl Trend {
    pub fn record(&mut self, private_commit_mib: u64, tab_count: usize) {
        self.record_at(Instant::now(), private_commit_mib, tab_count);
    }

    fn record_at(&mut self, at: Instant, mib: u64, tabs: usize) {
        if at < self.started || self.history.back().is_some_and(|s| at <= s.at) {
            return;
        }
        // Don't connect a trend across a missing reading or a long pause.
        if mib == 0
            || self
                .history
                .back()
                .is_some_and(|s| at.duration_since(s.at) > MAX_GAP)
        {
            self.history.clear();
        }
        if mib == 0 {
            return;
        }
        self.peak_mib = self.peak_mib.max(mib);
        while self.history.len() >= MAX_SAMPLES
            || self
                .history
                .front()
                .is_some_and(|s| at.duration_since(s.at) > HOUR)
        {
            self.history.pop_front();
        }
        self.history.push_back(Sample { at, mib, tabs });
    }

    pub fn description(&self) -> Option<String> {
        self.describe_at(Instant::now())
    }

    fn describe_at(&self, now: Instant) -> Option<String> {
        if self.peak_mib == 0 {
            return None;
        }
        let uptime = now.checked_duration_since(self.started)?.as_secs() / 60;
        let current = match self.history.back() {
            Some(latest) if now.checked_duration_since(latest.at)? <= MAX_GAP => Some(latest),
            _ => None,
        };
        let commit = current.map_or_else(
            || "Private commit unavailable".to_owned(),
            |sample| format!("Private commit {} MiB", sample.mib),
        );
        let mut description = format!("{commit} · Peak {} MiB", self.peak_mib);
        if let Some(latest) = current {
            let start = self
                .history
                .iter()
                .rposition(|s| latest.at.duration_since(s.at) >= TREND_WINDOW)
                .unwrap_or(0);
            let baseline = self.history[start];
            let elapsed = latest.at.duration_since(baseline.at);
            let minutes = elapsed.as_secs() / 60;
            if minutes > 0 {
                let endpoints = (latest.mib, baseline.mib);
                let (recent_mib, baseline_mib) = if elapsed >= TREND_WINDOW {
                    self.median_commit_at(self.history.len() - 1)
                        .zip(self.median_commit_at(start))
                        .unwrap_or(endpoints)
                } else {
                    endpoints
                };
                let change = i128::from(recent_mib) - i128::from(baseline_mib);
                let (min_tabs, max_tabs) = self
                    .history
                    .range(start..)
                    .fold((latest.tabs, latest.tabs), |(min, max), sample| {
                        (min.min(sample.tabs), max.max(sample.tabs))
                    });
                let tab_context = match (min_tabs, max_tabs) {
                    (1, 1) => "1 tab".to_owned(),
                    (min, max) if min == max => format!("{max} tabs"),
                    (min, max) => format!("{min}–{max} tabs"),
                };
                description.push_str(&format!(" · {change:+} MiB in {minutes}m · {tab_context}"));
            }
            if let Some(increase) = self.rising_floor(RETENTION_WINDOW, 8, 96) {
                description.push_str(&format!(
                    " · Possible leak. Commit floor +{increase} MiB across 40m. Inspect processes"
                ));
            } else if elapsed >= TREND_WINDOW && self.has_sustained_growth(start) {
                description.push_str(" · Possible sustained growth. Sort by Private commit");
            }
        }
        Some(format!(
            "{description} · Up {}h {:02}m",
            uptime / 60,
            uptime % 60,
        ))
    }

    // A trailing median rejects an isolated spike or dip without changing the
    // current and peak readings. Keep its baseline within the same tab count.
    fn median_commit_at(&self, index: usize) -> Option<u64> {
        let first = self.history[index.checked_sub(2)?];
        let middle = self.history[index - 1];
        let last = self.history[index];
        if first.tabs != last.tabs || middle.tabs != last.tabs {
            return None;
        }
        let mut readings = [first.mib, middle.mib, last.mib];
        readings.sort_unstable();
        Some(readings[1])
    }

    // Compare the lower quartile in successive time blocks. A video buffer
    // can raise peaks repeatedly while returning to the same floor. A single
    // unusually low sample should not establish a false baseline either.
    fn rising_floor(&self, window: Duration, blocks: u32, minimum_mib: u64) -> Option<u64> {
        let latest = self.history.back()?;
        let settled = self
            .history
            .iter()
            .rev()
            .take_while(|sample| sample.tabs == latest.tabs)
            .any(|sample| latest.at.duration_since(sample.at) >= window + WARMUP);
        if !settled {
            return None;
        }

        // Reuse a single bounded scratch buffer only when opening Task Manager.
        let mut buffer = [0u64; MAX_SAMPLES];
        let mut readings = self.history.iter().rev().peekable();
        let block = window / blocks;
        let mut recent = 0;
        let mut newer = 0u64;
        let mut largest_step = 0;
        for n in 1..=blocks {
            let mut count = 0;
            while let Some(sample) =
                readings.next_if(|s| latest.at.duration_since(s.at) < block * n)
            {
                buffer[count] = sample.mib;
                count += 1;
            }
            // Require at least half the normal 15-second sampling density.
            if count < (block.as_secs() / 30) as usize {
                return None;
            }
            let floor = *buffer[..count].select_nth_unstable(count / 4).1;
            if n == 1 {
                recent = floor;
            } else {
                let step = newer.checked_sub(floor)?;
                if step < 4 {
                    return None;
                }
                largest_step = largest_step.max(step);
            }
            newer = floor;
        }
        let increase = recent.checked_sub(newer)?;
        // Reject a dominant one-off allocation and a recent return to baseline.
        let current = self.median_commit_at(self.history.len() - 1)?;
        (increase >= minimum_mib
            && increase >= newer.div_ceil(10)
            && largest_step <= increase / 2
            && recent.saturating_sub(current) <= increase / 8)
            .then_some(increase)
    }

    fn has_sustained_growth(&self, baseline_index: usize) -> bool {
        let latest_index = self.history.len() - 1;
        let latest = self.history[latest_index];
        if self.rising_floor(TREND_WINDOW, 5, 64).is_none() {
            return false;
        }
        // Warmup establishes enough earlier samples for every median. Use
        // elapsed minutes so timer jitter can't turn a burst into a warning.
        let Some(latest_mib) = self.median_commit_at(latest_index) else {
            return false;
        };
        let mut samples = (baseline_index..latest_index).rev();
        let mut newer_mib = latest_mib;
        let mut block_end_mib = latest_mib;
        let mut rising = 0;
        for minute in 1..=TREND_WINDOW.as_secs() / 60 {
            let age = Duration::from_secs(minute * 60);
            let Some(older_index) =
                samples.find(|&index| latest.at.duration_since(self.history[index].at) >= age)
            else {
                return false;
            };
            let Some(older_mib) = self.median_commit_at(older_index) else {
                return false;
            };
            if newer_mib > older_mib {
                rising += 1;
            }
            // Require growth in all three five-minute blocks.
            if minute % 5 == 0 {
                if block_end_mib.saturating_sub(older_mib) < 16 {
                    return false;
                }
                block_end_mib = older_mib;
            }
            newer_mib = older_mib;
        }
        // Ignore small relative changes in heavy sessions and tiny absolute
        // changes in light sessions. This heuristic cannot diagnose a leak.
        let increase = latest_mib.saturating_sub(newer_mib);
        rising >= 10 && increase >= 128 && increase >= newer_mib.div_ceil(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_history(count: u64, values: impl Fn(u64) -> (u64, usize)) -> Trend {
        let mut trend = Trend::default();
        for i in 0..count {
            let (mib, tabs) = values(i);
            trend.record_at(trend.started + Duration::from_secs(i * 15), mib, tabs);
        }
        trend
    }

    fn summary(trend: &Trend) -> Option<String> {
        trend.describe_at(trend.history.back()?.at)
    }

    #[test]
    fn retains_only_an_hour_and_bounds_faster_sampling() {
        let mut trend = sample_history(481, |i| (2000 - i, 3));
        assert_eq!(trend.history.len(), MAX_SAMPLES);
        assert_eq!(
            summary(&trend).unwrap(),
            "Private commit 1520 MiB · Peak 2000 MiB · -60 MiB in 15m · 3 tabs · Up 2h 00m"
        );
        let at = trend.history.back().unwrap().at;
        for i in 1..=500 {
            trend.record_at(at + Duration::from_secs(i), 1250, 3);
        }
        assert_eq!(trend.history.len(), MAX_SAMPLES);
    }

    #[test]
    fn keeps_the_peak_when_current_readings_are_stale_or_missing() {
        let mut trend = sample_history(4, |_| (400, 1));
        assert_eq!(
            summary(&trend).unwrap(),
            "Private commit 400 MiB · Peak 400 MiB · Up 0h 00m"
        );
        let at = trend.started + Duration::from_secs(60);
        trend.record_at(at, 440, 1);
        assert!(summary(&trend).unwrap().contains("+40 MiB in 1m · 1 tab"));
        assert!(trend
            .describe_at(at + MAX_GAP)
            .unwrap()
            .starts_with("Private commit 440 MiB"));
        let resumed = at + Duration::from_secs(90);
        assert_eq!(
            trend.describe_at(resumed).unwrap(),
            "Private commit unavailable · Peak 440 MiB · Up 0h 02m"
        );
        trend.record_at(resumed, 300, 1);
        assert_eq!(trend.history.len(), 1);
        assert_eq!(
            summary(&trend).unwrap(),
            "Private commit 300 MiB · Peak 440 MiB · Up 0h 02m"
        );
        let invalid = resumed + Duration::from_secs(15);
        trend.record_at(invalid, 0, 1);
        assert!(trend.history.is_empty());
        assert_eq!(
            trend.describe_at(invalid).unwrap(),
            "Private commit unavailable · Peak 440 MiB · Up 0h 02m"
        );
    }

    #[test]
    fn reports_recent_sustained_growth_after_tabs_settle() {
        let readings = |i| {
            if i < 20 {
                (1600, 5)
            } else {
                (500 + 3 * (i - 20), 2)
            }
        };
        let mut trend = sample_history(99, readings);
        let text = summary(&trend).unwrap();
        assert!(text.contains("+180 MiB in 15m · 2 tabs"));
        assert!(!text.contains("growth"));

        for i in 99..=100 {
            let (mib, tabs) = readings(i);
            trend.record_at(trend.started + Duration::from_secs(i * 15), mib, tabs);
        }
        let text = summary(&trend).unwrap();
        assert!(text.contains("+180 MiB in 15m · 2 tabs"));
        assert!(text.contains("Possible sustained growth. Sort by Private commit"));
    }

    #[test]
    fn keeps_recent_tab_count_context_even_when_counts_return_to_baseline() {
        let trend = sample_history(81, |i| (400 + i * 5, if i == 24 { 4 } else { 2 }));
        let text = summary(&trend).unwrap();
        assert!(text.contains("+300 MiB in 15m · 2–4 tabs"));
        assert!(!text.contains("growth"));
    }

    #[test]
    fn measures_warmup_and_growth_by_elapsed_time() {
        let mut trend = Trend::default();
        assert_eq!(trend.describe_at(trend.started), None);
        let start = trend.started;
        for i in 0..=72 {
            let at = start + Duration::from_secs(i * 17);
            trend.record_at(at, 400 + i * 4, 2);
            // Duplicate and backdated timestamps cannot add earlier baselines or
            // replace the peak with an unrelated reading.
            trend.record_at(at, 4000, 1);
            if i > 0 {
                trend.record_at(at - Duration::from_secs(1), 4000, 1);
            }
            if i == 70 {
                let text = summary(&trend).unwrap();
                assert!(text.contains("+212 MiB in 15m"));
                assert!(!text.contains("growth"));
            }
        }
        let text = summary(&trend).unwrap();
        assert!(text.contains("Peak 688 MiB"));
        assert!(text.contains("Possible sustained growth"));
        assert_eq!(trend.describe_at(start), None);
    }

    #[test]
    fn ignores_step_changes_and_minor_increases_after_warmup() {
        for trend in [
            sample_history(81, |i| (if i < 50 { 400 } else { 1300 }, 2)),
            sample_history(81, |i| (400 + i, 2)),
            sample_history(81, |i| (4000 + i * 4, 2)),
            sample_history(81, |i| (400 + i / 20 * 100, 2)),
        ] {
            assert!(!summary(&trend).unwrap().contains("growth"));
        }
    }

    #[test]
    fn isolated_endpoint_outliers_do_not_trigger_a_warning() {
        for (outlier_index, outlier_mib, increase) in [(20, 100, 122), (80, 1600, 120)] {
            let trend = sample_history(81, |i| {
                let mib = if i == outlier_index {
                    outlier_mib
                } else {
                    400 + i * 2
                };
                (mib, 2)
            });
            let text = summary(&trend).unwrap();
            assert!(text.contains(&format!("+{increase} MiB in 15m")));
            assert!(!text.contains("growth"));
            if outlier_index == 80 {
                assert!(text.starts_with("Private commit 1600 MiB · Peak 1600 MiB"));
            }
        }
    }

    #[test]
    fn identifies_slow_retention_after_forty_minutes_plus_warmup() {
        let values = |i| (400 + i, 2);
        let warming = sample_history(180, values);
        assert!(!summary(&warming).unwrap().contains("Possible"));
        let trend = sample_history(181, values);
        let text = summary(&trend).unwrap();
        assert!(text.contains("+60 MiB in 15m"));
        assert!(text.contains("Possible leak. Commit floor +140 MiB across 40m"));
    }

    #[test]
    fn ignores_reclaimed_buffers_dominant_steps_and_workload_changes() {
        for trend in [
            // A large single allocation amid small steady increases satisfies
            // the original minute-by-minute and five-minute checks.
            sample_history(81, |i| (400 + i + if i >= 50 { 500 } else { 0 }, 2)),
            sample_history(181, |i| (400 + (i % 20) * 16, 2)),
            sample_history(181, |i| (400 + i + if i >= 90 { 500 } else { 0 }, 2)),
            sample_history(181, |i| (if i >= 179 { 400 } else { 400 + i }, 2)),
            sample_history(181, |i| (400 + i, if i == 16 { 3 } else { 2 })),
            sample_history(181, |i| (4000 + i, 2)),
        ] {
            assert!(!summary(&trend).unwrap().contains("Possible"));
        }
    }

    #[test]
    fn baseline_spikes_and_block_dips_do_not_hide_sustained_growth() {
        let trend = sample_history(81, |i| {
            let mib = match i {
                20 => 2000,
                40 => 100,
                _ => 500 + i * 3,
            };
            (mib, 2)
        });
        let text = summary(&trend).unwrap();
        assert!(text.starts_with("Private commit 740 MiB · Peak 2000 MiB"));
        assert!(text.contains("+180 MiB in 15m · 2 tabs"));
        assert!(text.contains("Possible sustained growth. Sort by Private commit"));
    }
}
