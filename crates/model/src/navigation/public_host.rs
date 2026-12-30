use std::net::{Ipv4Addr, Ipv6Addr};
use url::Host;

/// Reject obvious local or reserved addresses without resolving the host.
pub fn is_public_host(host: Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => public_domain(domain),
        Host::Ipv4(ip) => public_ipv4(ip),
        Host::Ipv6(ip) => public_ipv6(ip),
    }
}

fn public_domain(domain: &str) -> bool {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    let Some((_, suffix)) = domain.rsplit_once('.') else {
        return false;
    };
    domain != crate::player::HOST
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
