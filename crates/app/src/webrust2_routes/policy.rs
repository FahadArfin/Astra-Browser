use super::Engine;
use model::{navigation, player};
use std::net::Ipv4Addr;
use url::{Host, Url};

pub(super) fn approved_url(engine: Engine, raw: &str) -> Option<String> {
    let url = checked_url(raw)?;
    if engine == Engine::MseSandboxed && url.scheme() != "https" {
        return None;
    }
    match engine {
        Engine::Gecko => direct_media_url(&url),
        Engine::Mse | Engine::MseSandboxed if url.host_str() == Some(player::HOST) => {
            player::local(raw).map(|target| target.website())
        }
        // Common share links carry attribution that the official player does
        // not need. Never pass these identifiers to the native process.
        Engine::Mse | Engine::MseSandboxed => {
            mse_host(&url, raw).then(|| player::focused_website(raw).unwrap_or_else(|| url.into()))
        }
    }
}

pub(super) fn approved_tab_url(raw: &str) -> Option<Url> {
    let url = checked_url(raw)?;
    (url.scheme() == "https"
        && mse_host(&url, raw)
        && url.fragment().is_none()
        && (url.query().is_none() || direct_media_url(&url).is_some()))
    .then_some(url)
}

fn checked_url(raw: &str) -> Option<Url> {
    if raw.len() > 8192 || raw.contains('\\') {
        return None;
    }
    navigation::storable_url(raw)
}

pub(super) fn lightweight_target(engine: Engine, url: &str) -> Option<String> {
    let website = player::focused_website(url)?;
    match engine {
        Engine::Mse => Some(website),
        // Twitch's official lightweight wrapper requires a local HTTP
        // connection. The AppContainer route opens its public page directly.
        Engine::MseSandboxed if website.starts_with("https://www.youtube.com/") => Some(website),
        Engine::MseSandboxed | Engine::Gecko => None,
    }
}

fn direct_media_url(url: &Url) -> Option<String> {
    if url.fragment().is_some() {
        return None;
    }
    let website = player::from_site(url.as_str())?.website();
    if let Some(query) = url.query() {
        if url.path().trim_end_matches('/') != "/watch"
            || website.split_once('?').map(|(_, query)| query) != Some(query)
        {
            return None;
        }
    }
    Some(website)
}

fn mse_host(url: &Url, raw: &str) -> bool {
    let https = url.scheme() == "https";
    match url.host() {
        Some(host @ Host::Domain(_)) => https && navigation::is_public_host(host),
        Some(Host::Ipv4(ip)) => {
            // WHATWG accepts abbreviated, octal and hexadecimal IPv4 addresses.
            // Require the conventional dotted decimal spelling at the launch boundary.
            let literal = raw
                .split_once("://")
                .and_then(|(_, rest)| rest.split([':', '/', '?', '#']).next())
                .and_then(|host| host.parse::<Ipv4Addr>().ok());
            literal == Some(ip)
                && if https {
                    navigation::is_public_host(Host::Ipv4(ip))
                } else {
                    ip.is_loopback()
                }
        }
        Some(Host::Ipv6(ip)) => {
            if https {
                navigation::is_public_host(Host::Ipv6(ip))
            } else {
                ip.is_loopback()
            }
        }
        None => false,
    }
}
