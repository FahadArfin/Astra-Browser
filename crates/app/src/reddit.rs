//! Explicit navigation between Reddit's public browser routes.
use model::{navigation, RedditCommand};
use url::Url;

const CLASSIC: &str = "old.reddit.com";
const MODERN: &str = "www.reddit.com";
const SHORT: &str = "redd.it";
const HOSTS: [&str; 4] = ["reddit.com", MODERN, CLASSIC, SHORT];

const COMMANDS: [(&str, RedditCommand); 10] = [
    ("Open in Old Reddit", RedditCommand::Classic),
    ("Open on www.reddit.com", RedditCommand::Modern),
    ("Open community feed", RedditCommand::Community),
    ("Show newest posts", RedditCommand::NewPosts),
    ("Show top posts", RedditCommand::TopPosts),
    ("Show top posts this week", RedditCommand::TopPostsThisWeek),
    ("Sort comments by best", RedditCommand::BestComments),
    ("Sort comments by newest", RedditCommand::NewComments),
    ("Sort comments by top", RedditCommand::TopComments),
    ("Open full discussion", RedditCommand::AllComments),
];

fn comment_sort(command: RedditCommand) -> Option<&'static str> {
    match command {
        RedditCommand::BestComments => Some("confidence"),
        RedditCommand::NewComments => Some("new"),
        RedditCommand::TopComments => Some("top"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum FeedScope<'a> {
    Home,
    Community(&'a str),
    Custom { user: &'a str, name: &'a str },
}

impl FeedScope<'_> {
    fn path(self, sort: Option<&str>) -> String {
        let mut path = match self {
            Self::Home => String::from("/"),
            Self::Community(name) => format!("/r/{name}/"),
            Self::Custom { user, name } => format!("/user/{user}/m/{name}/"),
        };
        if let Some(sort) = sort {
            path.push_str(sort);
            path.push('/');
        }
        path
    }
}

#[derive(Clone, Copy)]
enum ThreadScope<'a> {
    Sitewide,
    Community(&'a str),
    Profile(&'a str),
}

#[derive(Clone, Copy)]
enum Page<'a> {
    Feed {
        scope: FeedScope<'a>,
        sort: Option<&'a str>,
    },
    Search {
        subreddit: Option<&'a str>,
    },
    Profile {
        user: &'a str,
        section: Option<&'a str>,
    },
    Thread {
        scope: ThreadScope<'a>,
        id: &'a str,
        focused: bool,
    },
}

impl<'a> Page<'a> {
    fn parent_feed(self) -> Option<FeedScope<'a>> {
        match self {
            Self::Feed {
                scope: scope @ (FeedScope::Community(_) | FeedScope::Custom { .. }),
                sort: Some(_),
            } => Some(scope),
            Self::Search {
                subreddit: Some(name),
            }
            | Self::Thread {
                scope: ThreadScope::Community(name),
                ..
            } => Some(FeedScope::Community(name)),
            _ => None,
        }
    }

    fn supports(self, url: &Url, command: RedditCommand) -> bool {
        match command {
            RedditCommand::Classic => url.host_str() != Some(CLASSIC),
            RedditCommand::Modern => url.host_str() != Some(MODERN),
            RedditCommand::Community => self.parent_feed().is_some(),
            RedditCommand::NewPosts => {
                matches!(self, Self::Feed { sort, .. } if sort != Some("new"))
            }
            RedditCommand::TopPosts | RedditCommand::TopPostsThisWeek => {
                let Self::Feed { sort, .. } = self else {
                    return false;
                };
                if sort != Some("top") {
                    return true;
                }
                let period = url.query_pairs().find(|(key, _)| key == "t");
                if command == RedditCommand::TopPostsThisWeek {
                    !period.is_some_and(|(_, value)| value == "week")
                } else {
                    period.is_some()
                }
            }
            RedditCommand::BestComments
            | RedditCommand::NewComments
            | RedditCommand::TopComments => {
                if !matches!(self, Self::Thread { .. }) {
                    return false;
                }
                let mut sorts = url.query_pairs().filter(|(key, _)| key == "sort");
                url.host_str() == Some(SHORT)
                    || sorts
                        .next()
                        .is_none_or(|(_, value)| Some(value.as_ref()) != comment_sort(command))
                    || sorts.next().is_some()
            }
            RedditCommand::AllComments => {
                matches!(self, Self::Thread { focused, .. } if focused
                    || url.fragment().is_some()
                    || url.query_pairs().any(|(key, _)| matches!(key.as_ref(), "context" | "depth")))
            }
        }
    }
}

fn reddit_url(raw: &str) -> Option<Url> {
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.split(':').next()?;
    // Ordinary non-Reddit addresses need no URL allocation. Let the shared
    // parser canonicalize encoded and international hostnames before checking them.
    if host.is_ascii()
        && !host.contains('%')
        && !HOSTS
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return None;
    }
    // Both page commands and link commands can replay the path or fragment.
    let url = navigation::storable_url(raw)?;
    (url.scheme() == "https" && url.port().is_none() && HOSTS.contains(&url.host_str()?))
        .then_some(url)
}

fn subreddit_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn user_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn post_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn feed_sort(segment: &str) -> bool {
    matches!(
        segment,
        "best" | "hot" | "new" | "top" | "rising" | "controversial"
    )
}

fn thread<'a>(
    mut segments: impl Iterator<Item = &'a str>,
    scope: ThreadScope<'a>,
) -> Option<Page<'a>> {
    let id = segments.next().filter(|id| post_id(id))?;
    let title = segments.next();
    let comment = segments.next();
    if title.is_some_and(|value| {
        value.is_empty() || value.ends_with(".json") || value.ends_with(".rss")
    }) || comment.is_some_and(|value| !post_id(value))
        || segments.next().is_some()
    {
        return None;
    }
    Some(Page::Thread {
        scope,
        id,
        focused: comment.is_some(),
    })
}

fn page(url: &Url) -> Option<Page<'_>> {
    let path = url.path().strip_prefix('/')?;
    let mut segments = path.strip_suffix('/').unwrap_or(path).split('/').peekable();
    let first = segments.next()?;

    if url.host_str() == Some(SHORT) {
        return (post_id(first) && segments.next().is_none()).then_some(Page::Thread {
            scope: ThreadScope::Sitewide,
            id: first,
            focused: false,
        });
    }

    match first {
        "" if url.path() == "/" => Some(Page::Feed {
            scope: FeedScope::Home,
            sort: None,
        }),
        "r" => {
            let subreddit = segments
                .next()
                .filter(|feed| feed.split('+').all(subreddit_name))?;
            match segments.next() {
                None => Some(Page::Feed {
                    scope: FeedScope::Community(subreddit),
                    sort: None,
                }),
                Some("comments") if !subreddit.contains('+') => {
                    thread(segments, ThreadScope::Community(subreddit))
                }
                Some("search") if !subreddit.contains('+') && segments.next().is_none() => {
                    Some(Page::Search {
                        subreddit: Some(subreddit),
                    })
                }
                Some(sort) if feed_sort(sort) && segments.next().is_none() => Some(Page::Feed {
                    scope: FeedScope::Community(subreddit),
                    sort: Some(sort),
                }),
                _ => None,
            }
        }
        "comments" => thread(segments, ThreadScope::Sitewide),
        "search" if segments.next().is_none() => Some(Page::Search { subreddit: None }),
        "u" | "user" => {
            let user = segments.next().filter(|name| user_name(name))?;
            let section = segments.next();
            if section == Some("comments") && segments.peek().is_some() {
                return thread(segments, ThreadScope::Profile(user));
            }
            if section == Some("m") {
                let name = segments.next().filter(|name| subreddit_name(name))?;
                let sort = segments.next();
                if sort.is_some_and(|sort| !feed_sort(sort)) || segments.next().is_some() {
                    return None;
                }
                return Some(Page::Feed {
                    scope: FeedScope::Custom { user, name },
                    sort,
                });
            }
            if !matches!(section, None | Some("overview" | "submitted" | "comments"))
                || segments.next().is_some()
            {
                return None;
            }
            Some(Page::Profile { user, section })
        }
        sort if feed_sort(sort) && segments.next().is_none() => Some(Page::Feed {
            scope: FeedScope::Home,
            sort: Some(sort),
        }),
        _ => None,
    }
}

pub(super) fn commands(raw: &str) -> Vec<(&'static str, RedditCommand)> {
    let Some(url) = reddit_url(raw) else {
        return Vec::new();
    };
    let Some(page) = page(&url) else {
        return Vec::new();
    };
    COMMANDS
        .into_iter()
        .filter(|&(_, command)| page.supports(&url, command))
        .map(|(label, command)| {
            if command == RedditCommand::Community
                && matches!(page.parent_feed(), Some(FeedScope::Custom { .. }))
            {
                ("Open custom feed", command)
            } else {
                (label, command)
            }
        })
        .collect()
}

fn copy_view_options(source: &Url, destination: &mut Url, sort: Option<&str>, full_thread: bool) {
    destination.set_query(None);
    {
        let options = source
            .query_pairs()
            .filter(|(key, value)| match key.as_ref() {
                "sort" => sort.is_none(),
                "context" | "depth" => !full_thread && value.parse::<u16>().is_ok(),
                "t" => true,
                _ => false,
            });
        let mut query = destination.query_pairs_mut();
        query.extend_pairs(options);
        if let Some(sort) = sort {
            query.append_pair("sort", sort);
        }
    }
    if destination.query() == Some("") {
        destination.set_query(None);
    }
}

fn copy_search_options(source: &Url, destination: &mut Url) {
    destination.set_query(None);
    let mut options = source
        .query_pairs()
        .filter(|(key, _)| matches!(key.as_ref(), "q" | "restrict_sr" | "sort" | "t" | "type"))
        .peekable();
    if options.peek().is_some() {
        destination.query_pairs_mut().extend_pairs(options);
    }
}

fn set_thread_path(destination: &mut Url, scope: ThreadScope<'_>, id: &str) {
    let path = match scope {
        ThreadScope::Sitewide => format!("/comments/{id}/"),
        ThreadScope::Community(name) => format!("/r/{name}/comments/{id}/"),
        ThreadScope::Profile(user) => format!("/user/{user}/comments/{id}/"),
    };
    destination.set_path(&path);
}

pub(super) fn destination(raw: &str, command: RedditCommand) -> Option<Url> {
    let source = reddit_url(raw)?;
    let page = page(&source)?;
    if !page.supports(&source, command) {
        return None;
    }
    let mut destination = source.clone();
    let short = source.host_str() == Some(SHORT);
    let host = match command {
        RedditCommand::Classic => Some(CLASSIC),
        RedditCommand::Modern => Some(MODERN),
        _ if short => Some(MODERN),
        _ => None,
    };
    if let Some(host) = host {
        destination.set_host(Some(host)).ok()?;
    }
    if short || command == RedditCommand::AllComments {
        let Page::Thread { scope, id, .. } = page else {
            return None;
        };
        set_thread_path(&mut destination, scope, id);
    } else if let (
        Page::Thread {
            scope: ThreadScope::Profile(_),
            ..
        },
        Some(path),
    ) = (page, source.path().strip_prefix("/u/"))
    {
        destination.set_path(&format!("/user/{path}"));
    }
    match command {
        RedditCommand::Classic | RedditCommand::Modern => match page {
            Page::Search { .. } => copy_search_options(&source, &mut destination),
            Page::Feed {
                scope: scope @ FeedScope::Custom { .. },
                sort,
            } => {
                destination.set_path(&scope.path(sort));
                copy_view_options(&source, &mut destination, None, false);
            }
            Page::Profile { user, section } => {
                let path = match section {
                    Some(section) => format!("/user/{user}/{section}/"),
                    None => format!("/user/{user}/"),
                };
                destination.set_path(&path);
                copy_view_options(&source, &mut destination, None, false);
            }
            _ => copy_view_options(&source, &mut destination, None, false),
        },
        RedditCommand::Community => {
            destination.set_path(&page.parent_feed()?.path(None));
            destination.set_query(None);
            destination.set_fragment(None);
        }
        RedditCommand::NewPosts | RedditCommand::TopPosts | RedditCommand::TopPostsThisWeek => {
            let Page::Feed { scope, .. } = page else {
                return None;
            };
            let sort = if command == RedditCommand::NewPosts {
                "new"
            } else {
                "top"
            };
            destination.set_path(&scope.path(Some(sort)));
            destination.set_query((command == RedditCommand::TopPostsThisWeek).then_some("t=week"));
            destination.set_fragment(None);
        }
        RedditCommand::BestComments | RedditCommand::NewComments | RedditCommand::TopComments => {
            copy_view_options(&source, &mut destination, comment_sort(command), false);
        }
        RedditCommand::AllComments => {
            destination.set_fragment(None);
            copy_view_options(&source, &mut destination, None, true);
        }
    }
    Some(destination)
}

/// Turn an eligible public Reddit link into an Old Reddit navigation target.
pub(super) fn classic_link(raw: &str) -> Option<String> {
    destination(raw, RedditCommand::Classic).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_untrusted_origins_and_non_browsing_routes() {
        for raw in [
            "http://www.reddit.com/r/rust/",
            "https://www.reddit.com.evil.example/r/rust/",
            "https://evil.example@www.reddit.com/r/rust/",
            "https://www.reddit.com:8443/r/rust/",
            "https://www.reddit.com/r/rust/s/sharecode",
            "https://www.reddit.com/account/login/",
            "https://www.reddit.com/user/alex/m/programming/about/edit/",
        ] {
            assert!(commands(raw).is_empty(), "{raw}");
            assert!(destination(raw, RedditCommand::Classic).is_none(), "{raw}");
        }
    }

    #[test]
    fn classic_link_keeps_comment_context_and_expands_post_shortlinks() {
        assert_eq!(
            classic_link(concat!(
                "https://www.reddit.com/r/rust/comments/ab12cd/thread/cd12ef/",
                "?context=3&utm_source=fixture#comment"
            ))
            .as_deref(),
            Some(concat!(
                "https://old.reddit.com/r/rust/comments/ab12cd/thread/cd12ef/",
                "?context=3#comment"
            ))
        );
        assert_eq!(
            classic_link("https://redd.it/ab12cd").as_deref(),
            Some("https://old.reddit.com/comments/ab12cd/")
        );
    }

    #[test]
    fn classic_link_rejects_sensitive_and_unsupported_links() {
        for raw in [
            "https://example.test/r/rust/",
            "https://old.reddit.com/r/rust/",
            "https://www.reddit.com/r/rust/s/sharecode",
            "https://www.reddit.com/r/rust/?signature=marker",
            "https://www.reddit.com/r/rust/#access_token=marker",
        ] {
            assert!(classic_link(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn profile_post_permalinks_keep_their_owner_and_comment_context() {
        let raw = concat!(
            "https://www.reddit.com/u/alex-dev/comments/ab12cd/thread_title/cd12ef/",
            "?context=3&depth=2&utm_source=fixture#cd12ef"
        );
        let classic = concat!(
            "https://old.reddit.com/user/alex-dev/comments/ab12cd/thread_title/cd12ef/",
            "?context=3&depth=2#cd12ef"
        );
        let menu = commands(raw);
        assert!(menu.contains(&("Open in Old Reddit", RedditCommand::Classic)));
        assert!(menu.contains(&("Open full discussion", RedditCommand::AllComments)));
        assert!(menu.contains(&("Sort comments by newest", RedditCommand::NewComments)));
        assert!(!menu
            .iter()
            .any(|&(_, command)| command == RedditCommand::Community));
        assert_eq!(classic_link(raw).as_deref(), Some(classic));

        for (source, command, expected) in [
            (
                classic,
                RedditCommand::Modern,
                concat!(
                    "https://www.reddit.com/user/alex-dev/comments/ab12cd/thread_title/cd12ef/",
                    "?context=3&depth=2#cd12ef"
                ),
            ),
            (
                raw,
                RedditCommand::AllComments,
                "https://www.reddit.com/user/alex-dev/comments/ab12cd/",
            ),
            (
                raw,
                RedditCommand::NewComments,
                concat!(
                    "https://www.reddit.com/user/alex-dev/comments/ab12cd/thread_title/cd12ef/",
                    "?context=3&depth=2&sort=new#cd12ef"
                ),
            ),
        ] {
            assert_eq!(destination(source, command).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn profile_comment_listing_is_distinct_from_a_profile_post() {
        let raw = "https://www.reddit.com/user/alex-dev/comments/";
        assert_eq!(
            commands(raw),
            vec![("Open in Old Reddit", RedditCommand::Classic)]
        );
        assert_eq!(
            classic_link(raw).as_deref(),
            Some("https://old.reddit.com/user/alex-dev/comments/")
        );
        for raw in [
            "https://www.reddit.com/user/alex-dev/saved/",
            "https://www.reddit.com/user/alex-dev/comments/ab12cd.json",
            "https://www.reddit.com/user/alex-dev/comments/ab12cd/thread/vote/extra",
        ] {
            assert!(commands(raw).is_empty(), "{raw}");
            assert!(classic_link(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn rejects_credential_bearing_urls_for_all_reddit_commands() {
        for raw in [
            "https://www.reddit.com/r/rust/?signature=marker",
            "https://www.reddit.com/search/?q=rust#%61ccess_token=marker",
            "https://www.reddit.com/user/alex-dev/comments/ab12cd/thread/#access_token=marker",
            "https://old.reddit.com/user/alex-dev/comments/ab12cd/thread/?session_id=marker",
        ] {
            assert!(commands(raw).is_empty(), "{raw}");
            for (_, command) in COMMANDS {
                assert!(destination(raw, command).is_none(), "{raw}");
            }
            assert!(classic_link(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn custom_feed_navigation_keeps_owner_and_feed_name() {
        let raw = "https://www.reddit.com/u/alex-dev/m/programming/top/?t=week&shareid=abc";
        let menu = commands(raw);
        assert!(menu.contains(&("Open custom feed", RedditCommand::Community)));
        assert!(!menu.iter().any(|&(_, command)| {
            matches!(
                command,
                RedditCommand::TopPostsThisWeek | RedditCommand::BestComments
            )
        }));

        for (command, expected) in [
            (
                RedditCommand::Classic,
                "https://old.reddit.com/user/alex-dev/m/programming/top/?t=week",
            ),
            (
                RedditCommand::Community,
                "https://www.reddit.com/user/alex-dev/m/programming/",
            ),
            (
                RedditCommand::NewPosts,
                "https://www.reddit.com/user/alex-dev/m/programming/new/",
            ),
        ] {
            assert_eq!(destination(raw, command).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn navigates_to_known_routes_with_only_view_options() {
        let raw = concat!(
            "https://www.reddit.com/r/rust/comments/ab12cd/thread/cd12ef/",
            "?sort=old&sort=top&context=3&shareid=abc#comment"
        );
        for (command, expected) in [
            (
                RedditCommand::Classic,
                concat!(
                    "https://old.reddit.com/r/rust/comments/ab12cd/thread/cd12ef/",
                    "?sort=old&sort=top&context=3#comment"
                ),
            ),
            (
                RedditCommand::NewComments,
                concat!(
                    "https://www.reddit.com/r/rust/comments/ab12cd/thread/cd12ef/",
                    "?context=3&sort=new#comment"
                ),
            ),
            (RedditCommand::Community, "https://www.reddit.com/r/rust/"),
        ] {
            assert_eq!(destination(raw, command).unwrap().as_str(), expected);
        }
        assert!(
            destination("https://www.reddit.com/r/rust/", RedditCommand::TopComments).is_none()
        );
    }
}
