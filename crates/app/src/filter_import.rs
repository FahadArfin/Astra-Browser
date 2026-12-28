//! Import domain lists, sinkhole HOSTS entries, and simple ABP and uBlock rules.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::net::IpAddr;
use std::ops::Bound::{Included, Unbounded};
use std::path::Path;
use ui::dialog;
use windows_sys::Win32::Foundation::HWND;

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PROTECTED_HOSTS: usize = 16_384;
const MAX_HOST_BYTES: usize = 253;

#[derive(Default)]
struct Preview {
    hosts: Vec<String>,
    duplicates: usize,
    covered: usize,
    protected: usize,
    unsupported: usize,
    over_limit: usize,
}

#[derive(Default)]
struct Protections<'a> {
    // Reversed ASCII hostnames put parents and descendants next to each other.
    exceptions: BTreeSet<Box<str>>,
    disabled: HashSet<Cow<'a, str>>,
}

fn exception_pattern_host(pattern: &str) -> Option<Cow<'_, str>> {
    let anchored = pattern.strip_prefix("||")?;
    // A literal slash ends the domain even when the remainder matches a path.
    // Keep only the domain so the import can omit any overlapping broader block.
    let domain = match anchored.split_once('/') {
        Some((domain, _)) => domain,
        None => anchored.strip_suffix('^')?,
    };
    domain_host(domain)
}

fn block_host(rule: &str) -> Option<Cow<'_, str>> {
    let host = match rule.strip_prefix("||") {
        Some(host) => host.strip_suffix('^')?,
        None => rule,
    };
    domain_host(host)
}

fn sinkhole_aliases(line: &str) -> Option<impl Iterator<Item = &str>> {
    let (address, aliases) = line.split_once(|character: char| character.is_ascii_whitespace())?;
    if !matches!(address, "0.0.0.0" | "127.0.0.1" | "::" | "::1") {
        return None;
    }
    let aliases = aliases
        .split_once('#')
        .map_or(aliases, |(aliases, _)| aliases);
    Some(aliases.split_ascii_whitespace())
}

fn sinkhole_domain(alias: &str) -> Option<Cow<'_, str>> {
    let host = domain_host(alias)?;
    // Standard loopback aliases can be present in the headers of blocking lists.
    (host != "localhost.localdomain" && !host.ends_with(".localhost")).then_some(host)
}

fn domain_host(host: &str) -> Option<Cow<'_, str>> {
    const IDNA_DOTS: [char; 3] = ['\u{3002}', '\u{ff0e}', '\u{ff61}'];
    if host.len() > MAX_HOST_BYTES * 4 {
        return None;
    }
    let ascii = host.is_ascii();
    if (ascii && host.len() > MAX_HOST_BYTES)
        || !(host.contains('.') || (!ascii && host.contains(IDNA_DOTS)))
        || host.ends_with('.')
        || (!ascii && host.ends_with(IDNA_DOTS))
        || host.bytes().any(|byte| {
            byte.is_ascii() && !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'-')
        })
    {
        return None;
    }
    // Borrow ordinary ASCII hosts. Leave IDNA and possible numeric IP forms
    // to the same parser used by Settings and the engine.
    let last_label = host.rsplit('.').next()?;
    if ascii
        && last_label.as_bytes().first()?.is_ascii_alphabetic()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && !label
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("xn--"))
        })
    {
        return Some(if host.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(host.to_ascii_lowercase())
        } else {
            Cow::Borrowed(host)
        });
    }
    let host = crate::settings::canonical_filter_host(host)?;
    (host.contains('.') && host.parse::<IpAddr>().is_err()).then_some(Cow::Owned(host))
}

fn disabled_host(rule: &str) -> Option<Cow<'_, str>> {
    let (pattern, options) = rule.rsplit_once('$')?;
    // Keep the host out of the import when we cannot preserve the scope of a
    // disabling rule for this pattern.
    if !options
        .split(',')
        .any(|option| option.trim().eq_ignore_ascii_case("badfilter"))
    {
        return None;
    }
    block_host(pattern)
}

fn cosmetic_exception(rule: &str) -> bool {
    rule.split_once('$').is_some_and(|(_, options)| {
        options.split(',').all(|option| {
            matches!(
                option.trim(),
                "elemhide" | "ehide" | "generichide" | "ghide" | "specifichide" | "shide"
            )
        })
    })
}

fn exception_host(rule: &str) -> Option<Cow<'_, str>> {
    let Some((pattern, options)) = rule.split_once('$') else {
        return exception_pattern_host(rule);
    };
    // These qualifiers narrow an exception. Protect the entire host namespace
    // because the native block list has no source, destination or type scopes.
    let scoped = options.split(',').map(str::trim).all(|option| {
        if let Some((name, domains)) = option.split_once('=') {
            return matches!(name, "domain" | "from" | "to" | "denyallow")
                && !domains.trim().is_empty();
        }
        matches!(
            option.strip_prefix('~').unwrap_or(option),
            "script"
                | "image"
                | "stylesheet"
                | "font"
                | "media"
                | "object"
                | "xmlhttprequest"
                | "websocket"
                | "ping"
                | "other"
                | "subdocument"
                | "frame"
                | "css"
                | "xhr"
                | "first-party"
                | "third-party"
                | "1p"
                | "3p"
        )
    });
    if scoped {
        exception_pattern_host(pattern)
    } else {
        None
    }
}

fn reverse_host<'a>(host: &str, buffer: &'a mut [u8]) -> &'a str {
    for (slot, byte) in buffer.iter_mut().zip(host.bytes().rev()) {
        *slot = byte;
    }
    std::str::from_utf8(&buffer[..host.len()]).expect("ASCII filter host")
}

fn list_lines(input: &str) -> impl Iterator<Item = (usize, &str)> {
    input
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .enumerate()
        .filter(|&(_, line)| {
            !line.is_empty()
                && (!line.starts_with('!') || line.starts_with("!#"))
                && !line
                    .strip_prefix('#')
                    .is_some_and(|comment| comment.is_empty() || comment.starts_with([' ', '\t']))
                && !(line.starts_with("[Adblock") && line.ends_with(']'))
        })
}

impl<'a> Protections<'a> {
    fn from_list(input: &'a str) -> Result<Self, String> {
        let mut result = Self::default();
        let mut buffer = [0; MAX_HOST_BYTES];
        for (index, line) in list_lines(input) {
            let number = index + 1;
            if line.starts_with("!#") {
                return Err(format!(
                    "The directive on line {number} requires filter-list processing Astra does not support. Choose a standalone list without conditional directives or includes."
                ));
            }
            if let Some(exception) = line.strip_prefix("@@") {
                // These options affect page cosmetics only and cannot allow network requests.
                if cosmetic_exception(exception) {
                    continue;
                }
                let host = exception_host(exception).ok_or_else(|| {
                    format!(
                        "The allow exception on line {number} cannot be represented safely as a host rule. Astra accepts simple exceptions such as @@||example.com^."
                    )
                })?;
                let key = reverse_host(&host, &mut buffer);
                if !result.exceptions.contains(key) {
                    result.exceptions.insert(Box::from(key));
                }
            } else if let Some(host) = disabled_host(line) {
                result.disabled.insert(host);
            }
            if result.exceptions.len() + result.disabled.len() > MAX_PROTECTED_HOSTS {
                return Err(
                    "This list contains too many distinct allow or disabling rules.".into(),
                );
            }
        }
        Ok(result)
    }

    fn protects(&self, host: &str) -> bool {
        if self.disabled.contains(host) {
            return true;
        }
        if self.exceptions.is_empty() {
            return false;
        }
        let mut buffer = [0; MAX_HOST_BYTES + 1];
        let key = reverse_host(host, &mut buffer);
        if self.exceptions.contains(key)
            || key
                .match_indices('.')
                .any(|(index, _)| self.exceptions.contains(&key[..index]))
        {
            return true;
        }
        buffer[host.len()] = b'.';
        let prefix = std::str::from_utf8(&buffer[..=host.len()]).expect("ASCII filter host");
        self.exceptions
            .range::<str, _>((Included(prefix), Unbounded))
            .next()
            .is_some_and(|exception| exception.starts_with(prefix))
    }
}

fn preview(input: &str, existing: &[String], limit: usize) -> Result<Preview, String> {
    let protections = Protections::from_list(input)?;
    let mut preview = Preview::default();
    let capacity = limit.saturating_sub(existing.len());
    let mut existing: Vec<&str> = existing.iter().map(String::as_str).collect();
    existing.sort_unstable();
    let mut accepted: HashMap<Cow<'_, str>, usize> = HashMap::new();
    for (_, line) in list_lines(input) {
        if line.starts_with("@@") {
            continue;
        }
        let mut aliases = sinkhole_aliases(line).map(Iterator::peekable);
        let from_hosts = aliases
            .as_mut()
            .is_some_and(|aliases| aliases.peek().is_some());
        let candidates = (!from_hosts)
            .then_some(line)
            .into_iter()
            .map(block_host)
            .chain(aliases.into_iter().flatten().map(sinkhole_domain));
        for host in candidates {
            let Some(host) = host else {
                if from_hosts || disabled_host(line).is_none() {
                    preview.unsupported += 1;
                }
                continue;
            };
            let already_listed = |domain: &str| {
                existing.binary_search(&domain).is_ok() || accepted.contains_key(domain)
            };
            if protections.protects(&host) {
                preview.protected += 1;
            } else if already_listed(&host) {
                preview.duplicates += 1;
            } else if host
                .match_indices('.')
                .any(|(dot, _)| already_listed(&host[dot + 1..]))
            {
                preview.covered += 1;
            } else if accepted.len() == capacity {
                preview.over_limit += 1;
            } else {
                accepted.insert(host, accepted.len());
            }
        }
    }
    drop(protections);
    drop(existing);
    preview.hosts.resize_with(accepted.len(), String::new);
    for (host, position) in accepted {
        preview.hosts[position] = host.into_owned();
    }
    Ok(preview)
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|_| "Astra could not open this filter list.")?;
    let metadata = file
        .metadata()
        .map_err(|_| "Astra could not read this filter list.")?;
    if !metadata.is_file() {
        return Err("Choose a regular text file.".into());
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err("Choose a filter list of 8 MiB or smaller.".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Astra could not read this filter list.")?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("Choose a filter list of 8 MiB or smaller.".into());
    }
    Ok(bytes)
}

pub(crate) fn choose(hwnd: HWND, mut existing: Vec<String>, limit: usize) -> Option<Vec<String>> {
    let title = "Import filter list";
    if existing.len() >= limit {
        dialog::info(
            hwnd,
            title,
            "Remove some blocked hosts to make room for an import.",
        );
        return None;
    }
    let path = dialog::open(hwnd, "Open a domain, HOSTS, ABP or uBlock filter list")?;
    let result = read_file(&path).and_then(|bytes| {
        let input = std::str::from_utf8(&bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or(
                "Choose a UTF-8 text file with domains, sinkhole HOSTS entries, or ABP or uBlock rules.",
            )?;
        preview(input, &existing, limit)
    });
    let preview = match result {
        Ok(preview) => preview,
        Err(message) => {
            dialog::info(hwnd, title, &message);
            return None;
        }
    };
    let details = format!(
        "{} entries already listed\n{} entries covered by listed parent domains\n{} entries skipped for this file's allow or disabling rules\n{} unsupported entries\n{} eligible entries beyond the host limit",
        preview.duplicates, preview.covered, preview.protected, preview.unsupported, preview.over_limit,
    );
    if preview.hosts.is_empty() {
        dialog::info(
            hwnd,
            title,
            &format!("No new domain blocks were found. Astra imports plain domains such as example.com, sinkhole entries such as 0.0.0.0 example.com, and rules such as ||example.com^.\n\n{details}"),
        );
        return None;
    }
    let mut review = format!(
        "Add these {} domains to Blocked hosts? Astra blocks page resources from these domains and their subdomains. Choose Save in Settings to apply them.\n\n{details}\n\n",
        preview.hosts.len(),
    );
    review.reserve_exact(preview.hosts.iter().map(|host| host.len() + 1).sum());
    for host in &preview.hosts {
        review.push_str(host);
        review.push('\n');
    }
    if !dialog::confirm(hwnd, "Review imported domain blocks", &review) {
        return None;
    }
    existing.extend(preview.hosts);
    Some(existing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_only_canonical_unqualified_domain_blocks_in_file_order() {
        let list = "\u{feff}[Adblock Plus 2.0]\r\n! selected domains\r\n\
            ||OLD.example^\n||Ads.example^\n||ads.example^\n||a.example^\n||b.example^\n\
            ||target.example^$domain=site.example|~other.example\n||image.example^$image\n\
            ||wild*.example^\n||path.example/ads\n||127.0.0.1^\nsite.example##.ad";
        let result = preview(list, &["old.example".into()], 3).unwrap();
        assert_eq!(result.hosts, ["ads.example", "a.example"]);
        assert_eq!(result.duplicates, 2);
        assert_eq!(result.over_limit, 1);
        assert_eq!(result.unsupported, 6);
    }

    #[test]
    fn honors_protected_namespaces_and_late_disabling_rules() {
        let list = "||example.com^\n||ad.example.com^\n||child.ad.example.com^\n\
            ||badad.example.com^\n||keep.other.test^\n||disabled.test^\n\
            @@||ad.example.com^\n||disabled.test^$badfilter";
        let result = preview(list, &[], 10).unwrap();
        assert_eq!(result.hosts, ["badad.example.com", "keep.other.test"]);
        assert_eq!(result.protected, 4);
    }

    #[test]
    fn protects_only_the_namespace_of_a_domain_anchored_path_exception() {
        let list = "||example.test^\n||allowed.example.test^\n\
            ||child.allowed.example.test^\n||sibling.example.test^\n\
            @@||allowed.example.test/assets/*$script";
        let result = preview(list, &[], 10).unwrap();
        assert_eq!(result.hosts, ["sibling.example.test"]);
        assert_eq!(result.protected, 3);
    }

    #[test]
    fn imports_sinkhole_aliases_but_skips_standard_local_names_and_routed_entries() {
        let list = "127.0.0.1 localhost localhost.localdomain\n\
            0.0.0.0 Ads.example ads2.example # ignored.example\n\
            ::1 blocked.example final.example\n\
            192.0.2.10 routed.example\n@@||blocked.example^";
        let result = preview(list, &[], 10).unwrap();
        assert_eq!(
            result.hosts,
            ["ads.example", "ads2.example", "final.example"]
        );
        assert_eq!(result.protected, 1);
        assert_eq!(result.unsupported, 3);
    }

    #[test]
    fn fails_closed_when_exception_or_directive_requires_a_full_engine() {
        for line in [
            "@@||example.com^$document",
            "@@||example.com*/path",
            "@@||example.com",
            "@@/example/",
            "!#include other.txt",
            "!#if env_chromium",
        ] {
            let result = preview(&format!("||ads.example^\n{line}"), &[], 10);
            assert!(result.is_err(), "{line}");
        }
    }
}
