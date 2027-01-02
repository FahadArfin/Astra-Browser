//! Canonical routes for the locally served, single-iframe player.
//! Never copy arbitrary external query strings into the document.

pub const HOST: &str = "io.github.fahadarfin.astrabrowser";
pub const ROOT: &str = "https://io.github.fahadarfin.astrabrowser/";

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    YouTube(String),
    Twitch(String),
    Vod(String),
}

fn youtube(id: &str) -> Option<Target> {
    (id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| Target::YouTube(id.to_owned()))
}

fn vod(id: &str) -> Option<Target> {
    ((1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| Target::Vod(id.to_owned()))
}

fn channel(value: &str) -> Option<Target> {
    if !(1..=25).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let name = value.to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "directory"
            | "downloads"
            | "settings"
            | "subscriptions"
            | "wallet"
            | "search"
            | "videos"
            | "inventory"
            | "following"
            | "login"
            | "signup"
            | "turbo"
            | "drops"
            | "friends"
            | "messages"
            | "payments"
            | "jobs"
            | "store"
            | "broadcast"
            | "dashboard"
            | "team"
            | "moderator"
            | "p"
            | "browse"
    ) {
        return None;
    }
    Some(Target::Twitch(name))
}

enum Site {
    YouTube,
    YouTubeShortLink,
    YouTubeEmbed,
    Twitch,
}

fn site(url: &url::Url) -> Option<Site> {
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    Some(match url.host_str()? {
        "www.youtube.com" | "m.youtube.com" | "youtube.com" => Site::YouTube,
        "youtu.be" | "www.youtu.be" => Site::YouTubeShortLink,
        "www.youtube-nocookie.com" => Site::YouTubeEmbed,
        "www.twitch.tv" | "twitch.tv" | "m.twitch.tv" => Site::Twitch,
        _ => return None,
    })
}

pub fn supports_site(address: &str) -> bool {
    crate::navigation::web_url(address).is_some_and(|url| {
        site(&url).is_some()
            || (url.scheme() == "https"
                && url.port().is_none()
                && matches!(url.host_str(), Some("kick.com" | "www.kick.com")))
    })
}

pub fn from_site(address: &str) -> Option<Target> {
    if address.len() > 8192 || address.contains('\\') {
        return None;
    }
    let url = crate::navigation::web_url(address)?;
    let path = url.path().strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    match site(&url)? {
        Site::YouTube if path == "watch" => {
            let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
            let (_, id) = ids.next()?;
            if ids.next().is_some() {
                return None;
            }
            youtube(&id)
        }
        Site::YouTube => youtube(
            path.strip_prefix("embed/")
                .or_else(|| path.strip_prefix("live/"))
                .or_else(|| path.strip_prefix("shorts/"))?,
        ),
        Site::YouTubeShortLink => youtube(path),
        Site::YouTubeEmbed => youtube(path.strip_prefix("embed/")?),
        Site::Twitch => match path.strip_prefix("videos/") {
            Some(id) => vod(id),
            None => channel(path),
        },
    }
}

/// Canonical public link suitable for a focused player. Ignore known sharing
/// parameters only. Timestamps, playlists and other options need a full page.
pub fn focused_website(raw: &str) -> Option<String> {
    if raw.len() > 8192 || raw.contains('\\') {
        return None;
    }
    let url = crate::navigation::storable_url(raw)?;
    if url.fragment().is_some() {
        return None;
    }
    let target = from_site(url.as_str())?;
    let watch =
        matches!(target, Target::YouTube(_)) && url.path().trim_end_matches('/') == "/watch";
    for (key, value) in url.query_pairs() {
        // YouTube may append this automatically during initial page load.
        if watch && key == "themeRefresh" && value == "1" {
            continue;
        }
        if !(watch && key == "v")
            && !matches!(
                key.as_ref(),
                "si" | "feature" | "utm_source" | "utm_medium" | "utm_campaign" | "utm_content"
            )
        {
            return None;
        }
    }
    Some(target.website())
}

/// Accept unambiguous address-bar spellings for the same focused media routes.
pub fn focused_address(input: &str) -> Option<String> {
    let input = input.trim();
    if input.len() > 8192 || input.contains('\\') {
        return None;
    }
    let url = crate::navigation::explicit_address(input)?;
    focused_website(url.as_str())
}

pub fn local(url: &str) -> Option<Target> {
    let (kind, id) = url.strip_prefix(ROOT)?.split_once('/')?;
    match kind {
        "youtube" => youtube(id),
        "twitch" if !id.bytes().any(|b| b.is_ascii_uppercase()) => channel(id),
        "vod" => vod(id),
        _ => None,
    }
}

impl Target {
    pub fn address(&self) -> String {
        match self {
            Self::YouTube(id) => format!("{ROOT}youtube/{id}"),
            Self::Twitch(id) => format!("{ROOT}twitch/{id}"),
            Self::Vod(id) => format!("{ROOT}vod/{id}"),
        }
    }
    pub fn website(&self) -> String {
        match self {
            Self::YouTube(id) => format!("https://www.youtube.com/watch?v={id}"),
            Self::Twitch(id) => format!("https://www.twitch.tv/{id}"),
            Self::Vod(id) => format!("https://www.twitch.tv/videos/{id}"),
        }
    }
    pub fn embed(&self) -> String {
        match self {
            Self::YouTube(id) => {
                format!("https://www.youtube.com/embed/{id}?playsinline=1&autoplay=1")
            }
            Self::Twitch(id) => {
                format!("https://player.twitch.tv/?autoplay=true&channel={id}&parent={HOST}")
            }
            Self::Vod(id) => {
                format!("https://player.twitch.tv/?autoplay=true&parent={HOST}&video=v{id}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focused_links_drop_attribution_and_keep_semantic_options_out() {
        assert_eq!(
            focused_website("https://youtu.be/8aGhZQkoFbQ?si=shared").as_deref(),
            Some("https://www.youtube.com/watch?v=8aGhZQkoFbQ"),
        );
        assert_eq!(
            focused_website("https://twitch.tv/Example?utm_source=chat").as_deref(),
            Some("https://www.twitch.tv/example"),
        );
        for invalid in [
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&v=8aGhZQkoFbQ",
            "https://youtu.be/8aGhZQkoFbQ?start=22",
            "https://youtu.be/8aGhZQkoFbQ?list=12",
            "https://twitch.tv/example#t=3m",
            "https://twitch.tv/example?access_token=ignored",
            "https://twitch.tv/watch?v=8aGhZQkoFbQ",
            "https://twitch.tv/example?next=https://example.com",
            "https://twitch.tv.example.com/example",
            "https://name@twitch.tv/example",
            "https://twitch.tv:444/example",
            "https://twitch.tv/example\\",
            "https://twitch.tv/example\n",
            "http://twitch.tv/example",
        ] {
            assert_eq!(focused_website(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn focused_address_resolves_only_supported_media_links() {
        for (input, expected) in [
            (
                "  twitch.tv/Example?utm_source=chat  ",
                "https://www.twitch.tv/example",
            ),
            (
                "//m.twitch.tv/videos/123",
                "https://www.twitch.tv/videos/123",
            ),
            (
                "youtu.be/8aGhZQkoFbQ?si=shared",
                "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
            ),
        ] {
            assert_eq!(focused_address(input).as_deref(), Some(expected));
        }
        for input in [
            "Twitch Example",
            "site:twitch.tv Example",
            "twitch.tv.example.org/example",
            "name@twitch.tv/example",
            "twitch.tv:444/example",
            "twitch.tv/example\\",
            "twitch.tv/exa\nmple",
            "http://twitch.tv/example",
            "twitch.tv/directory",
            "twitch.tv/example?access_token=private",
            "twitch.tv/example#t=30",
            "youtu.be/8aGhZQkoFbQ?list=12",
        ] {
            assert_eq!(focused_address(input), None, "{input:?}");
        }
    }

    #[test]
    fn isolated_routes_roundtrip_without_external_parameters() {
        for input in [
            "https://youtu.be/8aGhZQkoFbQ?si=private",
            "https://www.twitch.tv/CritterVision?token=private",
            "https://www.twitch.tv/videos/1234",
        ] {
            let t = from_site(input).unwrap();
            assert_eq!(local(&t.address()).as_ref(), Some(&t));
            assert_eq!(from_site(&t.website()).as_ref(), Some(&t));
            assert!(!t.embed().contains("private"));
        }
        for bad in [
            "https://www.youtube.com.evil/watch?v=8aGhZQkoFbQ",
            "https://youtu.be/%22",
            "https://www.twitch.tv/directory",
            "https://www.twitch.tv:123/abc",
            "https://me@twitch.tv/abc",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&v=8aGhZQkoFbQ",
        ] {
            assert!(from_site(bad).is_none());
        }
        for path in [
            "twitch/foo?bad",
            "vod/1%2F",
            "youtube/1234567890\"",
            "twitch/<script>",
        ] {
            assert!(local(&format!("{ROOT}{path}")).is_none());
        }
    }
}
