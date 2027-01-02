//! Opt-in filtering for HTTP(S) subresources. Each WebView filters document
//! sources, which include frames and dedicated workers. Each WebView2 profile
//! also elects one live WebView to filter shared and service worker requests.

use crate::{AppliedPreferences, Navigation, PreferenceSnapshot, ProfilePreferences};
use model::{navigation, Settings};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    sync::Arc,
};
use url::{Position, Url};
use webview2_com::{
    take_pwstr, CoTaskMemPWSTR, Microsoft::Web::WebView2::Win32::*,
    WebResourceRequestedEventHandler,
};
use windows::{
    core::{w, Interface, Result, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::Foundation::{E_NOINTERFACE, E_POINTER, E_UNEXPECTED},
};

const WORKER_SOURCES: COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS =
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS(
        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER.0
            | COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER.0,
    );

/// Analytics and conversion endpoints covered by Astra's optional local preset.
/// Keep the rules scoped to tracking hosts rather than shared site or CDN roots.
/// Keep the list sorted and use at least two DNS labels per rule.
pub const KNOWN_TRACKER_HOSTS: &[&str] = &[
    "analytics.tiktok.com",
    "api-eu.mixpanel.com",
    "api-in.mixpanel.com",
    "api.eu.amplitude.com",
    "api.mixpanel.com",
    "api2.amplitude.com",
    "bam.nr-data.net",
    "bat.bing.com",
    "c.clarity.ms",
    "ct.pinterest.com",
    "dc.ads.linkedin.com",
    "google-analytics.com",
    "in.hotjar.com",
    "insight.adsrvr.org",
    "pixel.quantserve.com",
    "pixel.wp.com",
    "px.ads.linkedin.com",
    "sc.omtrdc.net",
    "snap.licdn.com",
    "sp.analytics.yahoo.com",
    "static.ads-twitter.com",
    "stats.g.doubleclick.net",
    "tr.snapchat.com",
];

// Use the preset itself to exclude impossible suffix lengths at compile time.
const TRACKER_RULE_LENGTHS: [bool; MAX_DOMAIN_WITH_ROOT_DOT] = {
    let mut lengths = [false; MAX_DOMAIN_WITH_ROOT_DOT];
    let mut index = 0;
    while index < KNOWN_TRACKER_HOSTS.len() {
        lengths[KNOWN_TRACKER_HOSTS[index].len()] = true;
        index += 1;
    }
    lengths
};

// Local ad-serving domains only. Never match a substring of a DNS label.
const AD_HOSTS: &[&str] = &[
    "adform.net",
    "adition.com",
    "adnxs.com",
    "ads.amazon.com",
    "ads.linkedin.com",
    "ads.pinterest.com",
    "ads.reddit.com",
    "ads.twitter.com",
    "ads.yahoo.com",
    "ads.youtube.com",
    "adservice.google.com",
    "adsrvr.org",
    "adtech.de",
    "advertising.com",
    "amazon-adsystem.com",
    "bidder.criteo.com",
    "bidswitch.net",
    "casalemedia.com",
    "contextweb.com",
    "criteo.net",
    "doubleclick.net",
    "flashtalking.com",
    "googleadservices.com",
    "googlesyndication.com",
    "googletagservices.com",
    "indexww.com",
    "moatads.com",
    "openx.net",
    "outbrain.com",
    "pubmatic.com",
    "rubiconproject.com",
    "smartadserver.com",
    "taboola.com",
    "teads.tv",
    "triplelift.com",
    "yieldmo.com",
    "yieldoptimizer.com",
];

fn ad_host(host: &str) -> bool {
    host_suffixes(host).any(|suffix| AD_HOSTS.binary_search(&suffix).is_ok())
}

pub(super) fn enabled(settings: &PreferenceSnapshot) -> bool {
    settings.block_ads || settings.block_known_trackers || !settings.host_rules.rules.is_empty()
}

/// Share the immutable Settings list and sort only its index.
/// The index is shared by the profile's active and pending view snapshots.
#[derive(Default)]
pub(super) struct HostRules {
    pub(super) rules: Arc<[String]>,
    sorted: Vec<usize>,
}

impl HostRules {
    pub(super) fn new(rules: Arc<[String]>) -> Self {
        let mut sorted = Vec::new();
        if rules.len() > 16 {
            sorted.extend(0..rules.len());
            sorted.sort_unstable_by(|&left, &right| rules[left].cmp(&rules[right]));
        }
        Self { rules, sorted }
    }

    fn blocks(&self, host: &str, domain: bool) -> bool {
        if self.sorted.is_empty() {
            return self
                .rules
                .iter()
                .any(|rule| matches_host(host, domain, rule));
        }
        let has_rule = |suffix: &str| {
            !suffix.is_empty()
                && self
                    .sorted
                    .binary_search_by(|&index| self.rules[index].as_str().cmp(suffix))
                    .is_ok()
        };
        has_rule(host)
            || (domain
                && host
                    .match_indices('.')
                    .any(|(index, _)| has_rule(&host[index + 1..])))
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Profile {
    path: String,
    private: bool,
}

thread_local! {
    // The shell creates and closes all controllers on the same COM STA.
    static PROFILE_VIEWS: RefCell<HashMap<Profile, Vec<Weak<Filter>>>> = RefCell::default();
}

pub(super) struct Filter {
    core: ICoreWebView2,
    modern: Option<ICoreWebView2_22>,
    profile: Option<Profile>,
    documents: Cell<bool>,
    workers: Cell<bool>,
    artwork: Cell<bool>,
    x_images: Cell<bool>,
    skipped: Rc<Cell<u64>>,
}

const MAX_DOMAIN_WITH_ROOT_DOT: usize = 254;

fn strip_ascii_prefix<'a>(uri: &'a [u16], prefix: &str) -> Option<&'a [u16]> {
    let (head, tail) = uri.split_at_checked(prefix.len())?;
    head.iter()
        .copied()
        .eq(prefix.encode_utf16())
        .then_some(tail)
}

fn http_authority(uri: &[u16]) -> Option<&[u16]> {
    strip_ascii_prefix(uri, "https://").or_else(|| strip_ascii_prefix(uri, "http://"))
}

/// Copy only the domain for the usual WebView2 URI. Let the WHATWG parser
/// handle authorities that may require interpretation or further validation.
fn ascii_domain<'a>(
    uri: &[u16],
    buffer: &'a mut [u8; MAX_DOMAIN_WITH_ROOT_DOT],
) -> Option<&'a str> {
    let authority = http_authority(uri)?;
    let mut length = 0;
    for &unit in authority {
        match u8::try_from(unit).ok()? {
            b'/' | b'?' | b'#' => break,
            byte if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-') => {
                *buffer.get_mut(length)? = byte.to_ascii_lowercase();
                length += 1;
            }
            _ => return None,
        }
    }
    let host = std::str::from_utf8(&buffer[..length]).ok()?;
    let host = host.strip_suffix('.').unwrap_or(host);
    // Numeric final labels can turn an authority into IPv4. A-labels require
    // IDNA validation, even when the input already uses ASCII.
    let last_label = host.rsplit('.').next()?;
    if !last_label.as_bytes().first()?.is_ascii_alphabetic() {
        return None;
    }
    host.split('.')
        .all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && !label.starts_with("xn--")
        })
        .then_some(host)
}

fn host_parse_prefix(uri: &[u16]) -> &[u16] {
    let Some(authority) = http_authority(uri) else {
        return uri;
    };
    let Some(end) = authority
        .iter()
        .position(|&unit| matches!(u8::try_from(unit), Ok(b'/' | b'\\' | b'?' | b'#')))
    else {
        return uri;
    };
    // WHATWG can skip extra slashes and ASCII tabs or newlines before the
    // host. Leave those inputs intact so the parser can find the authority.
    if authority[..end]
        .iter()
        .all(|&unit| matches!(u8::try_from(unit), Ok(b'\t' | b'\n' | b'\r')))
    {
        return uri;
    }
    // Retain the delimiter so authority whitespace is still validated.
    &uri[..uri.len() - authority.len() + end + 1]
}

fn ascii_url<'a>(wide: &[u16], scratch: &'a mut [u8]) -> Option<&'a str> {
    let bytes = scratch.get_mut(..wide.len())?;
    for (byte, &unit) in bytes.iter_mut().zip(wide) {
        let Ok(ascii @ 0..=127) = u8::try_from(unit) else {
            return None;
        };
        *byte = ascii;
    }
    std::str::from_utf8(bytes).ok()
}

/// Rules are canonical ASCII host names or IP literals, with brackets for IPv6.
/// The WebView2 glob covers the whole URI, so only the parsed host decides.
fn with_http_host<T>(uri: &[u16], check: impl FnOnce(&str, bool) -> T) -> Option<T> {
    let mut buffer = [0; MAX_DOMAIN_WITH_ROOT_DOT];
    if let Some(host) = ascii_domain(uri, &mut buffer) {
        return Some(check(host, true));
    }
    let prefix = host_parse_prefix(uri);
    let url = ascii_url(prefix, &mut buffer)
        .map_or_else(|| Url::parse(&String::from_utf16_lossy(prefix)), Url::parse)
        .ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(check(
        url.host_str()?.trim_end_matches('.'),
        url.domain().is_some(),
    ))
}

#[cfg(test)]
fn blocked(uri: &[u16], rules: &[String], tracker_exceptions: Option<&[String]>) -> bool {
    with_http_host(uri, |host, domain| {
        rules.iter().any(|rule| matches_host(host, domain, rule))
            || tracker_exceptions
                .is_some_and(|exceptions| domain && preset_tracker(host, exceptions))
    })
    .unwrap_or(false)
}

fn preset_tracker(host: &str, exceptions: &[String]) -> bool {
    host_suffixes(host).any(|suffix| {
        TRACKER_RULE_LENGTHS.get(suffix.len()) == Some(&true)
            && KNOWN_TRACKER_HOSTS.binary_search(&suffix).is_ok()
    }) && !exceptions.iter().any(|rule| matches_host(host, true, rule))
}

fn host_suffixes(host: &str) -> impl Iterator<Item = &str> {
    std::iter::once(host).chain(host.match_indices('.').map(|(dot, _)| &host[dot + 1..]))
}

fn document_url(uri: CoTaskMemPWSTR<'_>) -> Option<Url> {
    let uri = uri.as_ref();
    let uri = uri.as_pcwstr();
    if uri.is_null() {
        return None;
    }
    // The guard owns the NUL-terminated WebView2 result.
    let wide = unsafe { uri.as_wide() };
    let mut scratch = [0u8; 512];
    ascii_url(wide, &mut scratch).map_or_else(
        || navigation::web_url(&String::from_utf16_lossy(wide)),
        navigation::web_url,
    )
}

fn is_document_request(args: &ICoreWebView2WebResourceRequestedEventArgs) -> bool {
    let mut kind = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS::default();
    args.cast::<ICoreWebView2WebResourceRequestedEventArgs2>()
        .is_ok_and(|args| unsafe { args.RequestedSourceKind(&mut kind) }.is_ok())
        && kind == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT
}

fn document_compatibility_mode(
    view: Option<&ICoreWebView2>,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    navigation: &Rc<Navigation>,
    policy: &ProfilePreferences,
) -> bool {
    let Some(view) = view else {
        return false;
    };
    if policy.current.borrow().compatibility_sites.is_empty() {
        return false;
    }
    // Shared and service workers can be routed through another site's view.
    // Only grant the exception to document requests under a committed source.
    let Some(document) = navigation.stamp(true) else {
        return false;
    };
    if !is_document_request(args) {
        return false;
    }
    let source = unsafe { crate::read_page_text(|out| view.Source(out), String::from_utf16_lossy) };
    source
        .is_ok_and(|url| document.is_current() && policy.current.borrow().compatibility_mode(&url))
}

/// Shared and service workers are routed through a profile owner and cannot
/// inherit that view's exceptions. Confirm document attribution with a
/// browser-provided request origin and the view's exact top-level origin.
fn document_has_tracker_exception(
    view: &ICoreWebView2,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    request: &ICoreWebView2WebResourceRequest,
    settings: &Settings,
    host: &str,
) -> Option<bool> {
    if !is_document_request(args) {
        return None;
    }
    unsafe {
        let headers = request.Headers().ok()?;
        let mut raw = PWSTR::null();
        let read = headers.GetHeader(w!("Referer"), &mut raw);
        let referer = CoTaskMemPWSTR::from(raw);
        let referer_url;
        let mut origin_scratch = [0u8; 512];
        let origin = if read.is_ok() {
            referer_url = document_url(referer)?;
            &referer_url[..Position::BeforePath]
        } else {
            // Referrer policy can suppress Referer while a CORS request still
            // carries Origin. Never override a present but unreadable Referer.
            let mut has_referer = BOOL::default();
            headers.Contains(w!("Referer"), &mut has_referer).ok()?;
            if has_referer.as_bool() {
                return None;
            }
            let mut raw = PWSTR::null();
            let read = headers.GetHeader(w!("Origin"), &mut raw);
            let origin = CoTaskMemPWSTR::from(raw);
            read.ok()?;
            let raw = origin.as_ref();
            let raw = raw.as_pcwstr();
            if raw.is_null() {
                return None;
            }
            // The final top-level origin comparison also rejects opaque,
            // noncanonical and multiple serialized origins in this header.
            ascii_url(raw.as_wide(), &mut origin_scratch)?
        };
        let rules = settings.tracker_site_exceptions.get(origin)?;
        if !host_suffixes(host).any(|suffix| !suffix.is_empty() && rules.contains(suffix)) {
            return Some(false);
        }
        let mut raw = PWSTR::null();
        let read = view.Source(&mut raw);
        let source = CoTaskMemPWSTR::from(raw);
        read.ok()?;
        let source = document_url(source)?;
        Some(&source[..Position::BeforePath] == origin)
    }
}

fn matches_host(host: &str, domain: bool, rule: &str) -> bool {
    !rule.is_empty()
        && host
            .strip_suffix(rule)
            .is_some_and(|prefix| prefix.is_empty() || (domain && prefix.ends_with('.')))
}

fn subresource(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> bool {
    // ALL is a registration wildcard, never an identified subresource.
    !matches!(
        context,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL
    )
}

// Keep navigation, media, manifests, scripts, captions, chat and control
// icons on the ordinary WebView2 path. Only skip catalog artwork on players.
fn player_artwork(page: &Url, image: &Url) -> bool {
    if page.scheme() != "https" || image.scheme() != "https" {
        return false;
    }
    let page_host = page.host_str().unwrap_or_default();
    let path = image.path();
    match image.host_str() {
        Some("i.ytimg.com" | "i1.ytimg.com" | "i2.ytimg.com" | "i3.ytimg.com" | "i4.ytimg.com")
            if matches!(
                page_host,
                "www.youtube.com" | "youtube.com" | "m.youtube.com"
            ) && page.path() == "/watch" =>
        {
            let Some(rest) = path
                .strip_prefix("/vi/")
                .or_else(|| path.strip_prefix("/vi_webp/"))
            else {
                return false;
            };
            let Some((id, _)) = rest.split_once('/') else {
                return false;
            };
            // Keep the current video's poster and timeline storyboards.
            id.len() == 11
                && page
                    .query_pairs()
                    .find(|(key, _)| key == "v")
                    .is_some_and(|(_, v)| v.len() == 11 && v != id)
        }
        Some("static-cdn.jtvnw.net")
            if matches!(page_host, "www.twitch.tv" | "twitch.tv" | "m.twitch.tv") =>
        {
            let route = page.path().trim_matches('/');
            !route.is_empty()
                && !route.contains('/')
                && !matches!(
                    route,
                    "directory"
                        | "search"
                        | "browse"
                        | "following"
                        | "downloads"
                        | "settings"
                        | "inventory"
                        | "subscriptions"
                        | "videos"
                        | "wallet"
                )
                && (path.starts_with("/previews-ttv/live_user_")
                    || path.starts_with("/ttv-boxart/"))
        }
        _ => false,
    }
}

fn artwork_host(host: &str) -> bool {
    matches!(
        host,
        "static-cdn.jtvnw.net"
            | "i.ytimg.com"
            | "i1.ytimg.com"
            | "i2.ytimg.com"
            | "i3.ytimg.com"
            | "i4.ytimg.com"
    )
}

unsafe fn skip_artwork(view: Option<&ICoreWebView2>, uri: &[u16]) -> bool {
    if uri.len() > 4096 {
        return false;
    }
    let Some(view) = view else {
        return false;
    };
    let Some(image) = navigation::web_url(&String::from_utf16_lossy(uri)) else {
        return false;
    };
    let mut raw = PWSTR::null();
    let status = view.Source(&mut raw);
    let source = CoTaskMemPWSTR::from(raw);
    status.is_ok() && document_url(source).is_some_and(|page| player_artwork(&page, &image))
}

fn x_image_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn x_numbered_image(path: &str) -> Option<(&str, &str)> {
    let (id, image) = path.split_once('/')?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some((id, image))
}

fn small_x_image_url(uri: &str) -> Option<String> {
    const CDN: &str = "https://pbs.twimg.com/";
    let (family, image) = uri.strip_prefix(CDN)?.split_once('/')?;
    if family == "profile_images" {
        let (id, file) = x_numbered_image(image)?;
        let (stem, format) = file.rsplit_once('.')?;
        let key = stem.strip_suffix("_400x400")?;
        // Keep enough resolution for the avatar on profile timelines as well.
        return (x_image_key(key) && matches!(format, "jpg" | "jpeg" | "png" | "webp"))
            .then(|| format!("{CDN}profile_images/{id}/{key}_200x200.{format}"));
    }

    let (path, query) = image.split_once('?')?;
    let key = match family {
        "media" | "tweet_video_thumb" => path,
        "card_img" => x_numbered_image(path)?.1,
        "amplify_video_thumb" => x_numbered_image(path)?.1.strip_prefix("img/")?,
        "ext_tw_video_thumb" => x_numbered_image(path)?.1.strip_prefix("pu/img/")?,
        _ => return None,
    };
    if !x_image_key(key) {
        return None;
    }
    // Resize named still-image renditions of photos, posters and link cards.
    // Keep original sizes and URLs with additional or unknown parameters.
    let (first, second) = query.split_once('&')?;
    let format_first = first.starts_with("format=");
    let (format, name) = if format_first {
        (first, second)
    } else {
        (second, first)
    };
    if !matches!(format, "format=jpg" | "format=png" | "format=webp")
        || !matches!(
            name,
            "name=medium" | "name=900x900" | "name=large" | "name=2048x2048"
        )
    {
        return None;
    }
    let prefix = &uri[..uri.len() - query.len()];
    Some(if format_first {
        format!("{prefix}{format}&name=small")
    } else {
        format!("{prefix}name=small&{format}")
    })
}

fn x_image_from_timeline(page: &Url, referer: &Url, settings: &Settings) -> bool {
    let origin = &page[..Position::BeforePath];
    settings.lightweight_x
        && crate::lightweight_x::is_timeline(page)
        && &referer[..Position::BeforePath] == origin
        && referer.fragment().is_none()
        && ((referer.path() == "/" && referer.query().is_none())
            || (referer.path() == page.path() && referer.query() == page.query()))
        && !settings.compatibility_sites.contains(origin)
}

unsafe fn resize_x_timeline_image(
    view: &ICoreWebView2,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    request: &ICoreWebView2WebResourceRequest,
    uri: &[u16],
    navigation: &Rc<Navigation>,
    policy: &ProfilePreferences,
) -> Option<()> {
    let mut scratch = [0; 256];
    let replacement = small_x_image_url(ascii_url(uri, &mut scratch)?)?;
    let document = navigation.stamp(true)?;
    if !is_document_request(args) {
        return None;
    }
    let mut raw = PWSTR::null();
    let read = request.Method(&mut raw);
    let method = take_pwstr(raw);
    if read.is_err() || method != "GET" {
        return None;
    }
    let headers = request.Headers().ok()?;
    let mut raw = PWSTR::null();
    let read = headers.GetHeader(w!("Referer"), &mut raw);
    let referer = CoTaskMemPWSTR::from(raw);
    read.ok()?;
    let referer = document_url(referer)?;
    let mut raw = PWSTR::null();
    let read = view.Source(&mut raw);
    let source = CoTaskMemPWSTR::from(raw);
    read.ok()?;
    let page = document_url(source)?;
    if !document.is_current() || !x_image_from_timeline(&page, &referer, &policy.current.borrow()) {
        return None;
    }
    request.SetUri(&HSTRING::from(replacement)).ok()
}

impl Filter {
    pub(super) fn skipped_artwork(&self) -> u64 {
        self.skipped.get()
    }

    fn set_artwork(&self, enabled: bool) -> Result<()> {
        self.set_filter(
            enabled,
            w!("https://*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            &self.artwork,
        )
    }

    fn set_x_images(&self, enabled: bool) -> Result<()> {
        self.set_filter(
            enabled && self.modern.is_some(),
            w!("https://pbs.twimg.com/*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            &self.x_images,
        )
    }

    fn set_documents(&self, enabled: bool) -> Result<()> {
        self.set_filter(
            enabled,
            w!("http*://*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            &self.documents,
        )
    }

    fn set_workers(&self, enabled: bool) -> Result<()> {
        self.set_filter(
            enabled,
            w!("http*://*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            WORKER_SOURCES,
            &self.workers,
        )
    }

    fn set_filter(
        &self,
        enabled: bool,
        pattern: PCWSTR,
        context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
        source: COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS,
        registered: &Cell<bool>,
    ) -> Result<()> {
        if registered.get() == enabled {
            return Ok(());
        }
        unsafe {
            match (&self.modern, enabled) {
                (Some(view), true) => view
                    .AddWebResourceRequestedFilterWithRequestSourceKinds(pattern, context, source),
                (Some(view), false) => view.RemoveWebResourceRequestedFilterWithRequestSourceKinds(
                    pattern, context, source,
                ),
                // The legacy API covers the main frame and same-origin frames.
                (None, true) => self.core.AddWebResourceRequestedFilter(pattern, context),
                (None, false) => self.core.RemoveWebResourceRequestedFilter(pattern, context),
            }?;
        }
        registered.set(enabled);
        Ok(())
    }

    fn profile_views(&self, remove_self: bool) -> Vec<Rc<Self>> {
        let Some(profile) = &self.profile else {
            return Vec::new();
        };
        PROFILE_VIEWS.with(|registry| {
            let mut registry = registry.borrow_mut();
            let Some(views) = registry.get_mut(profile) else {
                return Vec::new();
            };
            views.retain(|view| {
                view.strong_count() != 0 && (!remove_self || !std::ptr::eq(view.as_ptr(), self))
            });
            let live = views.iter().filter_map(Weak::upgrade).collect();
            if views.is_empty() {
                registry.remove(profile);
            }
            live
        })
    }

    /// Change registrations only on an empty/nonempty transition. WebView2
    /// counts duplicate registrations, so record each successful change.
    pub(super) fn update(&self, enabled: bool, lean: bool, lightweight_x: bool) -> Result<()> {
        let previous_artwork = self.artwork.get();
        let previous_x_images = self.x_images.get();
        self.set_artwork(lean && !enabled)?;
        let result = self
            .set_x_images(lightweight_x && !enabled && !lean)
            .and_then(|()| self.update_domains(enabled));
        if result.is_err() {
            let _ = self.set_x_images(previous_x_images);
            let _ = self.set_artwork(previous_artwork);
        }
        result
    }

    fn update_domains(&self, enabled: bool) -> Result<()> {
        let was_enabled = self.documents.get();
        self.set_documents(enabled)?;
        let needs_owner = enabled
            && self.profile.is_some()
            && !self.workers.get()
            && !self
                .profile_views(false)
                .iter()
                .any(|view| view.workers.get());
        let worker_result = if needs_owner {
            self.set_workers(true)
        } else if !enabled && self.workers.get() {
            self.set_workers(false)
                .map(|()| hand_off(self.profile_views(false)))
        } else {
            Ok(())
        };
        if worker_result.is_err() {
            let _ = self.set_documents(was_enabled);
        }
        worker_result
    }

    /// Close releases the existing registration before another view takes over.
    pub(super) fn controller_closed(&self, closed: bool) {
        let was_owner = self.workers.get();
        if !closed && self.set_workers(false).is_err() {
            return;
        }
        let remaining = self.profile_views(true);
        if was_owner {
            hand_off(remaining);
        }
    }
}

fn hand_off(remaining: Vec<Rc<Filter>>) {
    for view in remaining {
        if view.documents.get() && view.set_workers(true).is_ok() {
            break;
        }
    }
}

enum Block {
    Host,
    Artwork,
}

/// Register once before navigation. Always intercept HTTP documents because
/// HTTPS-only can change while the controller is open. Subresource registrations
/// remain opt-in. Controller close releases the handler.
pub(super) fn install(
    core: &ICoreWebView2,
    profile: &ICoreWebView2Profile,
    private: bool,
    settings: AppliedPreferences,
    policy: Rc<ProfilePreferences>,
    navigation: Rc<Navigation>,
) -> Result<Rc<Filter>> {
    let (active, lean, lightweight_x) = {
        let current = settings.try_borrow().map_err(|_| E_UNEXPECTED)?;
        (
            enabled(&current),
            current.lean_streaming,
            current.lightweight_x,
        )
    };
    let modern = match core.cast::<ICoreWebView2_22>() {
        Ok(view) => Some(view),
        Err(error) if error.code() == E_NOINTERFACE => None,
        Err(error) => return Err(error),
    };
    let profile = if modern.is_some() {
        let mut raw = PWSTR::null();
        let read = unsafe { profile.ProfilePath(&mut raw) };
        let path = take_pwstr(raw);
        read?;
        if path.is_empty() {
            return Err(E_UNEXPECTED.into());
        }
        Some(Profile { path, private })
    } else {
        None
    };
    // WebView2 can send a GET before NavigationStarting cancellation. Use a
    // request filter as well as the navigation policy, including on redirects.
    let http = w!("http://*");
    let document = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
    unsafe {
        if let Some(view) = modern.as_ref() {
            view.AddWebResourceRequestedFilterWithRequestSourceKinds(
                http,
                document,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            )?;
        } else {
            core.AddWebResourceRequestedFilter(http, document)?;
        }
    }
    let skipped = Rc::new(Cell::new(0u64));
    let count = skipped.clone();
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
        let args = args.ok_or(E_POINTER)?;
        // WebView2 invokes the callback on the controller's UI apartment.
        // Read source metadata only for requests eligible for an optional rule.
        unsafe {
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            args.ResourceContext(&mut context)?;
            if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT && policy.https_only.get() {
                let mut raw = PWSTR::null();
                let read = args.Request()?.Uri(&mut raw);
                let url = take_pwstr(raw);
                if read.is_ok() && navigation::allowed_in_https_only(&url) {
                    return Ok(());
                }
                let env = sender
                    .ok_or(E_POINTER)?
                    .cast::<ICoreWebView2_2>()?
                    .Environment()?;
                let blocked = env.CreateWebResourceResponse(
                    None,
                    403,
                    w!("HTTPS required"),
                    w!("Cache-Control: no-store\r\nContent-Length: 0\r\n"),
                )?;
                return args.SetResponse(&blocked);
            }
            if !subresource(context) {
                return Ok(());
            }
            let block = {
                let mut raw = PWSTR::null();
                let request = args.Request()?;
                let read = request.Uri(&mut raw);
                let uri = CoTaskMemPWSTR::from(raw);
                read?;
                let uri = uri.as_ref();
                let uri = uri.as_pcwstr();
                if uri.is_null() {
                    return Ok(());
                }
                // WebView2 returned a NUL-terminated buffer owned by the guard.
                let uri = uri.as_wide();
                let current = settings.try_borrow().map_err(|_| E_UNEXPECTED)?;
                with_http_host(uri, |host, domain| {
                    if current.host_rules.blocks(host, domain) {
                        return Some(Block::Host);
                    }
                    let ad = current.block_ads && domain && ad_host(host);
                    let tracker = !ad
                        && current.block_known_trackers
                        && domain
                        && preset_tracker(host, &current.tracker_exceptions);
                    let artwork = current.lean_streaming
                        && context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE
                        && artwork_host(host);
                    let x_image = current.lightweight_x
                        && context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE
                        && host == "pbs.twimg.com";
                    if !(ad || tracker || artwork || x_image) {
                        return None;
                    }
                    // Release the settings borrow before asking WebView2 for attribution.
                    let snapshot = Rc::clone(&current);
                    drop(current);
                    if (ad || tracker || artwork)
                        && document_compatibility_mode(sender.as_ref(), &args, &navigation, &policy)
                    {
                        return None;
                    }
                    if artwork && skip_artwork(sender.as_ref(), uri) {
                        return Some(Block::Artwork);
                    }
                    if ad {
                        return Some(Block::Host);
                    }
                    let exempt = tracker
                        && !snapshot.tracker_site_exceptions.is_empty()
                        && sender.as_ref().is_some_and(|view| {
                            document_has_tracker_exception(view, &args, &request, &snapshot, host)
                                .unwrap_or(false)
                        });
                    if tracker && !exempt {
                        return Some(Block::Host);
                    }
                    if x_image {
                        if let Some(view) = sender.as_ref() {
                            let _ = resize_x_timeline_image(
                                view,
                                &args,
                                &request,
                                uri,
                                &navigation,
                                &policy,
                            );
                        }
                    }
                    None
                })
                .flatten()
            };
            let Some(block) = block else {
                return Ok(());
            };
            let env = sender
                .ok_or(E_POINTER)?
                .cast::<ICoreWebView2_2>()?
                .Environment()?;
            let response = env.CreateWebResourceResponse(
                None,
                403,
                w!("Forbidden"),
                w!("Cache-Control: no-store\r\nContent-Length: 0\r\n"),
            )?;
            args.SetResponse(&response)?;
            if matches!(block, Block::Artwork) {
                count.set(count.get().saturating_add(1));
            }
            Ok(())
        }
    }));
    let mut token = 0;
    unsafe { core.add_WebResourceRequested(&handler, &mut token)? };
    let filter = Rc::new(Filter {
        core: core.clone(),
        modern,
        profile,
        documents: Cell::default(),
        workers: Cell::default(),
        artwork: Cell::default(),
        x_images: Cell::default(),
        skipped,
    });
    if let Err(error) = filter.update(active, lean, lightweight_x) {
        unsafe {
            let _ = core.remove_WebResourceRequested(token);
        }
        return Err(error);
    }
    if let Some(profile) = &filter.profile {
        PROFILE_VIEWS.with(|registry| {
            registry
                .borrow_mut()
                .entry(profile.clone())
                .or_default()
                .push(Rc::downgrade(&filter));
        });
    }
    Ok(filter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduces_only_known_x_photo_renditions() {
        let media = "https://pbs.twimg.com/media/Ab_-01";
        for name in ["medium", "900x900", "large", "2048x2048"] {
            for format in ["jpg", "png", "webp"] {
                assert_eq!(
                    small_x_image_url(&format!("{media}?format={format}&name={name}")),
                    Some(format!("{media}?format={format}&name=small"))
                );
                assert_eq!(
                    small_x_image_url(&format!("{media}?name={name}&format={format}")),
                    Some(format!("{media}?name=small&format={format}"))
                );
            }
        }
        for query in [
            "format=jpg&name=orig",
            "format=jpg&name=4096x4096",
            "format=jpg&name=small",
            "format=jpg&name=thumb",
            "format=jpg&name=360x360",
            "format=gif&name=large",
            "format=jpg&name=unknown",
            "format=jpg&name=large&name=orig",
            "format=jpg&name=large&extra=1",
            "format=jpg&name=large#original",
            "name=large",
        ] {
            assert_eq!(
                small_x_image_url(&format!("{media}?{query}")),
                None,
                "{query}"
            );
        }
        for path in [
            "http://pbs.twimg.com/media/Ab_-01",
            "https://pbs.twimg.com.example/media/Ab_-01",
            "https://pbs.twimg.com:8443/media/Ab_-01",
            "https://pbs.twimg.com/ext_tw_video_thumb/Ab_-01",
            "https://pbs.twimg.com/profile_images/Ab_-01",
            "https://pbs.twimg.com/media/Ab_-01.jpg:large",
            "https://pbs.twimg.com/media/Ab_-01/extra",
        ] {
            assert_eq!(
                small_x_image_url(&format!("{path}?format=jpg&name=large")),
                None
            );
        }
    }

    #[test]
    fn reduces_x_video_posters_and_link_cards() {
        for path in [
            "ext_tw_video_thumb/1932460416505282560/pu/img/AbCdefGhIjKlMnOp",
            "amplify_video_thumb/1932460416505282560/img/AbCdefGhIjKlMnOp",
            "tweet_video_thumb/Ab_-01DefGhIjKl",
            "card_img/1932460416505282560/AbCdeF_1",
        ] {
            let base = format!("https://pbs.twimg.com/{path}");
            assert_eq!(
                small_x_image_url(&format!("{base}?format=jpg&name=large")),
                Some(format!("{base}?format=jpg&name=small"))
            );
            assert_eq!(
                small_x_image_url(&format!("{base}?name=900x900&format=webp")),
                Some(format!("{base}?name=small&format=webp"))
            );
            for suffix in [
                "",
                ".jpg",
                "?format=jpg&name=orig",
                "?format=jpg&name=4096x4096",
                "?format=jpg&name=large&token=123",
            ] {
                assert_eq!(small_x_image_url(&format!("{base}{suffix}")), None);
            }
        }
        for path in [
            "card_img/AbCdef/AbCdeF_1",
            "card_img/1932460416505282560/AbCdeF_1/extra",
            "amplify_video_thumb/1932460416505282560/pu/img/AbCdefGhIjKlMnOp",
            "ext_tw_video_thumb/1932460416505282560/pr/img/AbCdefGhIjKlMnOp",
            "tweet_video_thumb/Ab_-01DefGhIjKl%2Fextra",
        ] {
            let url = format!("https://pbs.twimg.com/{path}?format=jpg&name=large");
            assert_eq!(small_x_image_url(&url), None, "{url}");
        }
    }

    #[test]
    fn reduces_only_explicit_large_x_avatars() {
        let base = "https://pbs.twimg.com/profile_images/1932460416505282560/Ab_Cde-1";
        for format in ["jpg", "jpeg", "png", "webp"] {
            assert_eq!(
                small_x_image_url(&format!("{base}_400x400.{format}")),
                Some(format!("{base}_200x200.{format}"))
            );
        }
        for suffix in [
            ".jpg",
            "_normal.jpg",
            "_bigger.jpg",
            "_200x200.jpg",
            "_400x400.gif",
            "_400x400.jpg?token=123",
            "_400x400.jpg#original",
            "_400x400.jpg/extra",
        ] {
            assert_eq!(small_x_image_url(&format!("{base}{suffix}")), None);
        }
        assert_eq!(
            small_x_image_url("https://pbs.twimg.com/profile_banners/1/123/1500x500"),
            None
        );
    }

    #[test]
    fn x_image_sizing_respects_image_viewers_and_compatibility() {
        let url = |raw| Url::parse(raw).unwrap();
        let page = url("https://x.com/home");
        let origin = url("https://x.com/");
        let viewer = url("https://x.com/astrabrowser/status/123/photo/1");
        let mut settings = Settings {
            lightweight_x: true,
            ..Settings::default()
        };
        assert!(x_image_from_timeline(&page, &origin, &settings));
        assert!(x_image_from_timeline(&page, &page, &settings));
        let search = url("https://x.com/search?q=video");
        assert!(x_image_from_timeline(&search, &search, &settings));
        for route in [
            "https://x.com/explore",
            "https://x.com/home#photo",
            "https://x.com/i/redirect",
            "https://x.com/?q=timeline",
        ] {
            assert!(!x_image_from_timeline(&page, &url(route), &settings));
        }
        assert!(!x_image_from_timeline(
            &search,
            &url("https://x.com/search?q=photo"),
            &settings
        ));
        assert!(!x_image_from_timeline(&viewer, &origin, &settings));
        assert!(!x_image_from_timeline(&page, &viewer, &settings));
        assert!(!x_image_from_timeline(
            &page,
            &url("https://twitter.com/"),
            &settings
        ));
        assert!(!x_image_from_timeline(
            &url("https://news.example/home"),
            &origin,
            &settings
        ));
        settings.compatibility_sites.insert("https://x.com".into());
        assert!(!x_image_from_timeline(&page, &origin, &settings));
        let twitter = url("https://twitter.com/home");
        assert!(x_image_from_timeline(&twitter, &twitter, &settings));
        settings.lightweight_x = false;
        assert!(!x_image_from_timeline(&twitter, &twitter, &settings));
    }

    #[test]
    fn lean_artwork_preserves_players_and_catalogs() {
        let skip = |page: &str, image: &str| {
            super::player_artwork(
                &url::Url::parse(page).unwrap(),
                &url::Url::parse(image).unwrap(),
            )
        };
        let watch = "https://www.youtube.com/watch?v=abcdefghijk";
        let thumb = "https://i.ytimg.com/vi/other123456/hqdefault.jpg";
        assert!(skip(watch, thumb));
        assert!(!skip(
            watch,
            "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg"
        ));
        assert!(!skip(
            watch,
            "https://i.ytimg.com/sb/other123456/storyboard.jpg"
        ));
        assert!(!skip(
            "https://www.youtube.com/results?search_query=video",
            thumb
        ));
        let art = "https://static-cdn.jtvnw.net/previews-ttv/live_user_other-150x80.jpg";
        assert!(skip("https://www.twitch.tv/test", art));
        assert!(!skip("https://www.twitch.tv/directory", art));
        assert!(!skip("https://www.twitch.tv.example/test", art));
    }

    fn blocks(uri: &str, rules: &[String]) -> bool {
        blocked(&uri.encode_utf16().collect::<Vec<_>>(), rules, None)
    }

    #[test]
    fn navigations_are_exempt() {
        assert!(!subresource(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT));
        assert!(!subresource(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL));
        assert!(subresource(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT));
        assert!(subresource(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE));
        assert!(subresource(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH));
    }

    #[test]
    fn ad_filter_is_independent_and_respects_domain_boundaries() {
        use super::{ad_host, enabled, PreferenceSnapshot, AD_HOSTS};
        assert!(AD_HOSTS.windows(2).all(|pair| pair[0] < pair[1]));
        for host in AD_HOSTS {
            assert!(ad_host(host));
            assert!(ad_host(&format!("cdn.{host}")));
            assert!(!ad_host(&format!("fake{host}")));
            assert!(!ad_host(&format!("{host}.example")));
        }
        let mut prefs = PreferenceSnapshot::default();
        assert!(!enabled(&prefs));
        prefs.settings.block_ads = true;
        assert!(enabled(&prefs));
        prefs.settings.block_known_trackers = true;
        prefs.settings.block_ads = false;
        assert!(enabled(&prefs));
    }

    #[test]
    fn only_host_labels_match() {
        let rules = ["ads.example".to_owned()];
        for uri in [
            "https://ads.example/script.js",
            "http://a.b.ADS.example.:8080/img",
            "https://good.example@ads.example/",
        ] {
            assert!(blocks(uri, &rules), "{uri}");
        }
        for uri in [
            "https://badads.example/",
            "https://ads.example.other/",
            "https://ads.example@good.example/",
            "https://good.example/ads.example?host=ads.example",
            "wss://ads.example/",
            "blob:https://ads.example/id",
            "file://ads.example/image",
            "ads.example",
        ] {
            assert!(!blocks(uri, &rules), "{uri}");
        }
    }

    #[test]
    fn ordinary_domains_use_the_borrowed_authority() {
        let mut buffer = [0; MAX_DOMAIN_WITH_ROOT_DOT];
        for uri in [
            "https://SUB.Ads.Example./🦀",
            "http://sub.ads.example?where=good.example",
            "https://sub.ads.example#@good.example",
            "https://sub.ads.example",
        ] {
            let wide: Vec<_> = uri.encode_utf16().collect();
            assert_eq!(
                ascii_domain(&wide, &mut buffer),
                Some("sub.ads.example"),
                "{uri}"
            );
        }
    }

    #[test]
    fn unusual_authorities_keep_whatwg_host_semantics() {
        let rules = ["ads.example".into(), "127.0.0.1".into()];
        let mut buffer = [0; MAX_DOMAIN_WITH_ROOT_DOT];
        for (uri, expected) in [
            ("https://%61ds.example/", true),
            ("https://ads.example:443/", true),
            ("https://ads.example:65536/", false),
            ("https://ads.example@good.example/", false),
            (r"https://ads.example\@good.example/", true),
            ("https://sub。ads.example/", true),
            ("https://xn--.ads.example/", false),
            ("http://0x7f.1/", true),
            ("https://ads.123/", false),
        ] {
            let wide: Vec<_> = uri.encode_utf16().collect();
            assert_eq!(ascii_domain(&wide, &mut buffer), None, "{uri}");
            assert_eq!(blocked(&wide, &rules, None), expected, "{uri}");
        }
    }

    #[test]
    fn addresses_are_exact_and_canonical() {
        let rules = ["127.0.0.1".into(), "[::1]".into()];
        assert!(blocks("http://127.0.0.1:9100/", &rules));
        assert!(blocks("https://[0:0:0:0:0:0:0:1]/", &rules));
        assert!(!blocks("https://[::2]/", &rules));
        assert!(!blocks("http://127.0.0.2/", &rules));
        assert!(!blocks("http://127.0.0.1/", &["0.0.1".into()]));
    }

    #[test]
    fn changes_use_the_current_ascii_rules() {
        let mut rules = vec![];
        let uri = "https://sub.bücher.example/";
        assert!(!blocks(uri, &rules));
        rules.push("xn--bcher-kva.example".into());
        assert!(blocks(uri, &rules));
        rules[0] = "other.example".into();
        assert!(!blocks(uri, &rules));
    }

    #[test]
    fn tracker_preset_is_opt_in_and_exceptions_only_override_the_preset() {
        let uri: Vec<_> = "https://region1.google-analytics.com/g/collect"
            .encode_utf16()
            .collect();
        let exception = ["google-analytics.com".into()];
        assert!(!blocked(&uri, &[], None));
        assert!(blocked(&uri, &[], Some(&[])));
        assert!(!blocked(&uri, &[], Some(&exception)));
        assert!(blocked(&uri, &exception, Some(&exception)));

        let unrelated: Vec<_> = "https://fake-google-analytics.com/g/collect"
            .encode_utf16()
            .collect();
        assert!(!blocked(&unrelated, &[], Some(&[])));
    }

    #[test]
    fn tracker_preset_covers_every_sorted_rule_at_dns_boundaries() {
        assert!(KNOWN_TRACKER_HOSTS.windows(2).all(|pair| pair[0] < pair[1]));
        for &rule in KNOWN_TRACKER_HOSTS {
            assert!(preset_tracker(rule, &[]), "{rule}");
            let nested = format!("events.{}.{rule}", "a".repeat(63));
            assert!(preset_tracker(&nested, &[]), "{nested}");
            assert!(!preset_tracker(&nested, &[rule.to_owned()]), "{nested}");
            assert!(!preset_tracker(&format!("fake-{rule}"), &[]), "{rule}");
            assert!(!preset_tracker(&format!("{rule}.example"), &[]), "{rule}");
        }
    }
}
