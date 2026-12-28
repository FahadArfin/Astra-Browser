use super::Engine;
use model::{navigation, player};
use std::net::{Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

pub(super) fn approved_url(engine: Engine, raw: &str) -> Option<String> {
    if raw.len() > 8192 || raw.contains('\\') {
        return None;
    }
    let url = navigation::storable_url(raw)?;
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
        Some(Host::Domain(domain)) => https && public_domain(domain),
        Some(Host::Ipv4(ip)) => {
            // WHATWG accepts abbreviated, octal and hexadecimal IPv4 addresses.
            // Require the conventional dotted decimal spelling at the launch boundary.
            let literal = raw
                .split_once("://")
                .and_then(|(_, rest)| rest.split([':', '/', '?', '#']).next())
                .and_then(|host| host.parse::<Ipv4Addr>().ok());
            literal == Some(ip)
                && if https {
                    public_ipv4(ip)
                } else {
                    ip.is_loopback()
                }
        }
        Some(Host::Ipv6(ip)) => {
            if https {
                public_ipv6(ip)
            } else {
                ip.is_loopback()
            }
        }
        None => false,
    }
}

fn public_domain(domain: &str) -> bool {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    let Some((_, suffix)) = domain.rsplit_once('.') else {
        return false;
    };
    domain != player::HOST
        && domain.len() <= 253
        && !matches!(
            suffix,
            "arpa"
                | "corp"
                | "example"
                | "home"
                | "internal"
                | "invalid"
                | "lan"
                | "local"
                | "localdomain"
                | "localhost"
                | "onion"
                | "test"
        )
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn public_ipv4(ip: Ipv4Addr) -> bool {
    // Exclude private, local, reserved, multicast and documentation ranges.
    !matches!(
        ip.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 168, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}

fn public_ipv6(ip: Ipv6Addr) -> bool {
    matches!(ip.segments(), [0x2000..=0x3fff, ..])
        && !matches!(
            ip.segments(),
            [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..]
        )
}
