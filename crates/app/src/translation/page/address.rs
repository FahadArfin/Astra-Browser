use model::navigation;
use std::net::{IpAddr, ToSocketAddrs};
use url::{Host, Url};

const WEBSITE_TRANSLATOR: &str = "https://translate.google.com/translate";

pub(super) fn eligible(source: &str) -> Option<Url> {
    if source.len() > 2048 || source.contains(['\\', '?', '#']) {
        return None;
    }
    let address = navigation::storable_url(source)?;
    let Host::Domain(host) = address.host()? else {
        return None;
    };
    if address.as_str() != source
        || address.scheme() != "https"
        || address.port().is_some()
        || !navigation::is_public_host(Host::Domain(host))
        || host.ends_with('.')
        || host.ends_with(".translate.goog")
        || host == "docs.google.com"
        || host.split('.').any(sensitive)
        || !safe_path(address.path())
    {
        return None;
    }
    Some(address)
}

fn safe_path(path: &str) -> bool {
    if path.contains([';', '=', '@', ':']) {
        return false;
    }
    // Permit percent-encoded non-ASCII text while rejecting encoded delimiters,
    // obscured path labels and nested percent escaping.
    for (index, _) in path.match_indices('%') {
        let byte = path
            .get(index + 1..index + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if byte.is_none_or(|byte| byte < 128) {
            return false;
        }
    }
    !path.split('/').any(|part| {
        let lower = part.to_ascii_lowercase();
        sensitive(&lower)
            || (part.len() >= 24
                && part.contains(|c: char| c.is_ascii_digit())
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    })
}

fn sensitive(label: &str) -> bool {
    matches!(
        label,
        "account"
            | "accounts"
            | "admin"
            | "api"
            | "auth"
            | "banking"
            | "billing"
            | "calendar"
            | "cart"
            | "checkout"
            | "corp"
            | "dashboard"
            | "drive"
            | "inbox"
            | "internal"
            | "intranet"
            | "login"
            | "logout"
            | "mail"
            | "oauth"
            | "orders"
            | "outlook"
            | "payment"
            | "payments"
            | "portal"
            | "private"
            | "profile"
            | "reset-password"
            | "session"
            | "share"
            | "sharepoint"
            | "sign-in"
            | "signin"
            | "sso"
            | "token"
            | "translate"
            | "vault"
            | "webmail"
            | "workspace"
    )
}

pub(super) fn destination(address: &Url, target: &str) -> String {
    let mut provider = Url::parse(WEBSITE_TRANSLATOR).expect("fixed website translator address");
    provider
        .query_pairs_mut()
        .append_pair("sl", "auto")
        .append_pair("tl", target)
        .append_pair("u", address.as_str());
    provider.into()
}

pub(super) fn resolves_publicly(host: &str) -> bool {
    // Use the system resolver so local host mappings and split DNS are checked.
    // Failed or mixed public/private answers are ineligible. No socket is opened.
    (host, 443).to_socket_addrs().is_ok_and(|mut answers| {
        answers.next().is_some_and(|entry| public_ip(entry.ip()))
            && answers.all(|entry| public_ip(entry.ip()))
    })
}

fn public_ip(address: IpAddr) -> bool {
    navigation::is_public_host(match address {
        IpAddr::V4(address) => Host::Ipv4(address),
        IpAddr::V6(address) => Host::Ipv6(address),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_screened_public_address_becomes_one_provider_parameter() {
        let address = eligible("https://fr.wikipedia.org/wiki/%C3%89ducation").unwrap();
        let provider = Url::parse(&destination(&address, "en")).unwrap();
        assert_eq!(provider.scheme(), "https");
        assert_eq!(provider.host_str(), Some("translate.google.com"));
        assert_eq!(provider.path(), "/translate");
        assert_eq!(
            provider
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>(),
            [
                ("sl".to_owned(), "auto".to_owned()),
                ("tl".to_owned(), "en".to_owned()),
                ("u".to_owned(), address.as_str().to_owned())
            ],
        );
    }

    #[test]
    fn rejects_internal_and_potentially_sensitive_addresses() {
        for source in [
            "http://example.org/article",
            "https://intranet/article",
            "https://articles.corp/",
            "https://127.1/article",
            "https://[::1]/article",
            "https://example.org:8443/article",
            "https://user:pass@example.org/article",
            "https://example.org/article?key=value",
            "https://example.org/article#key",
            "https://example.org/private/article",
            "https://example.org/%70rivate/article",
            "https://example.org/item;session=secret",
            "https://example.org/a38ec34a-40c0-4903-b2b7-1b1baccf86f9",
            "https://mail.example.org/article",
            "https://example-org.translate.goog/article",
        ] {
            assert!(eligible(source).is_none(), "{source}");
        }
        for address in [
            "127.0.0.1",
            "192.168.1.5",
            "100.64.0.1",
            "fc00::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!public_ip(address.parse().unwrap()), "{address}");
        }
        assert!(public_ip("1.1.1.1".parse().unwrap()));
        assert!(public_ip("2606:4700:4700::1111".parse().unwrap()));
    }
}
