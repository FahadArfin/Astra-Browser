//! Point-in-time private resident memory for the browser's managed processes.
use super::process_listing;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use windows_sys::Win32::{
    Foundation::FILETIME, System::SystemInformation::GetSystemTimePreciseAsFileTime,
};

const BYTES_PER_MIB: f64 = 1_048_576.0;

pub(crate) struct ResidentRam {
    bytes: u64,
    sampled: usize,
    listed: usize,
    enumeration_complete: bool,
}

impl ResidentRam {
    fn complete(&self) -> bool {
        self.enumeration_complete && self.sampled != 0 && self.sampled == self.listed
    }

    fn describe(&self) -> String {
        let value = match (self.sampled, self.complete()) {
            (0, _) => "Unavailable".into(),
            (_, true) => format!("{:.1} MiB", self.bytes as f64 / BYTES_PER_MIB),
            (_, false) => format!("{:.1} MiB partial", self.bytes as f64 / BYTES_PER_MIB),
        };
        format!(
            "{value} ({}/{} listed processes)",
            self.sampled, self.listed
        )
    }

    pub(crate) fn compare(&self, after: &Self) -> String {
        let change = if self.complete() && after.complete() {
            let delta = (i128::from(after.bytes) - i128::from(self.bytes)) as f64 / BYTES_PER_MIB;
            if delta.abs() < 0.05 {
                "Less than 0.1 MiB".into()
            } else {
                format!("{delta:+.1} MiB")
            }
        } else {
            "Unavailable due to incomplete process coverage".into()
        };
        format!(
            "Private resident RAM before    {}\nPrivate resident RAM after    {}\nObserved RAM change    {change}\n    Measures Astra, its WebView2 environment and managed media processes. Other browser activity and process changes can affect the result.",
            self.describe(), after.describe()
        )
    }
}

pub(crate) fn sample(env: Option<&ICoreWebView2Environment>) -> ResidentRam {
    let mut now = FILETIME::default();
    unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
    let cutoff = (u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime);
    let (listed, enumeration_complete) = process_listing(env);
    let mut sample = ResidentRam {
        bytes: 0,
        sampled: 0,
        listed: listed.len(),
        enumeration_complete,
    };
    for (pid, listing) in listed {
        let Some(process) = listing.open(pid) else {
            continue;
        };
        // A PID created during or after enumeration can belong to a different process.
        if process.times().is_none_or(|times| times.start > cutoff) {
            continue;
        }
        if let Some(counters) = process
            .counters()
            .filter(|counters| counters.PrivateWorkingSetSize != usize::MAX)
        {
            sample.bytes = sample
                .bytes
                .saturating_add(counters.PrivateWorkingSetSize as u64);
            sample.sampled += 1;
        }
    }
    sample
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclaim_change_requires_complete_samples_and_preserves_direction() {
        let before = ResidentRam {
            bytes: 4 * 1024 * 1024,
            sampled: 2,
            listed: 2,
            enumeration_complete: true,
        };
        let mut after = ResidentRam {
            bytes: 1024 * 1024,
            sampled: 1,
            listed: 1,
            enumeration_complete: true,
        };
        assert!(before
            .compare(&after)
            .contains("Observed RAM change    -3.0 MiB"));
        assert!(after
            .compare(&before)
            .contains("Observed RAM change    +3.0 MiB"));
        assert!(before.compare(&before).contains("Less than 0.1 MiB"));

        after.listed = 2;
        let partial = before.compare(&after);
        assert!(partial.contains("1.0 MiB partial (1/2 listed processes)"));
        assert!(partial.contains("Unavailable due to incomplete process coverage"));
        after.listed = 1;
        after.enumeration_complete = false;
        assert!(before
            .compare(&after)
            .contains("Unavailable due to incomplete process coverage"));
    }
}
