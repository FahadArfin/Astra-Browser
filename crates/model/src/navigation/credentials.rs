//! Credential policy shared by URL recall, profile snapshots and migration.
//! Active navigations must keep their original URL, including sign-in redirects.
use std::{borrow::Cow, sync::OnceLock};
use url::{form_urlencoded, Url};

/// Keep credential-bearing destinations out of history, imports and suggestions.
pub fn storable_url(value: &str) -> Option<Url> {
    let url = super::web_url(value)?;
    (!has_secrets(&url, MAX_REDIRECTS)).then_some(url)
}

const MAX_REDIRECTS: usize = 3;

fn has_secrets(url: &Url, depth: usize) -> bool {
    has_userinfo(url)
        || credential_route(url.path())
        || secret_path(url.path(), depth)
        || url.query().is_some_and(|query| secret_query(query, depth))
        || url
            .fragment()
            .is_some_and(|fragment| secret_fragment(fragment, depth))
}

pub fn needs_review(value: &str) -> bool {
    value.contains(['@', '?', '#', ';', '%', '\\']) || value.contains("/.") || route_segments(value)
}

/// A redirect can change the address before replacing a sensitive title.
/// Shared storage pages must check both fields before skipping a copy.
pub fn record_needs_review(url: &str, title: &str) -> bool {
    needs_review(url) || title_needs_review(title)
}

fn title_needs_review(title: &str) -> bool {
    title.contains('=')
        || title.contains("://")
        || title.contains("eyJ")
        || (title.trim_start().starts_with(['{', '[']) && title.contains(':'))
}

pub fn sensitive_title(title: &str) -> bool {
    if !title_needs_review(title) {
        return false;
    }
    // Check structured callback data before splitting the title into words.
    secret_json_keys(title)
        || title.split_whitespace().any(|word| {
            let part = word.trim_matches(['"', '\'', '(', ')', '<', '>', ',']);
            if part.contains("://") {
                if let Ok(url) = Url::parse(part) {
                    return has_secrets(&url, MAX_REDIRECTS);
                }
            }
            compact_token(part) || (part.contains('=') && secret_fragment(part, MAX_REDIRECTS))
        })
}

/// Scrub a detached copy for undo or persistence. Never mutate a live navigation.
pub fn redact_archived_tab(tab: &mut crate::Tab) {
    if redact_url(&mut tab.url) {
        tab.title.clear();
        tab.scroll = 0;
    } else if sensitive_title(&tab.title) {
        tab.title.clear();
    }
}

/// Return true if the caller should also discard a possibly echoed page title.
pub fn redact_url(value: &mut String) -> bool {
    if !needs_review(value) {
        return false;
    }
    let Ok(mut parsed) = Url::parse(value) else {
        value.clear();
        return true;
    };

    // Route credentials may span multiple segments. Replaying even a truncated
    // route could submit an action, so discard the whole archived destination.
    if credential_route(parsed.path()) {
        value.clear();
        return true;
    }

    let mut changed = has_userinfo(&parsed);
    if changed && (parsed.set_password(None).is_err() || parsed.set_username("").is_err()) {
        value.clear();
        return true;
    }
    if secret_path(parsed.path(), MAX_REDIRECTS) {
        // Keep the original path and unrelated matrix parameters. Removing
        // parameters must never turn a segment into a parent traversal.
        let mut path = String::new();
        for (index, segment) in parsed.path().split('/').enumerate() {
            if index != 0 {
                path.push('/');
            }
            let mut parts = segment.split(';');
            let base = parts.next().unwrap_or_default();
            if matches!(
                base.to_ascii_lowercase().as_str(),
                "." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"
            ) {
                value.clear();
                return true;
            }
            path.push_str(base);
            for field in parts {
                if !secret_field(field, MAX_REDIRECTS) && !redirect_metadata(field) {
                    path.push(';');
                    path.push_str(field);
                }
            }
        }
        parsed.set_path(&path);
        changed = true;
    }
    let sensitive_hash = parsed
        .fragment()
        .is_some_and(|value| secret_fragment(value, MAX_REDIRECTS));
    if let Some(query) = parsed
        .query()
        .filter(|value| changed || sensitive_hash || secret_query(value, MAX_REDIRECTS))
    {
        // Preserve the original spelling and empty fields without a temporary
        // vector of slices proportional to the number of query parameters.
        let mut kept = String::new();
        let mut first = true;
        for field in query.split('&') {
            if secret_field(field, MAX_REDIRECTS) || redirect_metadata(field) {
                continue;
            }
            if !first {
                kept.push('&');
            }
            kept.push_str(field);
            first = false;
        }
        parsed.set_query((!kept.is_empty()).then_some(kept.as_str()));
        changed = true;
    }
    if sensitive_hash || (changed && parsed.fragment().is_some_and(fragment_metadata)) {
        parsed.set_fragment(None);
        changed = true;
    }
    if changed {
        *value = parsed.into();
    } else if raw_path(value).is_some_and(|path| {
        path != parsed.path() && (credential_route(path) || secret_path(path, MAX_REDIRECTS))
    }) {
        // URL parsing can discard path segments. The archived value still
        // has its original spelling until redaction rewrites or clears it.
        value.clear();
        return true;
    }
    changed
}

fn raw_path(value: &str) -> Option<&str> {
    let (_, rest) = value.split_once("://")?;
    let authority_and_path = rest.split(['?', '#']).next()?;
    let slash = authority_and_path.find('/')?;
    Some(&authority_and_path[slash..])
}

fn has_userinfo(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

// Recognize compact signed/encrypted tokens under arbitrary parameter names
// or in route segments. Only inspect the envelope, never decode the contents.
fn compact_token(value: &str) -> bool {
    let value = if value
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("bearer "))
    {
        value[7..].trim_start()
    } else {
        value
    };
    if !value.starts_with("eyJ") {
        return false;
    }
    let mut count = 0;
    let mut empty_second = false;
    for part in value.split('.') {
        count += 1;
        if count > 5 || (count == 1 && part.len() < 8) {
            return false;
        }
        if part.is_empty() {
            // Direct encryption omits the encrypted key.
            if count != 2 {
                return false;
            }
            empty_second = true;
        } else if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return false;
        }
    }
    count == 5 || (count == 3 && !empty_second)
}

// Recognize password recovery and single-use sign-in paths, including hash
// routers. A bare sign-in form without a following payload is safe to recall.
fn credential_route(path: &str) -> bool {
    // Decode escaped separators for inspection only. Never write a decoded
    // path back into the URL or navigate to it.
    route_segments(path)
        || (path.contains('%')
            && form_urlencoded::parse(path.as_bytes())
                .any(|(key, value)| encoded_route(&key) || encoded_route(&value)))
}

fn encoded_route(path: &str) -> bool {
    route_segments(path)
        || path.split(';').skip(1).any(|field| {
            let name = field.split(['=', '/', '&']).next().unwrap_or_default();
            secret_key(name)
        })
}

fn route_segments(path: &str) -> bool {
    let mut previous = "";
    let mut payload_follows = false;
    for part in path.split('/').filter(|part| !part.is_empty()) {
        let segment = part.split_once(';').map_or(part, |(base, _)| base);
        if payload_follows || compact_token(segment) || secret_json_keys(segment) {
            return true;
        }
        // ASP.NET cookieless sessions and forms authentication.
        if (segment.starts_with("(S(") || segment.starts_with("(F(")) && segment.ends_with("))") {
            return true;
        }
        payload_follows = match segment.as_bytes().first() {
            Some(b'r' | b'R') => {
                segment.eq_ignore_ascii_case("reset-password")
                    || segment.eq_ignore_ascii_case("reset_password")
                    || segment.eq_ignore_ascii_case("resetpassword")
                    || (segment.eq_ignore_ascii_case("reset")
                        && previous.eq_ignore_ascii_case("password"))
            }
            Some(b'p' | b'P') => {
                segment.eq_ignore_ascii_case("password-reset")
                    || segment.eq_ignore_ascii_case("password_reset")
                    || (segment.eq_ignore_ascii_case("password")
                        && previous.eq_ignore_ascii_case("reset"))
            }
            Some(b'm' | b'M') => {
                segment.eq_ignore_ascii_case("magic-link")
                    || segment.eq_ignore_ascii_case("magic_link")
                    || segment.eq_ignore_ascii_case("magiclink")
            }
            _ => false,
        };
        previous = segment;
    }
    false
}

fn secret_path(path: &str, depth: usize) -> bool {
    // Servlet containers can carry a session ID in a path parameter even
    // on addresses with no query string or hash.
    path.contains(';')
        && path.split('/').any(|segment| {
            segment
                .split_once(';')
                .is_some_and(|(_, fields)| secret_query(fields, depth))
        })
}

fn fragment_metadata(fragment: &str) -> bool {
    redirect_metadata(fragment)
        || fragment
            .split_once('?')
            .is_some_and(|(_, query)| redirect_metadata(query))
}

fn secret_fragment(fragment: &str, depth: usize) -> bool {
    credential_route(fragment.split('?').next().unwrap_or_default())
        || secret_query(fragment, depth)
        || fragment
            .split_once('?')
            .is_some_and(|(_, query)| secret_query(query, depth))
}

fn secret_query(query: &str, depth: usize) -> bool {
    query.split('&').any(|field| secret_field(field, depth))
}

fn secret_field(field: &str, depth: usize) -> bool {
    form_fields(field).any(|(name, value)| {
        compact_token(&name)
            || compact_token(&value)
            || secret_json_keys(&name)
            || secret_json_keys(&value)
            || secret_key(&name)
            || secret_nested_url(&name, depth)
            || secret_nested_url(&value, depth)
    })
}

fn secret_key(name: &str) -> bool {
    // Frameworks commonly serialize controls as user[password] or
    // credentials.access_token. Also check the full key for access.token.
    secret_name(&normalized(name))
        || (name.contains(['[', '.'])
            && name
                .split(['[', ']', '.'])
                .any(|part| secret_name(&normalized(part))))
}

// Redirects can carry JSON objects or arrays in a single form field. Inspect
// keys at every level without building an object tree or losing duplicate keys.
fn secret_json_keys(text: &str) -> bool {
    let text = text.trim_start();
    if !text.starts_with(['{', '[']) || !text.contains(':') {
        return false;
    }
    let mut quotes = text.match_indices('"');
    while let Some((start, _)) = quotes.next() {
        let Some((end, _)) = quotes.find(|&(index, _)| {
            text.as_bytes()[..index]
                .iter()
                .rev()
                .take_while(|&&byte| byte == b'\\')
                .count()
                .is_multiple_of(2)
        }) else {
            break;
        };
        if !text[end + 1..].trim_start().starts_with(':') {
            continue;
        }
        let key = &text[start + 1..end];
        if key.contains('\\') {
            // Only escaped member names need decoding. Never parse the values.
            if serde_json::from_str::<String>(&text[start..=end])
                .is_ok_and(|name| secret_key(&name))
            {
                return true;
            }
        } else if secret_key(key) {
            return true;
        }
    }
    false
}

fn redirect_metadata(field: &str) -> bool {
    form_fields(field).any(|(name, _)| {
        matches!(
            normalized(&name).as_ref(),
            "state" | "nonce" | "sessionstate"
        )
    })
}

fn form_fields(field: &str) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    // Some servers accept semicolons as separators in form data.
    field
        .split(';')
        .flat_map(|part| form_urlencoded::parse(part.as_bytes()))
}

fn secret_encoded_fields(value: &str, depth: usize) -> bool {
    // A redirect may encode the entire query or encode a key twice.
    // Only descend on actual escapes or an embedded assignment.
    if !value.contains('=')
        && !value.as_bytes().windows(3).any(|part| {
            part[0] == b'%' && part[1].is_ascii_hexdigit() && part[2].is_ascii_hexdigit()
        })
    {
        return false;
    }
    depth == 0 || secret_query(value, depth - 1)
}

fn secret_nested_url(value: &str, depth: usize) -> bool {
    if !value.contains(['@', '?', '#', ';']) {
        return (value.contains('/') && credential_route(value))
            || (value.contains(['%', '=']) && secret_encoded_fields(value, depth));
    }
    // An embedded form value containing @ or # may be interpreted as a path
    // by a URL parser, hiding a leading password or token assignment.
    if value
        .split_once('=')
        .is_some_and(|(key, _)| secret_key(key))
    {
        return true;
    }
    // Resolve bare relative callbacks as well as absolute and scheme-relative
    // links. The fixed base is only used by the parser.
    static BASE: OnceLock<Url> = OnceLock::new();
    let base = BASE.get_or_init(|| Url::parse("https://redirect.invalid/").expect("fixed URL"));
    base.join(value)
        .is_ok_and(|url| depth == 0 || has_secrets(&url, depth - 1))
}

fn normalized(name: &str) -> Cow<'_, str> {
    if name
        .bytes()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return Cow::Borrowed(name);
    }
    Cow::Owned(
        name.chars()
            .flat_map(char::to_lowercase)
            .filter(char::is_ascii_alphanumeric)
            .collect(),
    )
}

fn secret_name(key: &str) -> bool {
    // Mirror these names in the companion exporter before it writes its JSON file.
    matches!(
        key,
        "accesstoken"
            | "apikey"
            | "apisecret"
            | "apppassword"
            | "assertion"
            | "auth"
            | "authenticitytoken"
            | "authtoken"
            | "authcode"
            | "authorization"
            | "authorizationcode"
            | "bearer"
            | "bearertoken"
            | "clientassertion"
            | "clientsecret"
            | "code"
            | "codeverifier"
            | "confirmationtoken"
            | "confirmpassword"
            | "credential"
            | "csrftoken"
            | "currentpassword"
            | "devicecode"
            | "devicetoken"
            | "idtoken"
            | "jsessionid"
            | "jwt"
            | "logintoken"
            | "magictoken"
            | "newpassword"
            | "oauthcode"
            | "oauthsignature"
            | "oauthtoken"
            | "oauthtokensecret"
            | "oauthverifier"
            | "oobcode"
            | "oldpassword"
            | "onetimepassword"
            | "otp"
            | "passwd"
            | "password"
            | "passwordconfirmation"
            | "passwordresettoken"
            | "phpsessid"
            | "privatekey"
            | "pwd"
            | "refreshtoken"
            | "remembertoken"
            | "resetpasswordtoken"
            | "resettoken"
            | "samlrequest"
            | "samlresponse"
            | "securitytoken"
            | "session"
            | "sessionid"
            | "sessionkey"
            | "sessiontoken"
            | "sig"
            | "signature"
            | "signintoken"
            | "sso"
            | "token"
            | "tokenhash"
            | "unlocktoken"
            | "verificationtoken"
            | "xapikey"
            | "xamzcredential"
            | "xamzsecuritytoken"
            | "xamzsignature"
            | "xgoogcredential"
            | "xgoogsecuritytoken"
            | "xgoogsignature"
            | "xsrftoken"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{navigation, Link, State, Tab, Window};

    #[test]
    fn sign_in_callbacks_can_navigate_but_are_not_recalled() {
        for address in [
            "https://example.test/?page=2;SAMLResponse=marker",
            "https://example.test/#!return?%63ode_verifier=marker",
            "https://example.test/?next=%2Freturn%3Fauth_token%3Dmarker",
            "https://example.test/?next=https%3A%2F%2Fmarker%40example.test",
            "https://example.test/?next=%2Fgo%3Furl%3D%252Fcallback%253Fjwt%253Dmarker",
        ] {
            assert!(navigation::allowed(address));
            assert!(storable_url(address).is_none());
            let mut state = State::default();
            state.history.push(Link {
                url: address.into(),
                ..Link::default()
            });
            state.session.windows.push(Window {
                tabs: vec![Tab {
                    url: address.into(),
                    ..Tab::default()
                }],
                ..Window::default()
            });
            assert!(navigation::suggestions("", &state).is_empty());
            navigation::sanitize(&mut state);
            assert!(state.history.is_empty());
            assert!(state.session.windows[0].tabs[0].url.is_empty());
        }
    }

    #[test]
    fn archive_drops_stale_callback_titles_after_safe_navigation() {
        for title in [
            "Sign-in https://example.test/callback?code=marker",
            "Continue (https://example.test/#access_token=marker)",
            "Response password=marker",
            r#" [{"login":{"\u0061ccess_token" : "marker"}}]"#,
        ] {
            let mut tab = Tab {
                title: title.into(),
                url: "https://example.test/complete".into(),
                scroll: 12,
                ..Tab::default()
            };
            assert!(record_needs_review(&tab.url, &tab.title));
            redact_archived_tab(&mut tab);
            assert!(tab.title.is_empty());
            assert_eq!(tab.url, "https://example.test/complete");
            assert_eq!(tab.scroll, 12);
        }
        assert!(!sensitive_title("Guide https://example.test/search?page=2"));
        assert!(!sensitive_title(r#"{"topic":"password managers"}"#));
    }

    #[test]
    fn undo_drops_callback_metadata_and_echoed_titles_without_rewriting_safe_fields() {
        let mut tab = Tab {
            url: "https://example.test/?state=marker&v=%2f&flag&v=+#access_token=marker".into(),
            title: "marker".into(),
            ..Tab::default()
        };
        redact_archived_tab(&mut tab);
        assert_eq!(tab.url, "https://example.test/?v=%2f&flag&v=+");
        assert!(tab.title.is_empty());
        assert!(storable_url("https://example.test/?state=NY&v=abc#intro").is_some());
    }
}
