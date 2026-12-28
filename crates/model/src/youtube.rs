//! Resolve the same YouTube video for lookup on the current page or from a link.
use crate::player;
use url::Url;

/// A validated YouTube video identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoId([u8; 11]);

impl VideoId {
    pub fn parse(id: &str) -> Option<Self> {
        let bytes: [u8; 11] = id.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            .then_some(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("video IDs contain only ASCII")
    }
}

/// Resolve a recognized route without following a network redirect.
pub fn video_id(raw: &str) -> Option<VideoId> {
    if raw.starts_with(player::ROOT) {
        let player::Target::YouTube(id) = player::local(raw)? else {
            return None;
        };
        return VideoId::parse(&id);
    }
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().strip_suffix('/').unwrap_or(url.path());
    match url.host_str()? {
        "youtu.be" | "www.youtu.be" => VideoId::parse(path.strip_prefix('/')?),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => match path {
            "/watch" | "/watch_popup" => watch_id(&url),
            "/attribution_link" => {
                let mut destinations = url.query_pairs().filter(|(key, _)| key == "u");
                let (_, destination) = destinations.next()?;
                // Resolve only local watch links without following a redirect.
                if destinations.next().is_some() || !destination.starts_with("/watch?") {
                    return None;
                }
                watch_id(&url.join(&destination).ok()?)
            }
            _ => VideoId::parse(
                ["/shorts/", "/live/", "/embed/", "/v/"]
                    .into_iter()
                    .find_map(|prefix| path.strip_prefix(prefix))?,
            ),
        },
        "youtube-nocookie.com" | "www.youtube-nocookie.com" => {
            VideoId::parse(path.strip_prefix("/embed/")?)
        }
        _ => None,
    }
}

fn watch_id(url: &Url) -> Option<VideoId> {
    let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
    let (_, first) = ids.next()?;
    if ids.next().is_some() {
        return None;
    }
    VideoId::parse(&first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn related_video_links_share_the_same_lookup_key() {
        let expected = VideoId::parse("8aGhZQkoFbQ").unwrap();
        for link in [
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&list=PL42&t=12",
            "https://youtu.be/8aGhZQkoFbQ?si=fixture",
            "https://m.youtube.com/shorts/8aGhZQkoFbQ/",
            "https://www.youtube-nocookie.com/embed/8aGhZQkoFbQ",
            "https://www.youtube.com/attribution_link?u=%2Fwatch%3Fv%3D8aGhZQkoFbQ",
            "https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ",
        ] {
            assert_eq!(video_id(link), Some(expected), "{link}");
        }
    }

    #[test]
    fn other_origins_and_ambiguous_video_links_have_no_lookup_key() {
        for link in [
            "http://www.youtube.com/watch?v=8aGhZQkoFbQ",
            "https://www.youtube.com.example.org/watch?v=8aGhZQkoFbQ",
            "https://www.youtube.com:444/watch?v=8aGhZQkoFbQ",
            "https://name@www.youtube.com/watch?v=8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&v=dQw4w9WgXcQ",
            "https://www.youtube.com/attribution_link?u=https%3A%2F%2Fyoutu.be%2F8aGhZQkoFbQ",
            "https://www.youtube.com/playlist?list=PL42",
            "https://youtu.be/8aGhZQkoFbQ/extra",
            "https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ?v=8aGhZQkoFbQ",
            "https://io.github.fahadarfin.astrabrowser/twitch/monstercat",
        ] {
            assert_eq!(video_id(link), None, "{link}");
        }
    }
}
