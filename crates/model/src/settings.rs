use serde::{Deserialize, Serialize};

use crate::{navigation, Settings};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SiteEngine {
    #[default]
    Auto,
    WebView2,
    Servo,
    ForceServo,
}

/// Return the canonical host of an absolute HTTPS URL eligible for a preference.
/// Engine launch eligibility is checked separately.
pub fn site_engine_host(raw: &str) -> Option<String> {
    let url = navigation::web_url(raw)?;
    if url.scheme() != "https" {
        return None;
    }
    url.host_str().map(str::to_owned)
}

impl Settings {
    pub fn site_engine(&self, url: &str) -> SiteEngine {
        if self.site_engines.is_empty() {
            return SiteEngine::Auto;
        }
        site_engine_host(url)
            .and_then(|host| self.site_engines.get(&host).copied())
            .unwrap_or_default()
    }

    /// Save an override or remove it for Auto. Returns whether the setting changed.
    pub fn set_site_engine(&mut self, url: &str, engine: SiteEngine) -> bool {
        let Some(host) = site_engine_host(url) else {
            return false;
        };
        if engine == SiteEngine::Auto {
            return self.site_engines.remove(&host).is_some();
        }
        if self.site_engines.get(&host) == Some(&engine) {
            return false;
        }
        self.site_engines.insert(host, engine);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_preference_matches_only_the_exact_https_host() {
        let mut settings = Settings::default();
        assert!(settings.set_site_engine("HTTPS://Bücher.org:443/a?b=c#d", SiteEngine::ForceServo));
        assert_eq!(
            settings.site_engine("https://xn--bcher-kva.org:8443/another-path"),
            SiteEngine::ForceServo
        );
        for url in [
            "https://www.xn--bcher-kva.org/",
            "https://xn--bcher-kva.org.other.org/",
            "https://xn--bcher-kva.org./",
            "https://other.org/xn--bcher-kva.org/",
            "http://xn--bcher-kva.org/",
        ] {
            assert_eq!(settings.site_engine(url), SiteEngine::Auto, "{url}");
        }
    }

    #[test]
    fn engine_preference_rejects_ambiguous_or_credentialed_urls() {
        let mut settings = Settings::default();
        assert!(settings.set_site_engine("https://example.com/", SiteEngine::ForceServo));
        for url in [
            "",
            "example.com",
            "astra://settings",
            "file:///example.com",
            "https:///example.com",
            "https://example.\ncom/",
            "https://user:password@example.com/",
            "https://example.com:/",
            "https://example.com\\@other.com/",
        ] {
            assert!(
                !settings.set_site_engine(url, SiteEngine::WebView2),
                "{url}"
            );
            assert_eq!(settings.site_engine(url), SiteEngine::Auto, "{url}");
        }
        assert_eq!(
            settings.site_engine("https://example.com/"),
            SiteEngine::ForceServo
        );
    }

    #[test]
    fn engine_preference_round_trips_and_auto_clears_it() {
        let mut settings: Settings = serde_json::from_str(r#"{"lean_streaming":true}"#).unwrap();
        let url = "https://example.com/path";
        assert_eq!(settings.site_engine(url), SiteEngine::Auto);
        assert!(!settings.set_site_engine(url, SiteEngine::Auto));
        assert!(settings.set_site_engine(url, SiteEngine::WebView2));
        assert!(settings.set_site_engine(url, SiteEngine::Servo));
        assert!(!settings.set_site_engine(url, SiteEngine::Servo));
        let saved = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            saved["site_engines"],
            serde_json::json!({"example.com": "servo"})
        );
        let mut restored: Settings = serde_json::from_value(saved).unwrap();
        assert_eq!(restored, settings);
        assert!(restored.set_site_engine(url, SiteEngine::Auto));
        assert_eq!(restored.site_engine(url), SiteEngine::Auto);
        assert!(serde_json::to_value(&restored)
            .unwrap()
            .get("site_engines")
            .is_none());
    }
}
