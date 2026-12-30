//! Omnibox, web navigation and persisted URL policy. Search requires explicit
//! user input. Never resolve an imported or restored URL.

use crate::{State, Tab};
use std::borrow::Cow;
use std::fmt::Write;
use url::Url;

pub mod credentials;
pub use credentials::storable_url;
mod public_host;
pub use public_host::is_public_host;

const PROVIDERS: &[(&str, &str)] = &[
    ("Google", "https://www.google.com/search"),
    ("Bing", "https://www.bing.com/search"),
    ("DuckDuckGo", "https://duckduckgo.com/"),
    ("Brave", "https://search.brave.com/search"),
    ("Ecosia", "https://www.ecosia.org/search"),
];

fn provider(name: &str) -> (&'static str, &'static str) {
    PROVIDERS
        .iter()
        .copied()
        .find(|(key, _)| name.trim().eq_ignore_ascii_case(key))
        .unwrap_or(PROVIDERS[0])
}

fn search_url(text: &str, search: &str) -> Url {
    let mut url = Url::parse(provider(search).1).expect("constant search URL");
    url.query_pairs_mut().append_pair("q", text);
    url
}

/// Search text explicitly selected from a page, even if it resembles a URL.
pub fn search_selection(text: &str, search: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Select text to search for.".into());
    }
    if credentials::sensitive_title(text) {
        return Err("Remove credentials before searching.".into());
    }
    Ok(search_url(text, search).into())
}

fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn authority(s: &str) -> &str {
    s.split(['/', '?', '#']).next().unwrap_or_default()
}

/// Validate and canonicalize an absolute HTTP(S) address without userinfo.
/// Callers importing links may apply further restrictions to query parameters.
pub fn web_url(raw: &str) -> Option<Url> {
    // WHATWG parsing alone accepts repaired forms like https:///example.org
    // and strips embedded newlines. Reject ambiguous spellings first.
    if raw.trim() != raw || raw.contains(unsafe_char) {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let auth = authority(rest);
    if auth.is_empty()
        || auth.ends_with(':')
        || auth.contains(['@', '\\'])
        || auth.contains(char::is_whitespace)
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.host_str()?.trim_matches('.').is_empty()
    {
        return None;
    }
    Some(url)
}

/// Strict gate for destinations supplied by content, profiles and imports.
pub fn allowed(url: &str) -> bool {
    web_url(url).is_some()
}

/// ASCII serialization keeps international domain labels unambiguous in
/// native prompts and preserves non-default ports in site settings.
pub fn origin(url: &str) -> String {
    web_url(url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default()
}

/// Installed site windows start at a trustworthy origin without retaining a page URL.
pub fn site_app_origin(raw: &str) -> Option<String> {
    let url = web_url(raw)?;
    let loopback = match url.host()? {
        url::Host::Domain(host) => host == "localhost",
        url::Host::Ipv4(host) => host.is_loopback(),
        url::Host::Ipv6(host) => host.is_loopback(),
    };
    (url.scheme() == "https" || loopback).then(|| url.origin().ascii_serialization())
}

enum Destination {
    Address(Url),
    Search(Url),
}

fn destination(input: &str, search: &str) -> Result<Destination, String> {
    let text = input.trim();
    if text.is_empty() || text.contains(unsafe_char) {
        return Err("Enter a web address or search on a single line.".into());
    }
    let address = |raw: &str| {
        web_url(raw)
            .map(Destination::Address)
            .ok_or_else(|| "Enter a valid HTTP or HTTPS address without credentials.".to_owned())
    };
    if let Some((scheme, _)) = text.split_once(':') {
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            return address(text);
        }
    }
    let query = || Ok(Destination::Search(search_url(text, search)));
    if let Some(rest) = text.strip_prefix("//") {
        return address(&format!("https://{rest}"));
    }
    let auth = authority(text);
    if auth.contains('\\') {
        return Err("Local paths cannot be opened from the address bar.".into());
    }
    let host = auth.split(':').next().unwrap_or_default();
    if host.contains(char::is_whitespace) {
        return query();
    }
    if auth.contains(':')
        && !auth.ends_with(':')
        && ["site", "filetype", "intitle", "inurl", "before", "after"]
            .iter()
            .any(|op| host.eq_ignore_ascii_case(op))
    {
        // Search operators can also look like opaque custom URLs. Check the
        // operand before forwarding it to a provider, including Paste and Go.
        if let Some((_, operand)) = text.split_once(':') {
            let userinfo = operand.split_whitespace().next().is_some_and(|value| {
                authority(value)
                    .rsplit_once('@')
                    .is_some_and(|(login, _)| login.contains(':'))
            });
            if userinfo || credentials::sensitive_title(operand) {
                return Err("Remove credentials before searching.".into());
            }
        }
        return query();
    }
    if auth.contains('@') {
        return Err("Remove credentials before opening this address.".into());
    }
    if host.eq_ignore_ascii_case("localhost")
        || host.contains(['.', '\u{3002}', '\u{ff0e}', '\u{ff61}'])
        || auth.starts_with('[')
    {
        // A domain followed by a port is an address. A malformed port or a
        // non-web scheme must never fall through and leak into a search.
        return address(&format!("https://{text}"));
    }
    if auth.contains(':') {
        return Err("Only HTTP and HTTPS addresses are supported.".into());
    }
    query()
}

/// Resolve an unambiguous address without turning a search into a website.
pub(super) fn explicit_address(input: &str) -> Option<Url> {
    match destination(input, "").ok()? {
        Destination::Address(url) => Some(url),
        Destination::Search(_) => None,
    }
}

/// Prefer HTTPS for inferred addresses. Explicit HTTP remains available,
/// with no silent HTTP retry on a certificate or connection error.
pub fn resolve(input: &str, search: &str) -> Result<String, String> {
    match destination(input, search)? {
        Destination::Address(url) | Destination::Search(url) => Ok(url.into()),
    }
}

fn secure_or_loopback(url: &Url) -> bool {
    url.scheme() == "https"
        || match url.host() {
            Some(url::Host::Domain(name)) => name == "localhost" || name == "localhost.",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}

/// The engine checks each top-level navigation, including each redirect.
/// Never convert a runtime request into a new GET. It may carry a form body.
pub fn allowed_in_https_only(raw: &str) -> bool {
    web_url(raw).is_some_and(|url| secure_or_loopback(&url))
}

/// Only upgrade before the shell submits an address. URL parsing has already
/// normalized the default port. Preserve other ports, escapes and fragments.
fn prepare_address(url: &mut Url, settings: &crate::Settings) -> Result<(), String> {
    if settings.https_only && !secure_or_loopback(url) {
        url.set_scheme("https")
            .map_err(|_| "This address cannot be opened securely.".to_owned())?;
    }
    Ok(())
}

fn address_bar_target(input: &str, settings: &crate::Settings) -> Result<Destination, String> {
    let mut target = destination(input, &settings.search)?;
    if let Destination::Address(url) = &mut target {
        prepare_address(url, settings)?;
    }
    Ok(target)
}

pub fn resolve_for_settings(input: &str, settings: &crate::Settings) -> Result<String, String> {
    match address_bar_target(input, settings)? {
        Destination::Address(url) | Destination::Search(url) => Ok(url.into()),
    }
}

fn tracking_parameter(field: &str, url: &Url) -> bool {
    let key = field.split('=').next().unwrap_or_default();
    let Some((decoded, _)) = url::form_urlencoded::parse(key.as_bytes()).next() else {
        return false;
    };
    let name = decoded.to_ascii_lowercase();
    name.starts_with("utm_")
        || (name == "si"
            && matches!(
                crate::player::from_site(url.as_str()),
                Some(crate::player::Target::YouTube(_))
            ))
        || matches!(
            name.as_str(),
            "fbclid"
                | "gclid"
                | "dclid"
                | "gbraid"
                | "wbraid"
                | "msclkid"
                | "twclid"
                | "ttclid"
                | "mc_cid"
                | "mc_eid"
                | "igshid"
                | "yclid"
                | "_hsenc"
                | "_hsmi"
        )
}

/// Copy an eligible HTTP(S) URL with known trackers removed. Preserve query
/// order, duplicates, bare flags, escaping and fragments.
/// Never run this on an actual navigation or persisted session.
pub fn clean(url: &str) -> String {
    let Some(mut parsed) = storable_url(url) else {
        return String::new();
    };
    if let Some(query) = parsed.query() {
        let kept = query
            .split('&')
            .filter(|p| !tracking_parameter(p, &parsed))
            .collect::<Vec<_>>();
        let query = (!kept.is_empty()).then(|| kept.join("&"));
        parsed.set_query(query.as_deref());
    }
    parsed.into()
}

/// Link to the selected text while preserving the page's ordinary anchor.
pub fn text_fragment(url: &str, selection: &str) -> Option<String> {
    let mut url = storable_url(url)?;
    let selection = selection.trim();
    let mut lines = selection.split(['\r', '\n', '\u{2028}', '\u{2029}']);
    let start = lines.next()?;
    let end = lines.next_back();
    let anchor = url.fragment().unwrap_or_default();
    let anchor = anchor
        .split_once(":~:")
        .map_or(anchor, |(anchor, _)| anchor);
    let mut fragment = format!("{anchor}:~:text=");
    append_fragment_text(&mut fragment, start)?;
    // Each term must match within a single block. A range can span blocks.
    if let Some(end) = end {
        fragment.push(',');
        append_fragment_text(&mut fragment, end)?;
    }
    url.set_fragment(Some(&fragment));
    Some(url.into())
}

fn append_fragment_text(fragment: &mut String, text: &str) -> Option<()> {
    let text = text.trim();
    if text.is_empty()
        || text.len() > 1024
        || text
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return None;
    }
    for (index, word) in text.split_whitespace().enumerate() {
        if index != 0 {
            fragment.push_str("%20");
        }
        for byte in word.bytes() {
            // A literal dash, comma or ampersand can alter directive syntax.
            if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~') {
                fragment.push(char::from(byte));
            } else {
                write!(fragment, "%{byte:02X}").expect("writing to a String succeeds");
            }
        }
    }
    Some(())
}

const MAX_LABEL_CHARS: usize = 512;

fn label(text: &str) -> String {
    text.chars()
        .filter(|c| !unsafe_char(*c))
        .take(MAX_LABEL_CHARS)
        .collect()
}

fn sanitize_label(text: &mut String) {
    // Reuse valid profile labels. Rebuild changed labels so a very large
    // input does not keep its original buffer after being truncated.
    let mut chars = text.chars();
    if chars.by_ref().take(MAX_LABEL_CHARS).any(unsafe_char) || chars.next().is_some() {
        *text = label(text);
    }
}

fn suggestion_text(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        Cow::Borrowed(text)
    } else {
        // Keep contextual Unicode casing and multi-character expansions.
        Cow::Owned(text.to_lowercase())
    }
}

fn starts_with_query(text: &str, needle: &str) -> bool {
    text.as_bytes()
        .get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle.as_bytes()))
}

fn contains_query(text: &str, needle: &str, scratch: &mut String) -> bool {
    if text.len() < needle.len() {
        return false;
    }
    if !needle.is_ascii() || !text.bytes().any(|byte| byte.is_ascii_uppercase()) || !text.is_ascii()
    {
        return text.contains(needle);
    }
    // Overlap chunks so a match straddling a boundary is still found.
    const CHUNK: usize = 4096;
    (0..=text.len() - needle.len()).step_by(CHUNK).any(|start| {
        let end = (start + CHUNK + needle.len().saturating_sub(1)).min(text.len());
        scratch.clear();
        scratch.push_str(&text[start..end]);
        scratch.make_ascii_lowercase();
        scratch.contains(needle)
    })
}

fn starts_at_word(text: &str, needle: &str) -> bool {
    let mut boundary = true;
    for (index, character) in text.char_indices() {
        let word = character.is_alphanumeric();
        if boundary && word && starts_with_query(&text[index..], needle) {
            return true;
        }
        boundary = !word;
    }
    false
}

const ADDRESS_PREFIX: u8 = 5;
const TITLE_PREFIX: u8 = 4;

fn text_quality(
    title: &str,
    address: &str,
    needle: &str,
    multiword: bool,
    can_rank: impl Fn(u8) -> bool,
    scratch: &mut String,
) -> Option<u8> {
    if !can_rank(TITLE_PREFIX) {
        return None;
    }
    let title = suggestion_text(title);
    if starts_with_query(&title, needle) {
        Some(TITLE_PREFIX)
    } else if can_rank(3) && starts_at_word(&title, needle) {
        Some(3)
    } else if can_rank(2)
        && (contains_query(&title, needle, scratch) || contains_query(address, needle, scratch))
    {
        Some(2)
    } else if multiword
        && can_rank(1)
        && needle.split_whitespace().all(|word| {
            contains_query(&title, word, scratch) || contains_query(address, word, scratch)
        })
    {
        Some(1)
    } else {
        None
    }
}

fn recent_query(url: &str) -> Option<Cow<'_, str>> {
    const MAX_ENCODED_QUERY: usize = 6 * 1024;
    let query = PROVIDERS
        .iter()
        .find_map(|(_, endpoint)| url.strip_prefix(endpoint)?.strip_prefix('?'))?;
    // Bound decoding for imported history and exclude alternate search modes,
    // extra parameters and fragments from query recall.
    if !query.starts_with("q=")
        || query.len() > "q=".len() + MAX_ENCODED_QUERY
        || query.contains(['&', '#'])
    {
        return None;
    }
    let (_, text) = url::form_urlencoded::parse(query.as_bytes()).next()?;
    (!text.trim().is_empty() && !text.contains(unsafe_char)).then_some(text)
}

struct Suggestion<'a> {
    rank: (u8, u8, i64),
    source: &'static str,
    title: Cow<'a, str>,
    url: Url,
}

impl Suggestion<'_> {
    fn into_row(self) -> (String, String) {
        let title = if self.title.trim().is_empty() {
            self.url.as_str()
        } else {
            &self.title
        };
        (
            format!("{} · {}", self.source, label(title)),
            self.url.into(),
        )
    }
}

pub fn typed_destination(input: &str, settings: &crate::Settings) -> Option<(String, String)> {
    let target = address_bar_target(input, settings).ok()?;
    let (title, url) = destination_row(input, settings, target);
    Some((title, url.into()))
}

fn destination_row(input: &str, settings: &crate::Settings, target: Destination) -> (String, Url) {
    let (title, url) = match target {
        Destination::Search(url) => (
            format!("Search {} · {}", provider(&settings.search).0, label(input)),
            url,
        ),
        Destination::Address(url) => (format!("Go to · {}", label(url.as_str())), url),
    };
    (title, url)
}

/// Rank locally without sending keystrokes to providers. Limit the working
/// set as well as the result so common prefixes don't copy an entire history.
pub fn suggestions<'a>(input: &str, state: &'a State) -> Vec<(String, String)> {
    const LIMIT: usize = 8;
    let input = input.trim();
    let needle = input.to_lowercase();
    let multiword = needle.split_whitespace().nth(1).is_some();
    let target = address_bar_target(input, &state.settings).ok();
    let search_endpoint =
        matches!(&target, Some(Destination::Search(_))).then(|| provider(&state.settings.search).1);
    let mut best: Vec<Suggestion<'a>> = Vec::with_capacity(LIMIT + 1);
    let mut scratch = String::new();
    let mut consider = |title: &'a str, url: &'a str, source: &'static str, priority, timestamp| {
        let can_rank = |quality| {
            best.get(LIMIT - 1)
                .is_none_or(|item| (quality, priority, timestamp) > item.rank)
        };
        // A tie keeps the earlier result. A lower match tier can also be
        // skipped once all available slots have stronger scores.
        if url.is_empty() || !can_rank(if needle.is_empty() { 0 } else { ADDRESS_PREFIX }) {
            return;
        }
        let mut quality = if needle.is_empty() {
            Some(0)
        } else {
            let address_text = suggestion_text(url);
            let address = address_text
                .split_once("://")
                .map_or(address_text.as_ref(), |(_, address)| address);
            if starts_with_query(&address_text, &needle)
                || starts_with_query(address, &needle)
                || (starts_with_query(address, "www.") && starts_with_query(&address[4..], &needle))
            {
                Some(ADDRESS_PREFIX)
            } else {
                text_quality(
                    title,
                    &address_text,
                    &needle,
                    multiword,
                    can_rank,
                    &mut scratch,
                )
            }
        };
        let mut title = Cow::Borrowed(title);
        let mut source = source;
        let recent_match = search_endpoint
            .filter(|_| {
                source == "History" && quality != Some(ADDRESS_PREFIX) && can_rank(TITLE_PREFIX)
            })
            .and_then(|endpoint| {
                let query = recent_query(url)?;
                let rank = text_quality(&query, "", &needle, multiword, can_rank, &mut scratch)?;
                quality
                    .is_none_or(|page_rank| rank >= page_rank)
                    .then_some((endpoint, query, rank))
            });
        let recent_endpoint = recent_match.map(|(endpoint, query, rank)| {
            quality = Some(rank);
            source = "Recent search";
            title = query;
            endpoint
        });
        let Some(quality) = quality else { return };
        let rank = (quality, priority, timestamp);
        let position = best.partition_point(|item| item.rank >= rank);
        if position >= LIMIT {
            return;
        }
        // Most stored URLs are already canonical. A repeated hit that cannot
        // replace its row needs no URL allocation or parsing.
        if recent_endpoint.is_none() && best[..position].iter().any(|item| item.url.as_str() == url)
        {
            return;
        }
        let Some(mut parsed) = storable_url(url) else {
            return;
        };
        if let Some(endpoint) = recent_endpoint {
            parsed = Url::parse(endpoint).expect("constant search URL");
            parsed.query_pairs_mut().append_pair("q", &title);
        } else if prepare_address(&mut parsed, &state.settings).is_err() {
            return;
        }
        if let Some(previous) = best.iter().position(|item| item.url == parsed) {
            if previous < position {
                return;
            }
            best.remove(previous);
        }
        best.insert(
            position,
            Suggestion {
                rank,
                source,
                title,
                url: parsed,
            },
        );
        best.truncate(LIMIT);
    };
    for tab in state.session.windows.iter().flat_map(|w| &w.tabs) {
        consider(&tab.title, &tab.url, "Open tab", 3, 0);
    }
    for link in &state.bookmarks {
        consider(&link.title, &link.url, "Bookmark", 2, link.timestamp);
    }
    for link in state.history.iter().rev() {
        consider(
            &link.title,
            &link.url,
            "History",
            if needle.is_empty() { 4 } else { 1 },
            link.timestamp,
        );
    }
    let fallback = target.and_then(|target| {
        let url = match &target {
            Destination::Search(url) | Destination::Address(url) => url,
        };
        (!best.iter().any(|item| &item.url == url)).then_some(target)
    });
    if fallback.is_some() {
        best.truncate(LIMIT - 1);
    }
    let mut results: Vec<_> = best.into_iter().map(Suggestion::into_row).collect();
    if let Some(target) = fallback {
        let (title, url) = destination_row(input, &state.settings, target);
        results.push((title, url.into()));
    }
    results
}

fn canonicalize(raw: &mut String) -> bool {
    if let Some(url) = storable_url(raw) {
        *raw = url.into();
        true
    } else {
        false
    }
}

fn sanitize_tab(tab: &mut Tab) -> bool {
    sanitize_label(&mut tab.title);
    sanitize_label(&mut tab.workspace);
    // Internal pages are restored by exact name only, never by scheme.
    if tab.url == crate::SETTINGS_URL {
        tab.title = "Settings".into();
        tab.loading = false;
        tab.sleeping = false;
        tab.discarded = false;
        tab.failed = false;
        tab.audio = false;
        tab.scroll = 0;
        return true;
    }
    // The native start page is represented by an empty address.
    tab.url.is_empty() || canonicalize(&mut tab.url)
}

pub(crate) fn sanitize_saved_group(group: &mut crate::SavedGroup) -> bool {
    sanitize_label(&mut group.name);
    sanitize_label(&mut group.color);
    let (mut read, mut kept, mut active) = (0, 0, 0);
    group.tabs.retain_mut(|tab| {
        let valid = sanitize_tab(tab);
        if valid {
            if read == group.active {
                active = kept;
            }
            kept += 1;
        }
        read += 1;
        valid
    });
    group.active = active;
    group.source_group != 0 && !group.tabs.is_empty()
}

/// Validate all restore paths, including stacks that are only read on undo.
pub fn sanitize(state: &mut State) {
    let settings = &mut state.settings;
    if !(0.25..=5.0).contains(&settings.default_zoom) {
        settings.default_zoom = 1.0;
    }
    if !matches!(
        settings.new_tab_background.as_str(),
        "auto" | "night" | "dawn" | "plain"
    ) {
        settings.new_tab_background = "auto".into();
    }
    settings.search = provider(&settings.search).0.to_owned();
    if !canonicalize(&mut settings.home) {
        settings.home.clear();
    }
    let valid_origin = |key: &str| !key.is_empty() && origin(key) == key;
    settings
        .zoom
        .retain(|k, v| valid_origin(k) && (0.25..=5.0).contains(&*v));
    settings.blocked_screen_share.retain(|k| valid_origin(k));
    settings
        .compatibility_sites
        .retain(|k| valid_origin(k) && !k.contains('*'));
    settings
        .popup_exceptions
        .retain(|k| valid_origin(k) && !k.contains('*'));
    settings.muted_sites.retain(|k| valid_origin(k));
    for entry in &mut state.inventory {
        entry.retain(|c| !unsafe_char(c));
    }
    // Bookmark folder paths are opaque identifiers shared with the import
    // adapter. Sanitizing them here would merge distinct folders.
    for links in [&mut state.bookmarks, &mut state.history] {
        links.retain_mut(|link| {
            sanitize_label(&mut link.title);
            canonicalize(&mut link.url)
        });
    }
    let session = &mut state.session;
    for window in session
        .windows
        .iter_mut()
        .chain(&mut session.closed_windows)
    {
        sanitize_label(&mut window.workspace);
        window.tabs.retain_mut(sanitize_tab);
        for group in &mut window.groups {
            sanitize_label(&mut group.name);
            sanitize_label(&mut group.color);
        }
    }
    // Removing the final unsafe tab should leave a live window usable.
    // Use the native start page without fetching anything on the network.
    for window in &mut session.windows {
        if window.tabs.is_empty() {
            window.tabs.push(Tab {
                workspace: window.workspace.clone(),
                ..Tab::default()
            });
        }
    }
    session.closed_windows.retain(|w| !w.tabs.is_empty());
    session.closed.retain_mut(sanitize_tab);
    session.saved_groups.retain_mut(sanitize_saved_group);
    session.normalize();
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_local_new_tab_backgrounds_survive_restore() {
        let mut state = crate::State::default();
        assert_eq!(state.settings.new_tab_background, "auto");
        for choice in [
            "auto",
            "night",
            "dawn",
            "plain",
            "https://example.org/test",
            "",
        ] {
            state.settings.new_tab_background = choice.into();
            super::sanitize(&mut state);
            assert_eq!(
                state.settings.new_tab_background,
                match choice {
                    "night" | "dawn" | "plain" => choice,
                    _ => "auto",
                }
            );
        }
    }

    #[test]
    fn default_zoom_is_overridden_per_origin_and_reset_returns_to_default() {
        use crate::Action;
        let mut state = crate::State::default();
        let origin = "https://example.org";
        let s = &mut state.settings;
        s.default_zoom = 1.25;
        s.adjust_zoom(origin.into(), Action::ZoomIn);
        assert!((s.page_zoom(origin) - 1.375).abs() < 1e-9);
        assert_eq!(s.page_zoom("https://example.net"), 1.25);
        s.default_zoom = 1.5;
        s.adjust_zoom(origin.into(), Action::ZoomReset);
        assert!(!s.zoom.contains_key(origin));
        assert_eq!(s.page_zoom(origin), 1.5);
        s.default_zoom = 7.0;
        super::sanitize(&mut state);
        assert_eq!(state.settings.default_zoom, 1.);
    }

    #[test]
    fn compatibility_mode_round_trips_and_only_matches_the_exact_origin() {
        let mut state = State::default();
        state.settings.compatibility_sites = [
            "https://xn--bcher-kva.example:8443",
            "https://example.org",
            "https://example.org/path",
            "https://*.example.org",
            "http://user:secret@example.org",
            "",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        sanitize(&mut state);
        assert_eq!(state.settings.compatibility_sites.len(), 2);
        let serialized = serde_json::to_string(&state.settings).unwrap();
        let settings: crate::Settings = serde_json::from_str(&serialized).unwrap();
        assert!(settings.compatibility_mode("HTTPS://Bücher.example:8443/stream?test=1#chat"));
        assert!(settings.compatibility_mode("https://EXAMPLE.org:443/other"));
        for other in [
            "http://example.org/",
            "https://sub.example.org/",
            "https://example.org./",
            "https://user:secret@example.org/",
            "https://bücher.example/",
            "https://bücher.example:8444/",
            "file:///private",
            "",
        ] {
            assert!(!settings.compatibility_mode(other), "{other:?}");
        }
        let old: crate::Settings = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert!(old.compatibility_sites.is_empty());
    }

    use super::*;
    use crate::{Link, Window};

    #[test]
    fn strict_navigation_upgrades_only_addresses_and_keeps_restored_urls_intact() {
        let mut state = State::default();
        let http = "http://example.org:8080/a%20b?key=x&key=y#frag";
        let https = "https://example.org:8080/a%20b?key=x&key=y#frag";
        assert_eq!(resolve_for_settings(http, &state.settings).unwrap(), http);
        state.settings.https_only = true;
        assert_eq!(resolve_for_settings(http, &state.settings).unwrap(), https);
        assert_eq!(
            resolve_for_settings("listen live", &state.settings).unwrap(),
            resolve("listen live", &state.settings.search).unwrap()
        );
        assert!(!allowed_in_https_only(http));
        assert!(allowed_in_https_only(https));
        state.history.push(link(http, 1));
        let rows = suggestions(http, &state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, https);
        assert_eq!(state.history[0].url, http);
    }

    #[test]
    fn strict_navigation_only_exempts_explicit_loopback_http() {
        let settings = crate::Settings {
            https_only: true,
            ..Default::default()
        };
        for local in [
            "http://localhost:3000/",
            "http://localhost./",
            "http://127.0.0.2/",
            "http://[::1]:8080/",
        ] {
            assert!(allowed_in_https_only(local));
            assert_eq!(resolve_for_settings(local, &settings).unwrap(), local);
        }
        for insecure in [
            "http://localhost.example.org/",
            "http://localhost@example.org/",
            "http://192.168.0.1/",
            "http://[::]/",
            "http://example.org/?next=https://localhost/",
            "file:///local",
            "",
        ] {
            assert!(!allowed_in_https_only(insecure));
        }
    }

    #[test]
    fn infer_https_but_honor_an_explicit_scheme() {
        for (input, canonical) in [
            (" Example.org ", "https://example.org/"),
            ("Example.org:8443/a b", "https://example.org:8443/a%20b"),
            ("//example.org?q=hello", "https://example.org/?q=hello"),
            ("localhost:3000", "https://localhost:3000/"),
            ("[::1]:8443", "https://[::1]:8443/"),
            ("HTTP://127.0.0.1:80", "http://127.0.0.1/"),
            ("bücher.example", "https://xn--bcher-kva.example/"),
        ] {
            assert_eq!(resolve(input, "Bing").unwrap(), canonical);
            assert!(allowed(canonical));
        }
        assert!(!allowed("example.org"));
        assert_eq!(
            origin("https://bücher.example:8443/a?q#b"),
            "https://xn--bcher-kva.example:8443"
        );
    }

    #[test]
    fn invalid_or_sensitive_addresses_never_fall_back_to_search() {
        for input in [
            "",
            "javascript:alert(1)",
            "JaVaScRiPt: void 0",
            "data:text/html,abc",
            "custom.app://path",
            "file:///C:/private",
            "about:blank",
            "mailto:name@example.org",
            "blob:https://example.org/id",
            "C:\\private",
            "\\\\host\\share",
            "https:/invalid",
            "https:///host",
            "https://",
            "http://localhost:70000",
            "https://user:secret@example.org",
            "http://@example.org",
            "user:secret@example.org",
            "https://example.org\\@other.org",
            "https://exa\nmple.org",
            "https://exa\u{202e}mple.org",
        ] {
            assert!(!allowed(input));
            assert!(resolve(input, "Google").is_err(), "{input:?}");
            assert!(origin(input).is_empty());
            assert!(clean(input).is_empty());
        }
    }

    #[test]
    fn provider_urls_are_fixed_and_search_has_one_encoded_parameter() {
        for (search, expected) in [
            ("DuckDuckGo", "duckduckgo.com"),
            ("BING", "www.bing.com"),
            ("Brave", "search.brave.com"),
            ("Ecosia", "www.ecosia.org"),
            ("https://unexpected.example/", "www.google.com"),
        ] {
            let text = "site:example.org café + tea &x=1 #你好";
            let parsed = Url::parse(&resolve(text, search).unwrap()).unwrap();
            assert_eq!(parsed.host_str(), Some(expected));
            assert_eq!(parsed.query_pairs().count(), 1);
            let (key, value) = parsed.query_pairs().next().unwrap();
            assert_eq!(key, "q");
            assert_eq!(value, text);
            assert!(parsed.fragment().is_none());
        }
    }

    #[test]
    fn selection_search_treats_web_addresses_and_multiline_selections_as_queries() {
        for selection in ["https://example.org/page?a=b&x=y#part", "café + tea\n你好"] {
            let parsed = Url::parse(&search_selection(selection, "Brave").unwrap()).unwrap();
            assert_eq!(parsed.host_str(), Some("search.brave.com"));
            assert_eq!(parsed.query_pairs().count(), 1);
            let (key, value) = parsed.query_pairs().next().unwrap();
            assert_eq!(key, "q");
            assert_eq!(value, selection);
            assert!(parsed.fragment().is_none());
        }
        assert!(search_selection(" \n ", "Brave").is_err());
        assert!(search_selection("https://user:secret@example.org", "Brave").is_err());
    }

    #[test]
    fn highlighted_text_links_preserve_page_identity_and_escape_directive_syntax() {
        assert_eq!(
            text_fragment(
                "https://example.org/page?mode=a%2Fb#intro:~:text=old",
                "  café-tea, \tA&B #50%  ",
            )
            .as_deref(),
            Some("https://example.org/page?mode=a%2Fb#intro:~:text=caf%C3%A9%2Dtea%2C%20A%26B%20%2350%25")
        );
        assert_eq!(
            text_fragment(
                "https://example.org/",
                "A first block\r\n\r\nThe last block"
            )
            .as_deref(),
            Some("https://example.org/#:~:text=A%20first%20block,The%20last%20block")
        );
    }

    #[test]
    fn highlighted_text_links_require_shareable_pages_and_nonempty_text() {
        assert!(text_fragment("https://example.org/", " \r\n ").is_none());
        assert!(text_fragment("https://example.org/?token=secret", "quote").is_none());
        assert!(text_fragment("file:///example.html", "quote").is_none());
    }

    #[test]
    fn clean_does_not_reencode_kept_fields() {
        let url = "https://example.org/p?x=%2f%20&UTM_source=ads&flag&x=+&%66bclid=t#part";
        assert_eq!(clean(url), "https://example.org/p?x=%2f%20&flag&x=+#part");
        assert_eq!(
            clean("https://example.org/?gclid=1#x"),
            "https://example.org/#x"
        );
        assert_eq!(
            clean("https://example.org/?ref=abc"),
            "https://example.org/?ref=abc"
        );
    }

    #[test]
    fn clean_removes_youtube_share_tracking_without_changing_playback_options() {
        assert_eq!(
            clean("https://www.youtube.com/watch?v=8aGhZQkoFbQ&%73i=fixture&t=4&list=PL42#part"),
            "https://www.youtube.com/watch?v=8aGhZQkoFbQ&t=4&list=PL42#part"
        );
        assert_eq!(
            clean("https://youtu.be/8aGhZQkoFbQ?si=fixture&t=4"),
            "https://youtu.be/8aGhZQkoFbQ?t=4"
        );
        assert_eq!(
            clean("https://www.youtube.com.example.org/watch?v=8aGhZQkoFbQ&si=value"),
            "https://www.youtube.com.example.org/watch?v=8aGhZQkoFbQ&si=value"
        );
    }

    #[test]
    fn clean_rejects_signed_links() {
        assert!(clean("https://example.org/download?signature=fixture&utm_source=ads").is_empty());
    }

    fn tab(url: &str) -> Tab {
        Tab {
            id: 2,
            url: url.into(),
            title: "Page\u{202e}\0".into(),
            ..Tab::default()
        }
    }

    fn link(url: &str, timestamp: i64) -> Link {
        Link {
            url: url.into(),
            timestamp,
            ..Link::default()
        }
    }

    #[test]
    fn local_results_are_ranked_bounded_and_deduplicated() {
        let mut state = State::default();
        state.session.windows.push(Window {
            tabs: vec![tab("https://www.example.org")],
            ..Window::default()
        });
        state.bookmarks.push(link("https://example.com/", 1));
        state.history.push(link("https://www.EXAMPLE.org/", 50));
        state.history.push(link("file:///example", 99));
        for n in 1..15 {
            state
                .history
                .push(link(&format!("https://example.org/{n}"), n));
        }
        let rows = suggestions("exa", &state);
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].0, "Open tab · Page");
        assert_eq!(rows[1].1, "https://example.com/");
        assert_eq!(rows[2].1, "https://example.org/14");
        assert_eq!(rows[7].1, resolve("exa", "Google").unwrap());
        assert_eq!(suggestions("", &state)[0].1, "https://www.example.org/");
    }

    #[test]
    fn suggestions_keep_unicode_lowercase_expansions_and_context() {
        let mut state = State::default();
        state.history.extend([
            Link {
                title: "İstanbul".into(),
                ..link("https://example.org/istanbul", 1)
            },
            Link {
                title: "ΟΣ".into(),
                ..link("https://example.org/final-sigma", 2)
            },
            Link {
                title: "ΟΣΑ".into(),
                ..link("https://example.org/medial-sigma", 3)
            },
            link("https://example.org/Kelvin", 4),
        ]);

        assert_eq!(
            suggestions(" i\u{307}st ", &state)[0].0,
            "History · İstanbul"
        );
        let rows = suggestions("ος", &state);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, "https://example.org/final-sigma");
        assert_eq!(
            suggestions("KELVIN", &state)[0].1,
            "https://example.org/%E2%84%AAelvin"
        );
    }

    #[test]
    fn suggestions_rank_long_ascii_urls_without_discarding_better_matches() {
        let mut state = State::default();
        let path = "x".repeat(8192);
        let substring_url = format!("https://example.org/{path}/NeEdLe");
        state
            .history
            .push(link(&format!("HTTPS://WWW.Needle.Example/{path}"), 0));
        state.history.push(link(&substring_url, 50));
        for timestamp in 1..=8 {
            state.history.push(Link {
                title: format!("nEeDlE {timestamp}"),
                ..link(&format!("https://example.org/{timestamp}"), timestamp)
            });
        }

        let rows = suggestions(" NEEdlE ", &state);
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].1, format!("https://www.needle.example/{path}"));
        assert_eq!(rows[1].1, "https://example.org/8");
        assert_eq!(suggestions("xx/nEEd", &state)[0].1, substring_url);
    }

    #[test]
    fn suggestions_recall_local_queries_through_the_configured_provider_once() {
        let mut state = State::default();
        state.settings.search = "Bing".into();
        let query = "Café reopen tabs";
        let target = resolve(query, "Bing").unwrap();
        state.history.extend([
            link(&resolve(query, "Google").unwrap(), 2),
            link(&resolve(query, "DuckDuckGo").unwrap(), 1),
        ]);

        let rows = suggestions("café re", &state);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "Recent search · Café reopen tabs");
        assert_eq!(rows[0].1, target);
        assert_eq!(rows[1].1, resolve("café re", "Bing").unwrap());
        assert_eq!(suggestions(query, &state), vec![rows[0].clone()]);
    }

    #[test]
    fn suggestions_recall_queries_from_plain_search_urls_only() {
        let mut state = State::default();
        state.history.extend([
            link("https://www.google.com/search?q=park+trail", 1),
            link("https://www.google.com/search?q=park+map&tbm=isch", 2),
            link("https://www.google.com/search?q=park+%0Atrail", 3),
            link("https://www.google.com.example.org/search?q=park+map", 4),
            link("https://www.google.com/search?q=park+map#part", 5),
        ]);

        let rows = suggestions("park", &state);
        let mut recent = rows
            .iter()
            .filter(|(title, _)| title.starts_with("Recent search"));
        assert_eq!(recent.next(), Some(&rows[0]));
        assert_eq!(rows[0].0, "Recent search · park trail");
        assert!(recent.next().is_none());
        assert!(suggestions("www.google.com/search", &state)
            .iter()
            .all(|(title, _)| !title.starts_with("Recent search")));
    }

    #[test]
    fn suggestions_match_all_keywords_across_the_title_and_url() {
        let mut state = State::default();
        state.bookmarks.push(Link {
            title: "Browser Memory".into(),
            ..link("https://example.org/session/recovery", 2)
        });
        state.history.push(Link {
            title: "Guide to Memory Recovery".into(),
            ..link("https://example.com/guide", 1)
        });
        state.history.push(link("https://example.net/recovery", 3));

        let rows = suggestions("memory recovery", &state);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].1, "https://example.com/guide");
        assert_eq!(rows[1].1, "https://example.org/session/recovery");
    }

    #[test]
    fn ascii_substring_matching_keeps_matches_over_chunk_boundaries() {
        let mut scratch = String::new();
        let text = "x".repeat(4094) + "Needle" + &"x".repeat(32768);

        assert!(contains_query(&text, "needle", &mut scratch));
        assert!(!contains_query(&text, "other", &mut scratch));
        assert!(scratch.capacity() < text.len());
    }

    #[test]
    fn blocked_last_tab_restores_a_native_start_page_and_keeps_folder_identity() {
        let mut state = State::default();
        let blocked = Window {
            workspace: "Work".into(),
            tabs: vec![tab("file:///local")],
            ..Window::default()
        };
        state.session.windows.push(blocked.clone());
        state.session.closed_windows.push(blocked);
        let path = "a".repeat(511) + r"\/b/c";
        state.bookmark_folders.push(path.clone());
        state.bookmarks.push(Link {
            folder: path.clone(),
            ..link("https://example.org", 1)
        });
        sanitize(&mut state);
        let active = state.session.windows[0].active_tab().unwrap();
        assert!(active.url.is_empty());
        assert_ne!(active.id, 0);
        assert!(state.session.closed_windows.is_empty());
        assert_eq!(state.bookmark_folders[0], path);
        assert_eq!(state.bookmarks[0].folder, path);
    }

    #[test]
    fn startup_validates_live_and_undo_destinations_without_searching() {
        let mut state = State::default();
        let bad = "data:text/html,blocked";
        let window = Window {
            id: 1,
            active: 2,
            tabs: vec![tab(bad), tab("https://EXAMPLE.org")],
            ..Window::default()
        };
        state.session.windows.push(window.clone());
        state.session.closed_windows.push(window);
        state.session.closed = vec![tab(bad), tab("")];
        state.settings.home = "search me".into();
        state
            .settings
            .zoom
            .insert("https://example.org".into(), 1.25);
        state
            .settings
            .zoom
            .insert("https://example.org/page".into(), 2.0);
        state.settings.muted_sites.insert(bad.into());
        state.bookmarks.push(link(bad, 0));
        state.history.push(link("example.org", 1));
        sanitize(&mut state);
        assert!(state.history.is_empty() && state.bookmarks.is_empty());
        assert!(state.settings.home.is_empty());
        assert_eq!(state.settings.zoom.len(), 1);
        assert!(state.settings.muted_sites.is_empty());
        assert_eq!(state.session.closed.len(), 1);
        assert!(state.session.closed[0].url.is_empty());
        for window in [&state.session.windows[0], &state.session.closed_windows[0]] {
            assert_eq!(window.tabs.len(), 1);
            assert_eq!(window.tabs[0].url, "https://example.org/");
            assert_eq!(window.tabs[0].title, "Page");
            assert_eq!(window.active, window.tabs[0].id);
        }
    }
}
