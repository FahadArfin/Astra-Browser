use super::{
    menu_address,
    policy::{approved_tab_url, approved_url, lightweight_target},
    Engine, OpenWindow, Request,
};

#[test]
fn docked_servo_urls_preserve_the_public_document_and_reject_private_input() {
    for input in [
        "https://example.org/guide",
        "https://youtu.be/8aGhZQkoFbQ",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
        "https://www.twitch.tv/CritterVision",
    ] {
        assert_eq!(approved_tab_url(input).unwrap().as_str(), input);
    }
    for input in [
        "https://example.org/guide#section",
        "https://example.org/?view=full",
        "https://example.org/?access_token=private",
        "https://example.org/reset-password/secret",
        "https://user:password@example.org/",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ&si=private",
        "https://192.168.1.1/",
        "https://server.local/",
        "http://127.0.0.1:8000/",
        "https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ",
    ] {
        assert!(approved_tab_url(input).is_none(), "{input}");
    }
}

#[test]
fn repeated_window_requests_reserve_only_one_slot_until_exit() {
    let address = "https://www.youtube.com/watch?v=8aGhZQkoFbQ";
    let first = Request::new(Engine::Mse, address).unwrap();
    let shared = Request::new(Engine::Mse, "https://youtu.be/8aGhZQkoFbQ?si=shared").unwrap();
    let different_engine = Request::new(Engine::Gecko, address).unwrap();
    let different_link = Request::new(Engine::Mse, "https://www.twitch.tv/crittervision").unwrap();

    let window = OpenWindow::reserve(first).unwrap();
    assert!(OpenWindow::reserve(shared.clone()).is_none());
    assert!(OpenWindow::reserve(different_engine).is_some());
    assert!(OpenWindow::reserve(different_link).is_some());

    drop(window);
    assert!(OpenWindow::reserve(shared).is_some());
}

#[test]
fn only_unambiguous_servo_media_uses_the_lightweight_switch() {
    for (input, expected) in [
        (
            "https://youtu.be/8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
        ),
        (
            "https://m.twitch.tv/CritterVision",
            "https://www.twitch.tv/crittervision",
        ),
        (
            "https://www.twitch.tv/videos/123",
            "https://www.twitch.tv/videos/123",
        ),
    ] {
        assert_eq!(
            lightweight_target(Engine::Mse, input).as_deref(),
            Some(expected)
        );
        assert_eq!(lightweight_target(Engine::Gecko, input), None);
    }
    for input in [
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ&list=Example",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ#t=60",
        "https://www.twitch.tv/crittervision?token=private",
        "https://www.twitch.tv/directory",
        "https://www.twitch.tv.example.org/example",
        "http://127.0.0.1:8000/",
    ] {
        assert!(lightweight_target(Engine::Mse, input).is_none(), "{input}");
    }
}

#[test]
fn common_share_links_open_focused_without_attribution_in_process_arguments() {
    let youtube = "https://www.youtube.com/watch?v=8aGhZQkoFbQ";
    let twitch = "https://www.twitch.tv/crittervision";
    for (link, expected) in [
        ("https://youtu.be/8aGhZQkoFbQ?si=example", youtube),
        (
            "https://www.youtube.com/watch?feature=shared&v=8aGhZQkoFbQ",
            youtube,
        ),
        (
            "https://twitch.tv/crittervision?utm_source=chat&utm_medium=share",
            twitch,
        ),
    ] {
        assert_eq!(approved_url(Engine::Mse, link).as_deref(), Some(expected));
        assert_eq!(
            lightweight_target(Engine::Mse, link).as_deref(),
            Some(expected)
        );
        assert!(approved_url(Engine::Gecko, link).is_none());
    }
    for link in [
        "https://youtu.be/8aGhZQkoFbQ?si=example&t=60",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ&v=8aGhZQkoFbQ",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ&list=mylist",
        "https://www.twitch.tv/crittervision?utm_medium=share&video=2",
    ] {
        assert!(lightweight_target(Engine::Mse, link).is_none());
        assert_eq!(approved_url(Engine::Mse, link).as_deref(), Some(link));
    }
}

#[test]
fn menu_suggests_only_clean_media_links_for_shared_and_local_players() {
    for engine in [Engine::Mse, Engine::Gecko] {
        for page in [
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&t=30",
            "https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ",
        ] {
            assert_eq!(
                menu_address(engine, page),
                "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
            );
        }
        assert!(menu_address(engine, "https://twitch.tv/abc?access_token=private").is_empty());
    }
}

#[test]
fn gecko_canonicalizes_direct_media_pages() {
    for (input, expected) in [
        (
            "https://m.youtube.com/watch?v=8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
        ),
        (
            "https://youtu.be/8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
        ),
        (
            "https://www.youtube-nocookie.com/embed/8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
        ),
        (
            "https://m.twitch.tv/CritterVision",
            "https://www.twitch.tv/crittervision",
        ),
        (
            "https://twitch.tv/videos/1234",
            "https://www.twitch.tv/videos/1234",
        ),
    ] {
        assert_eq!(
            approved_url(Engine::Gecko, input).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn gecko_requires_a_supported_media_page() {
    for input in [
        "https://www.youtube.com/",
        "https://www.youtube.com/playlist?list=PLexample",
        "https://www.youtube.com/watch?v=short",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ&v=8aGhZQkoFbQ",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ&t=30",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ#intro",
        "https://www.youtube.com.example.org/watch?v=8aGhZQkoFbQ",
        "https://youtu.be/8aGhZQkoFbQ?si=example",
        "https://twitch.tv/directory",
        "https://www.twitch.tv/videos/not-a-number",
        "https://www.twitch.tv:8443/crittervision",
        "https://example.org/media",
        "https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ",
        "http://127.0.0.1:1234/page",
    ] {
        assert!(approved_url(Engine::Gecko, input).is_none(), "{input}");
    }
}

#[test]
fn mse_accepts_public_pages_and_numeric_http_loopback() {
    for (input, expected) in [
        (
            "https://EXAMPLE.org/media?quality=high#start",
            "https://example.org/media?quality=high#start",
        ),
        (
            "https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ",
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ",
        ),
        ("http://127.0.0.1:1234/page", "http://127.0.0.1:1234/page"),
        ("http://127.1.2.3/page", "http://127.1.2.3/page"),
        (
            "http://[0:0:0:0:0:0:0:1]:1234/page",
            "http://[::1]:1234/page",
        ),
    ] {
        assert_eq!(approved_url(Engine::Mse, input).as_deref(), Some(expected));
    }
}

#[test]
fn mse_rejects_private_origins_and_nonliteral_http_loopback() {
    for input in [
        "http://example.org/media",
        "http://localhost:1234/page",
        "http://127.1:1234/page",
        "https://localhost/media",
        "https://server.local/media",
        "https://192.168.1.1/media",
        "https://169.254.169.254/media",
        "https://127.0.0.1/media",
        "https://[::1]/media",
        "https://[fd00::1]/media",
        "https://io.github.fahadarfin.astrabrowser/unknown",
    ] {
        assert!(approved_url(Engine::Mse, input).is_none(), "{input}");
    }
}

#[test]
fn both_engines_reject_credentials_and_non_web_addresses() {
    for input in [
        "javascript:alert(1)",
        "file:///C:/video.mp4",
        "https://viewer:placeholder@www.twitch.tv/crittervision",
        "https://www.twitch.tv/crittervision?%74oken=placeholder",
        "https://www.youtube.com/watch?v=8aGhZQkoFbQ#access_token=placeholder",
        "https://www.twitch.tv\\crittervision",
    ] {
        assert!(approved_url(Engine::Gecko, input).is_none(), "{input}");
        assert!(approved_url(Engine::Mse, input).is_none(), "{input}");
    }
}
