//! Credential policy shared by URL recall, profile snapshots and migration.
//! Active navigations must keep their original URL, including sign-in redirects.
use std::sync::OnceLock;
use url::{form_urlencoded, Url};

/// Keep credential-bearing destinations out of history, imports and suggestions.
pub fn storable_url(value: &str) -> Option<Url> {
    let url = super::web_url(value)?;
    (!has_secrets(&url, MAX_REDIRECTS)).then_some(url)
}

const MAX_REDIRECTS: usize = 3;

fn has_secrets(url: &Url, depth: usize) -> bool {
    has_userinfo(url)
        || secret_path(url.path(), depth)
        || url.query().is_some_and(|query| secret_query(query, depth))
        || url
            .fragment()
            .is_some_and(|fragment| secret_fragment(fragment, depth))
}

pub fn needs_review(value: &str) -> bool {
    value.contains(['@', '?', '#', ';'])
}

/// Scrub a detached copy for undo or persistence. Never mutate a live navigation.
pub fn redact_archived_tab(tab: &mut crate::Tab) {
    if redact_url(&mut tab.url) {
        tab.title.clear();
        tab.scroll = 0;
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
        let kept = query
            .split('&')
            .filter(|field| !secret_field(field, MAX_REDIRECTS) && !redirect_metadata(field))
            .collect::<Vec<_>>()
            .join("&");
        parsed.set_query((!kept.is_empty()).then_some(kept.as_str()));
        changed = true;
    }
    if sensitive_hash || (changed && parsed.fragment().is_some_and(fragment_metadata)) {
        parsed.set_fragment(None);
        changed = true;
    }
    if changed {
        *value = parsed.into();
    }
    changed
}

fn has_userinfo(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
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
    secret_query(fragment, depth)
        || fragment
            .split_once('?')
            .is_some_and(|(_, query)| secret_query(query, depth))
}

fn secret_query(query: &str, depth: usize) -> bool {
    query.split('&').any(|field| secret_field(field, depth))
}

fn secret_field(field: &str, depth: usize) -> bool {
    form_fields(field).any(|(name, value)| {
        secret_name(&normalized(&name))
            || secret_nested_url(&name, depth)
            || secret_nested_url(&value, depth)
    })
}

fn redirect_metadata(field: &str) -> bool {
    form_fields(field).any(|(name, _)| {
        matches!(
            normalized(&name).as_str(),
            "state" | "nonce" | "sessionstate"
        )
    })
}

fn form_fields(
    field: &str,
) -> impl Iterator<Item = (std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>)> {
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
        return value.contains(['%', '=']) && secret_encoded_fields(value, depth);
    }
    // Resolve bare relative callbacks as well as absolute and scheme-relative
    // links. The fixed base is only used by the parser.
    static BASE: OnceLock<Url> = OnceLock::new();
    let base = BASE.get_or_init(|| Url::parse("https://redirect.invalid/").expect("fixed URL"));
    base.join(value)
        .is_ok_and(|url| depth == 0 || has_secrets(&url, depth - 1))
}

fn normalized(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn secret_name(key: &str) -> bool {
    // Mirror these names in the companion exporter before it writes its JSON file.
    matches!(
        key,
        "accesstoken"
            | "apikey"
            | "apisecret"
            | "auth"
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
            | "credential"
            | "csrftoken"
            | "devicetoken"
            | "idtoken"
            | "jsessionid"
            | "jwt"
            | "logintoken"
            | "magictoken"
            | "oauthcode"
            | "oauthtoken"
            | "oauthtokensecret"
            | "oauthverifier"
            | "oobcode"
            | "otp"
            | "passwd"
            | "password"
            | "passwordresettoken"
            | "phpsessid"
            | "privatekey"
            | "pwd"
            | "refreshtoken"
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
            | "sso"
            | "token"
            | "tokenhash"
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
