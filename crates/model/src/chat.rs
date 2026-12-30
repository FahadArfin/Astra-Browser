//! A dedicated chat, meeting or live control room can keep a connection without
//! visible controls. A mailbox shell can retain drafts as its visible folders
//! change. Protect these routes before a renderer probe.
//! On ordinary player pages inspect the mounted chat instead.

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
        // The same meeting shell can hold a call with camera and mic off
        // while its in-page route and remote media state change.
        "meet.google.com" | "teams.microsoft.com" | "teams.cloud.microsoft" | "teams.live.com" => {
            true
        }
        "youtube.com" | "www.youtube.com" | "m.youtube.com" => path == "/live_chat",
        "studio.youtube.com" => {
            path == "/live_chat"
                || path
                    .strip_prefix("/video/")
                    .and_then(|tail| tail.strip_suffix("/livestreaming"))
                    .is_some_and(|id| {
                        id.len() == 11
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
        }
        "twitch.tv" | "www.twitch.tv" | "m.twitch.tv" => {
            if let Some(channel) = path.strip_prefix("/moderator/") {
                return twitch_channel(channel);
            }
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
            .or_else(|| {
                path.strip_prefix("/u/")
                    .and_then(|tail| tail.strip_suffix("/stream-manager"))
            })
            .is_some_and(twitch_channel),
        "kick.com" | "www.kick.com" => path
            .strip_prefix("/popout/")
            .and_then(|tail| tail.strip_suffix("/chat"))
            .or_else(|| path.strip_prefix('/')?.strip_suffix("/chatroom"))
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            }),
        // A Gmail draft can outlive its compose controls. The mailbox path
        // stays stable as the fragment changes between folders.
        "mail.google.com" if host == "mail.google.com" => {
            path.strip_prefix("/mail/u/").is_some_and(|account| {
                !account.is_empty() && account.bytes().all(|b| b.is_ascii_digit())
            })
        }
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
    fn meeting_shells_stay_awake_during_bulk_and_automatic_cleanup() {
        let settings = Settings::default();
        for (url, protected) in [
            ("https://meet.google.com/abc-defg-hij", true),
            ("https://teams.microsoft.com/v2/", true),
            ("https://teams.cloud.microsoft/meet/example", true),
            ("https://teams.live.com/meet/example", true),
            ("https://MEET.GOOGLE.COM:443/", true),
            ("https://meet.google.com.example.org/", false),
            ("https://support.microsoft.com/teams", false),
            ("https://teams.microsoft.com:8443/", false),
            ("http://teams.microsoft.com/", false),
        ] {
            let tab = Tab {
                url: url.into(),
                muted: true,
                ..Tab::default()
            };
            assert_eq!(excluded_for_sleep(url, &[], false), protected, "{url}");
            assert!(!excluded_for_sleep(url, &[], true), "{url}");
            assert_eq!(
                decide(
                    &tab,
                    &settings,
                    Some(Duration::MAX),
                    Some(Risk::Clear),
                    Pressure::Critical,
                ),
                if protected {
                    State::ActiveBackground
                } else {
                    State::Discarded
                },
                "{url}",
            );
        }
    }

    #[test]
    fn hidden_chat_survives_cleanup_until_navigation() {
        let mut tab = Tab {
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
        for url in [
            "https://www.youtube.com/live_chat?v=example",
            "https://studio.youtube.com/video/abcdefghijk/livestreaming",
            "https://www.twitch.tv/moderator/stream_one",
            "https://dashboard.twitch.tv/u/stream_one/stream-manager/",
            "https://www.kick.com/stream-one/chatroom",
        ] {
            tab.url = url.into();
            assert_eq!(hidden(&tab), State::ActiveBackground, "{url}");
            assert!(excluded_for_sleep(&tab.url, &[], false), "{url}");
            assert!(!excluded_for_sleep(&tab.url, &[], true), "{url}");
        }
        tab.url = "https://www.youtube.com/live_chat?v=example".into();
        assert!(excluded_for_sleep(&tab.url, &["youtube.com".into()], true));
        tab.url = "https://www.youtube.com/feed/history".into();
        assert_eq!(hidden(&tab), State::Discarded);
        tab.keep_awake = true;
        assert_eq!(hidden(&tab), State::ActiveBackground);
    }

    #[test]
    fn gmail_mailbox_stays_awake_without_a_mounted_composer() {
        let settings = Settings::default();
        let mut tab = Tab::default();
        for (raw, protected) in [
            ("https://mail.google.com/mail/u/0/", true),
            ("https://mail.google.com/mail/u/12/#inbox", true),
            ("https://MAIL.GOOGLE.COM:443/mail/u/0/#drafts", true),
            ("https://mail.google.com/mail/u/0", true),
            ("http://mail.google.com/mail/u/0/", false),
            ("https://mail.google.com:8443/mail/u/0/", false),
            ("https://name@mail.google.com/mail/u/0/", false),
            ("https://mail.google.com./mail/u/0/", false),
            ("https://mail.google.com.example.org/mail/u/0/", false),
            ("https://accounts.google.com/mail/u/0/", false),
            ("https://mail.google.com/mail/u//", false),
            ("https://mail.google.com/mail/u/%30/", false),
            ("https://mail.google.com/mail/u/0/settings", false),
            ("https://mail.google.com/other?next=/mail/u/0/", false),
        ] {
            tab.url = raw.into();
            assert_eq!(excluded_for_sleep(raw, &[], false), protected, "{raw}");
            assert!(!excluded_for_sleep(raw, &[], true), "{raw}");
            assert_eq!(
                decide(
                    &tab,
                    &settings,
                    Some(Duration::MAX),
                    Some(Risk::Clear),
                    Pressure::Critical,
                ),
                if protected {
                    State::ActiveBackground
                } else {
                    State::Discarded
                },
                "{raw}"
            );
        }
    }

    #[test]
    fn chat_documents_only() {
        for raw in [
            "https://WWW.TWITCH.TV/popout/stream_one/chat?popout=",
            "https://www.twitch.tv/embed/channel/chat/?parent=example.com",
            "https://m.twitch.tv/channel/chat",
            "https://kick.com/popout/a-channel/chat",
            "https://www.youtube.com/live_chat?is_popout=1&v=example",
            "https://studio.youtube.com/video/abCdefGhi_-/livestreaming/",
            "https://twitch.tv/moderator/stream_one?ref=dashboard",
            "https://dashboard.twitch.tv/u/stream_one/stream-manager#chat",
            "https://dashboard.twitch.tv/popout/u/stream_one/stream-manager/chat",
            "https://www.kick.com/stream-one/chatroom/",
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
            "https://kick.com/stream-one",
            "https://kick.com/stream-one/videos/replay",
            "https://kick.com/stream-one/chatroom/archive",
            "https://kick.com//chatroom",
            "https://www.twitch.tv/moderator/stream_one/settings",
            "https://www.twitch.tv/moderator/stream-one",
            "https://dashboard.twitch.tv/u/stream_one/settings",
            "https://dashboard.twitch.tv/u/stream_one/stream-manager/history",
            "https://www.twitch.tv/u/stream_one/stream-manager",
            "https://studio.youtube.com/video/abcdefghijk/edit",
            "https://studio.youtube.com/video/abc/livestreaming",
            "https://studio.youtube.com/video/abcdefghijk/livestreaming/history",
            "https://www.youtube.com/video/abcdefghijk/livestreaming",
            "https://dashboard.twitch.tv.example.org/u/stream_one/stream-manager",
            "https://studio.youtube.com:8443/video/abcdefghijk/livestreaming",
            "https://discord.com/channels/@me",
            "https://discord.com/channels/42/settings",
            "https://youtube.com.example.org/live_chat",
            "https://youtube.com@other.example/live_chat",
            "https://youtube.com:8080/live_chat",
        ] {
            assert!(!dedicated(&Url::parse(raw).unwrap()), "{raw}");
        }
    }

    #[test]
    fn studio_route_preserves_site_exclusions_on_interactive_sleep() {
        let routes = [
            (
                "https://studio.youtube.com:443/video/abCdefGhi_-/livestreaming",
                true,
            ),
            (
                "https://name@studio.youtube.com/video/abCdefGhi_-/livestreaming",
                false,
            ),
            (
                "https://studio.youtube.com/video/abcdefgh%2F/livestreaming",
                false,
            ),
            (
                "https://studio.youtube.com/video/abCdefGhi_-/edit?next=/livestreaming",
                false,
            ),
        ];
        for (raw, protected) in routes {
            let parsed = Url::parse(raw).unwrap();
            assert_eq!(dedicated(&parsed), protected, "{raw}");
            assert_eq!(excluded_for_sleep(raw, &[], false), protected, "{raw}");
            assert!(!excluded_for_sleep(raw, &[], true), "{raw}");
            assert!(
                excluded_for_sleep(raw, &["youtube.com".into()], true),
                "{raw}"
            );
        }
    }
}
