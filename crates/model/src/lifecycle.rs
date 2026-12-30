//! Automatic lifecycle recommendations. The engine owns actual state transitions:
//! an asynchronous suspension can fail, or the user can select the tab mid-request.

use crate::{Settings, Tab};
use std::time::Duration;
use url::Url;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Foreground,
    ActiveBackground,
    Background,
    Idle,
    LowMemory,
    Suspended,
    Discarded,
    Restoring,
}

/// A fresh assessment of the current document, including its frames and any
/// transfers. Incomplete, stale and failed probes must be passed as `None`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Risk {
    /// No playback (including muted media, streams or PiP), calls, capture,
    /// uploads, downloads, active editors or unsaved work.
    Clear,
    Protected,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum Pressure {
    #[default]
    Normal,
    Elevated,
    Critical,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemMemory {
    pub physical_used_percent: u32,
    pub commit_used_percent: u32,
    pub physical_total_bytes: u64,
    pub physical_available_bytes: u64,
}

impl SystemMemory {
    fn reaches(self, percent: u32, reserve_mib: u64, divisor: u64) -> bool {
        // Scale the absolute reserve down on low-memory systems.
        let low_headroom = self.physical_total_bytes > 0
            && self.physical_available_bytes
                <= (reserve_mib * 1024 * 1024).min(self.physical_total_bytes / divisor);
        low_headroom
            || (percent..=100).contains(&self.physical_used_percent)
            || (percent..=100).contains(&self.commit_used_percent)
    }
}

impl Pressure {
    /// Maximum automatic controller releases per maintenance sweep. A critical
    /// sample allows a small burst, with pressure rechecked before each close.
    /// The host may reassess at most one already-suspended page in that burst.
    pub fn discard_limit(self) -> usize {
        match self {
            Self::Normal => 0,
            Self::Elevated => 1,
            Self::Critical => 3,
        }
    }

    /// Browser memory is the total across unique processes, in the same units
    /// as the configured target. A zero target disables only that signal.
    pub fn from_usage(settings: &Settings, browser_mb: u64, system: SystemMemory) -> Self {
        Self::Normal.with_recovery_margin(settings, browser_mb, system)
    }

    /// Give cache budgets and low-memory hints room to recover without toggling
    /// at a boundary. Use a fresh `from_usage` result to authorize unloading.
    pub fn with_recovery_margin(
        self,
        settings: &Settings,
        browser_mb: u64,
        system: SystemMemory,
    ) -> Self {
        let target = u64::from(settings.memory_mb);
        let browser_reaches = |threshold| target != 0 && browser_mb >= threshold;
        let critical = target + target.div_ceil(4);
        if system.reaches(95, 512, 8)
            || browser_reaches(critical)
            || (self == Self::Critical
                && (system.reaches(92, 768, 6) || browser_reaches(critical - target / 10)))
        {
            Self::Critical
        } else if system.reaches(85, 1024, 4)
            || browser_reaches(target)
            || (self >= Self::Elevated
                && (system.reaches(81, 1536, 3) || browser_reaches(target - target / 10)))
        {
            Self::Elevated
        } else {
            Self::Normal
        }
    }
}

/// Match a hostname and its subdomains at label boundaries, ignoring ports.
/// URL parsing also canonicalizes IP literals, case and internationalized names.
/// A malformed page or exclusion cannot establish that reclamation is safe.
pub fn excluded(url: &str, sites: &[String]) -> bool {
    excluded_for_sleep(url, sites, true)
}

/// Only an explicit request to sleep this individual tab may override
/// automatic chat protection. Site exclusions apply even to that request.
pub fn excluded_for_sleep(url: &str, sites: &[String], interactive: bool) -> bool {
    let Ok(page) = Url::parse(url) else {
        return true;
    };
    if !matches!(page.scheme(), "http" | "https") || (!interactive && crate::chat::dedicated(&page))
    {
        return true;
    }
    let Some(host) = page.host_str() else {
        return true;
    };
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return true;
    }
    sites.iter().any(|site| {
        let site = site.trim();
        if site.is_empty() {
            return false;
        }
        let parsed = if site.contains("://") {
            Url::parse(site)
        } else {
            Url::parse(&format!("https://{site}"))
        };
        let Ok(rule) = parsed else {
            return true;
        };
        let Some(domain) = rule.host_str() else {
            return true;
        };
        let domain = domain
            .strip_prefix("*.")
            .unwrap_or(domain)
            .trim_matches('.');
        domain.is_empty()
            || domain.contains('*')
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
    })
}

/// Earliest time a successful automatic probe can change the engine's
/// memory target. A disabled timer needs no automatic page observations.
pub fn low_memory_after(settings: &Settings, pressure: Pressure) -> Option<Duration> {
    if settings.sleep_minutes == 0 {
        return None;
    }
    let timeout = Duration::from_secs(u64::from(settings.sleep_minutes) * 60);
    let mode = settings.mode.trim();
    let low_at = if mode.eq_ignore_ascii_case("Performance") {
        timeout * 3 / 4
    } else if mode.eq_ignore_ascii_case("Maximum Memory Savings")
        || mode.eq_ignore_ascii_case("Maximum")
    {
        timeout / 4
    } else {
        timeout / 2
    };
    // A faster hint still requires the full activity and document guard.
    // It never advances the configured suspension or discard deadline.
    let low_at = if settings.lean_streaming {
        low_at.min(Duration::from_secs(15))
    } else {
        low_at
    };
    Some(match pressure {
        Pressure::Normal => low_at,
        Pressure::Elevated => low_at.min(Duration::from_secs(60)),
        Pressure::Critical => low_at.min(Duration::from_secs(15)),
    })
}

/// Pass `None` for every visible tab, including split panes. Measure hidden
/// time with a monotonic clock, resetting on navigation, activity or wake.
/// Recheck visibility and document identity when applying a delayed result.
pub fn decide(
    tab: &Tab,
    settings: &Settings,
    hidden_for: Option<Duration>,
    risk: Option<Risk>,
    pressure: Pressure,
) -> State {
    let Some(age) = hidden_for else {
        return if tab.sleeping {
            State::Restoring
        } else {
            State::Foreground
        };
    };
    if tab.sleeping {
        // A sleeping renderer cannot provide a fresh probe. Never escalate
        // to discard based on the assessment made before it went to sleep.
        return State::Suspended;
    }
    if tab.keep_awake
        || tab.pinned
        || tab.audio
        || tab.loading
        || tab.failed
        || risk != Some(Risk::Clear)
        || settings.compatibility_mode(&tab.url)
        || excluded_for_sleep(&tab.url, &settings.exclusions, false)
    {
        return State::ActiveBackground;
    }
    let Some(low_at) = low_memory_after(settings, pressure) else {
        return State::Background;
    };

    // Pressure can bring forward engine memory reduction. The user's
    // configured inactivity period remains a minimum before suspension or
    // discard. Only severe pressure warrants losing the live document.
    let timeout = Duration::from_secs(u64::from(settings.sleep_minutes) * 60);
    if age >= timeout {
        return if pressure == Pressure::Critical {
            State::Discarded
        } else {
            State::Suspended
        };
    }
    if age >= low_at {
        State::LowMemory
    } else if age >= low_at / 2 {
        State::Idle
    } else {
        State::Background
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Tab {
        Tab {
            url: "https://mail.example.org/draft".into(),
            ..Tab::default()
        }
    }

    fn at(settings: &Settings, seconds: u64, pressure: Pressure) -> State {
        decide(
            &page(),
            settings,
            Some(Duration::from_secs(seconds)),
            Some(Risk::Clear),
            pressure,
        )
    }

    #[test]
    fn visible_and_sleeping_tabs_are_never_discarded() {
        let settings = Settings::default();
        let mut tab = page();
        assert_eq!(
            decide(&tab, &settings, None, Some(Risk::Clear), Pressure::Critical),
            State::Foreground
        );
        tab.sleeping = true;
        assert_eq!(
            decide(&tab, &settings, None, None, Pressure::Critical),
            State::Restoring
        );
        assert_eq!(
            decide(
                &tab,
                &settings,
                Some(Duration::MAX),
                None,
                Pressure::Critical
            ),
            State::Suspended
        );
    }

    #[test]
    fn inactivity_timer_is_a_lower_bound_even_at_critical_pressure() {
        let settings = Settings {
            sleep_minutes: 4,
            ..Settings::default()
        };
        for (seconds, expected) in [
            (0, State::Background),
            (59, State::Background),
            (60, State::Idle),
            (119, State::Idle),
            (120, State::LowMemory),
            (239, State::LowMemory),
            (240, State::Suspended),
        ] {
            assert_eq!(at(&settings, seconds, Pressure::Normal), expected);
        }
        assert_eq!(at(&settings, 60, Pressure::Elevated), State::LowMemory);
        assert_eq!(at(&settings, 15, Pressure::Critical), State::LowMemory);
        assert_eq!(at(&settings, 239, Pressure::Critical), State::LowMemory);
        assert_eq!(at(&settings, 240, Pressure::Elevated), State::Suspended);
        assert_eq!(at(&settings, 240, Pressure::Critical), State::Discarded);
    }

    #[test]
    fn modes_change_the_onset_of_engine_memory_reduction() {
        for (mode, seconds) in [
            ("Performance", 180),
            ("Balanced", 120),
            ("Maximum Memory Savings", 60),
        ] {
            let settings = Settings {
                mode: mode.into(),
                sleep_minutes: 4,
                ..Settings::default()
            };
            assert_eq!(
                low_memory_after(&settings, Pressure::Normal),
                Some(Duration::from_secs(seconds))
            );
            assert_eq!(at(&settings, seconds - 1, Pressure::Normal), State::Idle);
            assert_eq!(at(&settings, seconds, Pressure::Normal), State::LowMemory);
            assert_eq!(at(&settings, 240, Pressure::Normal), State::Suspended);
        }
    }

    #[test]
    fn disabled_timer_and_large_durations() {
        let mut settings = Settings {
            sleep_minutes: 0,
            ..Settings::default()
        };
        assert_eq!(low_memory_after(&settings, Pressure::Critical), None);
        assert_eq!(
            at(&settings, u64::MAX, Pressure::Critical),
            State::Background
        );
        settings.sleep_minutes = u32::MAX;
        settings.mode = "Performance".into();
        assert_eq!(
            at(&settings, u64::from(u32::MAX), Pressure::Normal),
            State::Background
        );
    }

    #[test]
    fn unknown_or_protected_activity_is_a_veto_even_when_muted() {
        let mut tab = page();
        tab.muted = true;
        let settings = Settings::default();
        for risk in [None, Some(Risk::Protected)] {
            for pressure in [Pressure::Normal, Pressure::Elevated, Pressure::Critical] {
                assert_eq!(
                    decide(&tab, &settings, Some(Duration::MAX), risk, pressure),
                    State::ActiveBackground
                );
            }
        }
    }

    #[test]
    fn local_protections_override_a_clear_probe() {
        let settings = Settings {
            exclusions: vec!["example.net".into()],
            compatibility_sites: ["https://compat.example.org".into()].into(),
            ..Settings::default()
        };
        for tab in [
            Tab {
                pinned: true,
                ..page()
            },
            Tab {
                keep_awake: true,
                ..page()
            },
            Tab {
                loading: true,
                ..page()
            },
            Tab {
                audio: true,
                muted: true,
                ..page()
            },
            Tab {
                failed: true,
                ..page()
            },
            Tab {
                url: "https://cdn.example.net".into(),
                ..page()
            },
            Tab {
                url: "https://compat.example.org/document".into(),
                ..page()
            },
            Tab {
                url: "file:///C:/editor.html".into(),
                ..page()
            },
            Tab::default(),
        ] {
            assert_eq!(
                decide(
                    &tab,
                    &settings,
                    Some(Duration::MAX),
                    Some(Risk::Clear),
                    Pressure::Critical
                ),
                State::ActiveBackground
            );
        }
    }

    #[test]
    fn exclusions_match_canonical_hosts_at_label_boundaries() {
        let rules = [
            "*.EXAMPLE.org.",
            "https://example.net:8000/site",
            "bücher.de",
            "[::1]",
        ]
        .map(String::from);
        for url in [
            "https://example.org",
            "https://MAIL.example.org.:8443/",
            "http://example.net/",
            "https://xn--bcher-kva.de",
            "http://[::1]:8000/",
        ] {
            assert!(excluded(url, &rules), "{url}");
        }
        for url in [
            "https://example.org.evil.test",
            "https://notexample.org",
            "https://example.org@other.test/?next=example.org",
        ] {
            assert!(!excluded(url, &rules), "{url}");
        }
        assert!(excluded("https://example.com", &["bad rule".into()]));
    }

    #[test]
    fn pressure_uses_the_stronger_signal_without_overflow() {
        let mut settings = Settings {
            memory_mb: 201,
            ..Settings::default()
        };
        for (mb, percent, expected) in [
            (200, 84, Pressure::Normal),
            (201, 0, Pressure::Elevated),
            (251, 0, Pressure::Elevated),
            (252, 0, Pressure::Critical),
            (0, 85, Pressure::Elevated),
            (201, 95, Pressure::Critical),
            (u64::MAX, 0, Pressure::Critical),
            (0, 101, Pressure::Normal),
        ] {
            let system = SystemMemory {
                physical_used_percent: percent,
                ..SystemMemory::default()
            };
            assert_eq!(Pressure::from_usage(&settings, mb, system), expected);
        }
        settings.memory_mb = 0;
        assert_eq!(
            Pressure::from_usage(&settings, u64::MAX, SystemMemory::default()),
            Pressure::Normal
        );
        let committed = SystemMemory {
            commit_used_percent: 100,
            ..SystemMemory::default()
        };
        assert_eq!(
            Pressure::from_usage(&settings, 0, committed),
            Pressure::Critical
        );
    }

    #[test]
    fn physical_headroom_detects_pressure_before_small_systems_cross_percent_thresholds() {
        let settings = Settings {
            memory_mb: 0,
            ..Settings::default()
        };
        let memory = |available_mib: u64| SystemMemory {
            physical_used_percent: ((4096 - available_mib) * 100 / 4096) as u32,
            physical_total_bytes: 4096 * 1024 * 1024,
            physical_available_bytes: available_mib * 1024 * 1024,
            ..SystemMemory::default()
        };
        for (available_mib, expected) in [
            (1025, Pressure::Normal),
            (1024, Pressure::Elevated),
            (513, Pressure::Elevated),
            (512, Pressure::Critical),
        ] {
            assert_eq!(
                Pressure::from_usage(&settings, 0, memory(available_mib)),
                expected
            );
        }
        assert_eq!(
            Pressure::Critical.with_recovery_margin(&settings, 0, memory(640)),
            Pressure::Critical
        );
        assert_eq!(
            Pressure::Critical.with_recovery_margin(&settings, 0, memory(900)),
            Pressure::Elevated
        );
        assert_eq!(
            Pressure::Elevated.with_recovery_margin(&settings, 0, memory(1600)),
            Pressure::Normal
        );
    }

    #[test]
    fn browser_recovery_margin_retains_only_reversible_pressure_policy() {
        let settings = Settings {
            memory_mb: 1000,
            ..Settings::default()
        };
        let system = SystemMemory::default();
        let mut stable = Pressure::Critical;
        for (browser_mib, fresh, expected) in [
            (1150, Pressure::Elevated, Pressure::Critical),
            (1149, Pressure::Elevated, Pressure::Elevated),
            (900, Pressure::Normal, Pressure::Elevated),
            (899, Pressure::Normal, Pressure::Normal),
        ] {
            stable = stable.with_recovery_margin(&settings, browser_mib, system);
            assert_eq!(stable, expected);
            assert_eq!(Pressure::from_usage(&settings, browser_mib, system), fresh);
        }
    }
}
