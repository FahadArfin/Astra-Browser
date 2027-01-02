use model::player;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Youtube(String),
    Twitch(String),
    KickLive(String),
    KickVod(String),
}

impl Source {
    pub(super) fn matches_url(&self, url: &str) -> bool {
        Self::parse(url).as_ref() == Some(self)
    }

    pub(crate) fn parse(input: &str) -> Option<Self> {
        if input.contains(char::is_control) {
            return None;
        }

        // Send only the canonical address to the native player. The shared
        // focused route also rejects credentials and unsupported options.
        let Some(website) = player::focused_address(input).or_else(|| selected_video(input)) else {
            return kick_source(input);
        };
        if website.starts_with("https://www.youtube.com/watch?v=") {
            return Some(Self::Youtube(website));
        }

        let channel = website.strip_prefix("https://www.twitch.tv/")?;
        if channel.contains('/')
            || matches!(
                channel,
                "about" | "activate" | "clip" | "clips" | "embed" | "logout" | "oauth2" | "popout"
            )
        {
            return None;
        }
        Some(Self::Twitch(website))
    }
}

fn kick_source(input: &str) -> Option<Source> {
    if input.len() > 8192 || input.contains('\\') {
        return None;
    }
    // Automatic handoff runs on a timer. Skip URL parsing for unrelated sites.
    if !input
        .trim()
        .as_bytes()
        .windows(8)
        .take(24)
        .any(|part| part.eq_ignore_ascii_case(b"kick.com"))
    {
        return None;
    }
    let address = model::navigation::explicit_address(input.trim())?;
    let url = model::navigation::storable_url(address.as_str())?;
    if url.scheme() != "https"
        || !matches!(url.host_str()?, "kick.com" | "www.kick.com")
        || url.port().is_some()
        || url.fragment().is_some()
        || url.query_pairs().any(|(key, _)| {
            !matches!(
                key.as_ref(),
                "si" | "utm_source" | "utm_medium" | "utm_campaign" | "utm_content"
            )
        })
    {
        return None;
    }

    let path = url.path().strip_prefix('/')?;
    let mut segments = path.strip_suffix('/').unwrap_or(path).split('/');
    let channel = segments.next()?.to_ascii_lowercase();
    if !channel.bytes().any(|byte| byte.is_ascii_alphanumeric())
        || !channel
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || matches!(
            channel.as_str(),
            "about"
                | "api"
                | "auth"
                | "browse"
                | "categories"
                | "channel"
                | "clips"
                | "community-guidelines"
                | "dashboard"
                | "following"
                | "help"
                | "login"
                | "logout"
                | "privacy-policy"
                | "search"
                | "settings"
                | "signup"
                | "terms-of-service"
                | "video"
                | "videos"
        )
    {
        return None;
    }

    let channel_url = format!("https://kick.com/{channel}");
    match segments.next() {
        None => Some(Source::KickLive(channel_url)),
        Some("videos") => {
            let id = segments.next()?;
            if segments.next().is_some() || !kick_vod_id(id) {
                return None;
            }
            Some(Source::KickVod(format!(
                "{channel_url}/videos/{}",
                id.to_ascii_lowercase()
            )))
        }
        _ => None,
    }
}

fn kick_vod_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

// YouTube adds playlist and attribution parameters to ordinary watch links.
// Pass only the selected public video ID to yt-dlp, never the playlist or tracking data.
fn selected_video(input: &str) -> Option<String> {
    if input.len() > 8192 || input.contains('\\') {
        return None;
    }
    let url = model::navigation::storable_url(input)?;
    if url.fragment().is_some() || url.path() != "/watch" {
        return None;
    }
    let target = player::from_site(input)?;
    if !matches!(target, player::Target::YouTube(_)) {
        return None;
    }
    for (key, _) in url.query_pairs() {
        if !matches!(
            key.as_ref(),
            "v" | "list"
                | "index"
                | "start_radio"
                | "pp"
                | "si"
                | "feature"
                | "themeRefresh"
                | "ab_channel"
                | "utm_source"
                | "utm_medium"
                | "utm_campaign"
                | "utm_content"
        ) {
            return None;
        }
    }
    Some(target.website())
}

#[cfg(test)]
mod tests {
    use super::Source;

    #[test]
    fn canonicalizes_public_video_and_channel_links() {
        let youtube = Source::Youtube("https://www.youtube.com/watch?v=8aGhZQkoFbQ".into());
        for input in [
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&themeRefresh=1",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&list=RD123&index=2&start_radio=1&pp=test",
            "youtu.be/8aGhZQkoFbQ?si=shared",
            "https://m.youtube.com/shorts/8aGhZQkoFbQ/",
            "https://www.youtube.com/live/8aGhZQkoFbQ",
            "https://www.youtube-nocookie.com/embed/8aGhZQkoFbQ",
        ] {
            assert_eq!(Source::parse(input).as_ref(), Some(&youtube), "{input}");
        }

        assert_eq!(
            Source::parse("https://m.twitch.tv/Example_Stream/?utm_source=share"),
            Some(Source::Twitch(
                "https://www.twitch.tv/example_stream".into()
            ))
        );
    }

    #[test]
    fn canonicalizes_kick_channels_and_individual_recordings() {
        let live = Source::KickLive("https://kick.com/a-log_burner".into());
        for input in [
            "https://kick.com/a-log_burner",
            "kick.com/A-Log_Burner",
            " //www.kick.com/A-Log_Burner/?utm_source=share ",
        ] {
            assert!(live.matches_url(input), "{input:?}");
        }

        let vod = Source::KickVod(
            "https://kick.com/a-log_burner/videos/01a02882-5428-7ea1-9237-97f070aab4cc".into(),
        );
        assert!(vod.matches_url(
            "https://www.kick.com/A-Log_Burner/videos/01A02882-5428-7EA1-9237-97F070AAB4CC/?si=share"
        ));
        assert!(!vod.matches_url("https://kick.com/a-log_burner"));
    }

    #[test]
    fn rejects_kick_clips_listings_and_nonpublic_link_forms() {
        for input in [
            "http://kick.com/example",
            "https://kick.com:444/example",
            "https://kick.com.example.org/example",
            "https://player.kick.com/example",
            "https://name:token@kick.com/example",
            "https://kick.com/example?access_token=private",
            "https://kick.com/example?next=https://example.org",
            "https://kick.com/example#t=20",
            "https://kick.com/example%2Fchat",
            "https://kick.com\\example",
            "https://kick.com/Categories",
            "https://kick.com/auth",
            "https://kick.com/search",
            "https://kick.com/example/clips/clip_id",
            "https://kick.com/example?clip=clip_id",
            "https://kick.com/example/videos/",
            "https://kick.com/example/videos/invalid",
            "https://kick.com/example/videos/01a02882-5428-7ea1-9237-97f070aab4cg",
            "https://kick.com/example/videos/01a02882-5428-7ea1-9237-97f070aab4cc/extra",
            "https://kick.com/video/01a02882-5428-7ea1-9237-97f070aab4cc",
        ] {
            assert_eq!(Source::parse(input), None, "{input:?}");
        }
    }

    #[test]
    fn rejects_non_playback_routes_and_unsafe_inputs() {
        for input in [
            "--stream-url",
            "file:///tmp/source",
            "http://www.twitch.tv/example",
            "https://www.twitch.tv.example.org/example",
            "https://name@www.twitch.tv/example",
            "https://www.twitch.tv:444/example",
            "https://www.twitch.tv/example\n",
            "https://www.twitch.tv\\example",
            "https://www.twitch.tv/example?access_token=private",
            "https://www.twitch.tv/example%2Fchat",
            "https://www.twitch.tv/directory",
            "https://www.twitch.tv/popout",
            "https://www.twitch.tv/activate",
            "https://www.twitch.tv/videos/42",
            "https://www.twitch.tv/example/clip/clip-slug",
            "https://www.youtube.com/@example",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&v=8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&list=playlist&t=23",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&list=playlist&token=private",
            "https://youtu.be/8aGhZQkoFbQ#fragment",
        ] {
            assert_eq!(Source::parse(input), None, "{input:?}");
        }
    }
}
