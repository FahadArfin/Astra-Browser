//! A dedicated chat document can be quiet even while it needs a connection.
//! Dedicated routes can be recognized before a renderer probe. A player page
//! can change chat state without navigating, so inspect it in the sleep probe.

use url::Url;

fn twitch_channel(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(crate) fn dedicated(page: &Url) -> bool {
    if page.scheme() != "https"
        || page.port().is_some()
        || !page.username().is_empty()
        || page.password().is_some()
    {
        return false;
    }
    let Some(host) = page.host_str() else {
        return false;
    };
    let path = page.path().strip_suffix('/').unwrap_or(page.path());
    match host.trim_end_matches('.') {
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "studio.youtube.com" => {
            path == "/live_chat"
        }
        "twitch.tv" | "www.twitch.tv" | "m.twitch.tv" => {
            let Some(route) = path.strip_suffix("/chat") else {
                return false;
            };
            let channel = route
                .strip_prefix("/popout/")
                .or_else(|| route.strip_prefix("/embed/"))
                .or_else(|| route.strip_prefix('/'));
            channel.is_some_and(twitch_channel)
        }
        "dashboard.twitch.tv" => path
            .strip_prefix("/popout/u/")
            .and_then(|tail| tail.strip_suffix("/stream-manager/chat"))
            .is_some_and(twitch_channel),
        "kick.com" | "www.kick.com" => path
            .strip_prefix("/popout/")
            .and_then(|tail| tail.strip_suffix("/chat"))
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            }),
        "discord.com" | "canary.discord.com" | "ptb.discord.com" => {
            let Some((guild, rest)) = path
                .strip_prefix("/channels/")
                .and_then(|s| s.split_once('/'))
            else {
                return false;
            };
            let id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let mut parts = rest.split('/');
            (guild == "@me" || id(guild))
                && parts.next().is_some_and(id)
                && parts.next().is_none_or(id)
                && parts.next().is_none()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lifecycle::{decide, excluded_for_sleep, Pressure, Risk, State},
        Settings, Tab,
    };
    use std::time::Duration;

    #[test]
    fn hidden_chat_survives_cleanup_until_navigation() {
        let mut tab = Tab {
            url: "https://www.youtube.com/live_chat?v=example".into(),
            workspace: "Streaming".into(),
            muted: true,
            ..Tab::default()
        };
        let settings = Settings::default();
        let hidden = |tab: &Tab| {
            decide(
                tab,
                &settings,
                Some(Duration::MAX),
                Some(Risk::Clear),
                Pressure::Critical,
            )
        };
        assert_eq!(hidden(&tab), State::ActiveBackground);
        assert!(!excluded_for_sleep(&tab.url, &[], true));
        assert!(excluded_for_sleep(&tab.url, &["youtube.com".into()], true));
        tab.url = "https://www.youtube.com/feed/history".into();
        assert_eq!(hidden(&tab), State::Discarded);
        tab.keep_awake = true;
        assert_eq!(hidden(&tab), State::ActiveBackground);
    }

    #[test]
    fn chat_documents_only() {
        for raw in [
            "https://WWW.TWITCH.TV/popout/stream_one/chat?popout=",
            "https://www.twitch.tv/embed/channel/chat/?parent=example.com",
            "https://m.twitch.tv/channel/chat",
            "https://kick.com/popout/a-channel/chat",
            "https://www.youtube.com/live_chat?is_popout=1&v=example",
            "https://discord.com/channels/@me/123",
            "https://discord.com/channels/42/123/456",
        ] {
            assert!(dedicated(&Url::parse(raw).unwrap()), "{raw}");
        }
        for raw in [
            "https://www.youtube.com/live_chat_replay?v=example",
            "https://youtube.com/watch?v=example&next=/live_chat",
            "https://www.twitch.tv/channel",
            "https://www.twitch.tv/popout//chat",
            "https://www.twitch.tv/popout/x/y/chat",
            "https://kick.com/popout/channel/chat/archive",
            "https://discord.com/channels/@me",
            "https://discord.com/channels/42/settings",
            "https://youtube.com.example.org/live_chat",
            "https://youtube.com@other.example/live_chat",
            "https://youtube.com:8080/live_chat",
        ] {
            assert!(!dedicated(&Url::parse(raw).unwrap()), "{raw}");
        }
    }
}
