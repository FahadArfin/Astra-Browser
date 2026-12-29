use model::{navigation, State};
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    Google,
    YouTube,
}

impl Site {
    pub fn detect(text: &str) -> Option<Self> {
        let lower = text.trim().to_ascii_lowercase();
        let domain = lower
            .strip_prefix("https://")
            .or_else(|| lower.strip_prefix("http://"))
            .unwrap_or(&lower);
        let domain = domain.strip_prefix("www.").unwrap_or(domain);
        match domain.strip_suffix('/').unwrap_or(domain) {
            "google.com" => Some(Self::Google),
            "youtube.com" => Some(Self::YouTube),
            _ => None,
        }
    }

    pub fn domain(self) -> &'static str {
        match self {
            Self::Google => "google.com",
            Self::YouTube => "youtube.com",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::YouTube => "YouTube",
        }
    }

    pub fn query(self, text: &str) -> Option<String> {
        let query = text.trim();
        if query.is_empty() || query.contains(char::is_control) {
            return None;
        }
        let (base, key) = match self {
            Self::Google => ("https://www.google.com/search", "q"),
            Self::YouTube => ("https://www.youtube.com/results", "search_query"),
        };
        let mut url = Url::parse(base).ok()?;
        url.query_pairs_mut().append_pair(key, query);
        Some(url.into())
    }
}

// Only complete known sites. Never insert a URL from a previous visit.
pub fn suffix(input: &str) -> Option<&'static str> {
    if input.len() < 3 || !input.is_ascii() {
        return None;
    }
    let raw = input.to_ascii_lowercase();
    let prefix = raw.strip_prefix("www.").unwrap_or(&raw);
    if prefix.len() < 3 {
        return None;
    }
    [Site::Google, Site::YouTube].into_iter().find_map(|s| {
        s.domain()
            .strip_prefix(prefix)
            .filter(|rest| !rest.is_empty())
    })
}

pub fn rows(text: &str, state: &State, site: Option<Site>) -> Vec<(String, String)> {
    let text = text.trim();
    if let Some(site) = site {
        return site
            .query(text)
            .map(|url| {
                (
                    format!(
                        "Search {} · {}",
                        site.name(),
                        text.chars().take(160).collect::<String>()
                    ),
                    url,
                )
            })
            .into_iter()
            .collect();
    }
    let Some((mut title, url)) = navigation::typed_destination(text, &state.settings) else {
        return vec![];
    };
    if let Some(site) = Site::detect(text) {
        title = format!("Tab to search {} · {text}", site.name());
    }
    let mut rows = vec![(title, url)];
    let lower = text.to_ascii_lowercase();
    let prefix = lower.strip_prefix("www.").unwrap_or(&lower);
    if prefix.is_empty() || prefix.contains(['/', ':', '?', '#', '@', ' ']) {
        return rows;
    }
    for &(name, link) in ui::home::LINKS.iter().chain(ui::home::EXTRA) {
        let address = link.trim_start_matches("https://");
        let host = address
            .trim_start_matches("www.")
            .split('/')
            .next()
            .unwrap_or("");
        if host != prefix
            && (host.starts_with(prefix) || name.to_ascii_lowercase().starts_with(prefix))
        {
            if let Ok(url) = navigation::resolve_for_settings(link, &state.settings) {
                rows.push((format!("Go to · {host}"), url));
            }
        }
        if rows.len() == 6 {
            break;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_only() {
        assert_eq!(Site::detect("HTTPS://WWW.Google.com/"), Some(Site::Google));
        assert_eq!(Site::detect("youtube.com"), Some(Site::YouTube));
        for s in [
            "google.com.fake",
            "accounts.google.com",
            "youtube.com/watch",
            "google.com?x",
            "google.com@host",
        ] {
            assert_eq!(Site::detect(s), None);
        }
        assert_eq!(suffix("Goo"), Some("gle.com"));
        assert_eq!(suffix("www.yout"), Some("ube.com"));
        assert_eq!(suffix("google.com"), None);
    }
    #[test]
    fn scoped_queries_are_data() {
        for (site, key) in [(Site::Google, "q"), (Site::YouTube, "search_query")] {
            assert_eq!(site.query(" "), None);
            let input = "a+b & café#1";
            let url = Url::parse(&site.query(input).unwrap()).unwrap();
            assert_eq!(
                url.query_pairs().collect::<Vec<_>>(),
                vec![(key.into(), input.into())]
            );
            assert_eq!(
                rows(input, &State::default(), Some(site))[0].1,
                url.as_str()
            );
        }
    }
    #[test]
    fn domain_beats_history() {
        let mut state = State::default();
        state.history.push(model::Link {
            title: "Sign in".into(),
            url: "https://accounts.google.com/".into(),
            ..Default::default()
        });
        let list = rows("google.com", &state, None);
        assert_eq!(
            list,
            vec![(
                "Tab to search Google · google.com".into(),
                "https://google.com/".into()
            )]
        );
        assert!(rows("you", &state, None)
            .iter()
            .any(|r| r.1 == "https://www.youtube.com/"));
    }
}
