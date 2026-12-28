use super::Site;
use engine::privacy::{self, PageCookieList};
use ui::dialog::{confirm, info, pick};
use webview2_com::{
    take_pwstr,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Cookie, ICoreWebView2CookieManager, COREWEBVIEW2_COOKIE_SAME_SITE_KIND,
        COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX, COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
        COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
    },
};
use windows::{
    core::{Result, BOOL, PWSTR},
    Win32::{Foundation::SYSTEMTIME, System::Variant::VariantTimeToSystemTime},
};

const TITLE: &str = "Site cookies";
const LIST_LIMIT: u32 = 256;
const RECHECK_LIMIT: u32 = 4096;
const FIELD_LIMIT: usize = 4096;

struct CookieKey {
    name: String,
    domain: String,
    path: String,
}

impl CookieKey {
    fn read(handle: &ICoreWebView2Cookie) -> Result<Self> {
        Ok(Self {
            name: read_text(|out| unsafe { handle.Name(out) })?,
            domain: read_text(|out| unsafe { handle.Domain(out) })?,
            path: read_text(|out| unsafe { handle.Path(out) })?,
        })
    }

    fn fits(&self) -> bool {
        [&self.name, &self.domain, &self.path]
            .into_iter()
            .all(|field| field.len() <= FIELD_LIMIT)
    }

    fn same_identity(&self, other: &Self) -> bool {
        self.name == other.name
            && self.domain.eq_ignore_ascii_case(&other.domain)
            && self.path == other.path
    }

    fn shared(&self) -> bool {
        self.domain.starts_with('.')
    }

    fn scope(&self) -> &'static str {
        if self.shared() {
            "Shared domain"
        } else {
            "Host only"
        }
    }

    fn display_name(&self) -> String {
        if self.name.is_empty() {
            "(unnamed)".into()
        } else {
            sanitize(&self.name)
        }
    }
}

#[derive(PartialEq)]
struct CookieMetadata {
    secure: bool,
    http_only: bool,
    session: bool,
    same_site: Option<COREWEBVIEW2_COOKIE_SAME_SITE_KIND>,
    expires: Option<f64>,
}

impl CookieMetadata {
    fn read(handle: &ICoreWebView2Cookie) -> Result<Self> {
        let mut secure = BOOL::default();
        let mut http_only = BOOL::default();
        let mut session = BOOL::default();
        let mut same_site = COREWEBVIEW2_COOKIE_SAME_SITE_KIND::default();
        let mut expires = 0.0_f64;
        unsafe {
            handle.IsSecure(&mut secure)?;
            handle.IsHttpOnly(&mut http_only)?;
            handle.IsSession(&mut session)?;
        }
        let same_site = unsafe { handle.SameSite(&mut same_site) }
            .ok()
            .map(|()| same_site);
        let expires = (!session.as_bool()
            && unsafe { handle.Expires(&mut expires) }.is_ok()
            && expires.is_finite())
        .then_some(expires);
        Ok(Self {
            secure: secure.as_bool(),
            http_only: http_only.as_bool(),
            session: session.as_bool(),
            same_site,
            expires,
        })
    }

    fn flags(&self) -> String {
        let lifetime = if self.session {
            "Session"
        } else {
            "Persistent"
        };
        let same_site = match self.same_site {
            Some(COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX) => "SameSite Lax",
            Some(COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE) => "SameSite None",
            Some(COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT) => "SameSite Strict",
            _ => "SameSite unavailable",
        };
        let mut flags = format!("{lifetime} · {same_site}");
        if self.secure {
            flags.push_str(" · Secure");
        }
        if self.http_only {
            flags.push_str(" · HttpOnly");
        }
        flags
    }

    fn expiry_label(&self) -> String {
        if self.session {
            return "Session".into();
        }
        self.expires
            .and_then(format_expiry)
            .unwrap_or_else(|| "Unavailable".into())
    }
}

struct Cookie {
    key: CookieKey,
    metadata: CookieMetadata,
}

pub(super) fn show(site: Site) {
    let Some(source) = site.checked_source() else {
        return;
    };
    let app = site.clone();
    let requested_source = source.clone();
    privacy::page_cookies(&site.core, &source, move |result| {
        let cookies = result.and_then(collect);
        app.defer(move |site| select(site, &requested_source, cookies));
    });
}

fn collect(page: PageCookieList) -> Result<(Vec<Cookie>, bool)> {
    let mut count = 0;
    unsafe { page.list.Count(&mut count)? };
    let mut cookies = Vec::new();
    let mut limited = count > LIST_LIMIT;
    for index in 0..count.min(LIST_LIMIT) {
        let handle = unsafe { page.list.GetValueAtIndex(index)? };
        let key = CookieKey::read(&handle)?;
        if !matches_host(&page.host, &key.domain) {
            continue;
        }
        if !key.path.starts_with('/') || !key.fits() {
            limited = true;
            continue;
        }
        cookies.push(Cookie {
            key,
            metadata: CookieMetadata::read(&handle)?,
        });
    }
    cookies.sort_unstable_by(|a, b| {
        (&a.key.name, &a.key.domain, &a.key.path).cmp(&(&b.key.name, &b.key.domain, &b.key.path))
    });
    Ok((cookies, limited))
}

fn read_text(read: impl FnOnce(&mut PWSTR) -> Result<()>) -> Result<String> {
    let mut raw = PWSTR::null();
    let result = read(&mut raw);
    let value = take_pwstr(raw);
    result.map(|()| value)
}

fn matches_host(host: &str, domain: &str) -> bool {
    if let Some(domain) = domain.strip_prefix('.') {
        !domain.is_empty()
            && (host.eq_ignore_ascii_case(domain)
                || host
                    .split_at_checked(host.len().saturating_sub(domain.len()))
                    .is_some_and(|(prefix, suffix)| {
                        prefix.ends_with('.') && suffix.eq_ignore_ascii_case(domain)
                    }))
    } else {
        host.eq_ignore_ascii_case(domain)
    }
}

fn sanitize(field: &str) -> String {
    let mut text = String::with_capacity(field.len());
    for c in field.chars() {
        if c == '\\' {
            text.push_str("\\\\");
        } else if c.is_control()
            || matches!(
                c,
                '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
        {
            text.extend(c.escape_unicode());
        } else {
            text.push(c);
        }
    }
    text
}

fn format_expiry(unix_seconds: f64) -> Option<String> {
    let ole_days = 25_569.0 + unix_seconds / 86_400.0;
    let mut date = SYSTEMTIME::default();
    if !ole_days.is_finite()
        || ole_days < 0.0
        || unsafe { VariantTimeToSystemTime(ole_days, &mut date) } == 0
    {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        date.wYear, date.wMonth, date.wDay, date.wHour, date.wMinute, date.wSecond,
    ))
}

fn select(site: Site, source: &str, cookies: Result<(Vec<Cookie>, bool)>) {
    if site.source().as_deref() != Some(source) {
        site.show_changed();
        return;
    }
    let Ok((cookies, limited)) = cookies else {
        info(site.hwnd, TITLE, "Could not load cookies for this page.");
        return;
    };
    if cookies.is_empty() && !limited {
        info(
            site.hwnd,
            TITLE,
            &format!(
                "WebView2 returned no matching cookies for this page at {}.",
                site.origin
            ),
        );
        return;
    }

    let mut rows: Vec<String> = cookies
        .iter()
        .map(|cookie| {
            format!(
                "{} · {} · {} · {} · {}",
                cookie.key.display_name(),
                sanitize(&cookie.key.domain),
                sanitize(&cookie.key.path),
                cookie.key.scope(),
                cookie.metadata.flags(),
            )
        })
        .collect();
    if limited {
        rows.push("Some cookies returned for this page could not be listed".into());
    }
    let Some(index) = pick(site.hwnd, TITLE, &rows) else {
        return;
    };
    let Some(cookie) = cookies.into_iter().nth(index) else {
        info(
            site.hwnd,
            TITLE,
            &format!(
                "Astra lists up to {LIST_LIMIT} cookies for the current page URL. Cookies with oversized or unsupported fields may be omitted."
            ),
        );
        return;
    };
    if site.source().as_deref() != Some(source) {
        site.show_changed();
        return;
    }

    let scope = if cookie.key.shared() {
        "Shared domain, including subdomains"
    } else {
        cookie.key.scope()
    };
    if !confirm(
        site.hwnd,
        "Delete cookie",
        &format!(
            "Delete cookie {}?\n\nPage origin  {}\nDomain  {} · {}\nPath  {}\n{}\nExpires  {}\n\n\
             This affects tabs in this profile that use this cookie, including other ports or schemes where it applies.",
            cookie.key.display_name(),
            site.origin,
            sanitize(&cookie.key.domain),
            scope,
            sanitize(&cookie.key.path),
            cookie.metadata.flags(),
            cookie.metadata.expiry_label(),
        ),
    ) {
        return;
    }
    if site.source().as_deref() != Some(source) {
        site.show_changed();
        return;
    }
    delete_selected(site, source, cookie);
}

fn delete_selected(site: Site, source: &str, cookie: Cookie) {
    let app = site.clone();
    let requested_source = source.to_owned();
    privacy::page_cookies(&site.core, source, move |result| {
        let current = result.and_then(|page| recheck(page, &cookie));
        app.defer(move |site| {
            if site.source().as_deref() != Some(requested_source.as_str()) {
                site.show_changed();
                return;
            }
            let message = match current {
                Ok(Some((manager, handle))) => {
                    if unsafe { manager.DeleteCookie(&handle) }.is_ok() {
                        "Cookie deleted."
                    } else {
                        "Could not delete this cookie."
                    }
                }
                Ok(None) => {
                    "Could not match one cookie with the confirmed metadata. Reopen Cookies to review the current list."
                }
                Err(_) => "Could not refresh cookies before deletion.",
            };
            info(site.hwnd, TITLE, message);
        });
    });
}

// WebView2 exposes the visible name/domain/path and flags for a cookie. A
// duplicate visible key is ambiguous, and changed metadata needs a fresh
// confirmation. The runtime offers no atomic compare-and-delete operation.
fn recheck(
    page: PageCookieList,
    cookie: &Cookie,
) -> Result<Option<(ICoreWebView2CookieManager, ICoreWebView2Cookie)>> {
    let mut count = 0;
    unsafe { page.list.Count(&mut count)? };
    if count > RECHECK_LIMIT || !matches_host(&page.host, &cookie.key.domain) {
        return Ok(None);
    }
    let mut found = None;
    for index in 0..count {
        let handle = unsafe { page.list.GetValueAtIndex(index)? };
        if !CookieKey::read(&handle)?.same_identity(&cookie.key) {
            continue;
        }
        if found.is_some() || CookieMetadata::read(&handle)? != cookie.metadata {
            return Ok(None);
        }
        found = Some(handle);
    }
    Ok(found.map(|handle| (page.manager, handle)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_domain_has_a_label_boundary() {
        assert!(matches_host("media.example.org", ".example.org"));
        assert!(matches_host("example.org", ".EXAMPLE.ORG"));
        assert!(!matches_host("badexample.org", ".example.org"));
        assert!(!matches_host("media.example.org", "example.org"));
        assert!(!matches_host("example.org.bad", ".example.org"));
    }

    #[test]
    fn displayed_controls_cannot_look_like_literal_escapes() {
        assert_eq!(sanitize("/a\u{202e}\r\n"), r"/a\u{202e}\u{d}\u{a}");
        assert_eq!(sanitize(r"/a\u{202e}"), r"/a\\u{202e}");
    }
}
