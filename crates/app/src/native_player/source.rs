use model::player;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Youtube(String),
    Twitch(String),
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
        let website = player::focused_address(input).or_else(|| selected_video(input))?;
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
