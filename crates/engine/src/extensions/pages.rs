//! Package paths for opening pages declared by a reviewed unpacked extension.

use super::Manifest;

const MAX_PATH_BYTES: usize = 1_024;
const MAX_PATH_PARTS: usize = 32;
const MAX_PART_BYTES: usize = 255;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageKind {
    Options,
    Popup,
}

/// Validated page declarations from the manifest used for package review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pages {
    options: Option<PackagePage>,
    popup: Option<PackagePage>,
    popup_needs_review: bool,
}

impl Pages {
    pub(super) fn from_manifest(manifest: &Manifest) -> Self {
        let options = manifest
            .options
            .declared_path()
            .and_then(PackagePage::parse);
        let popup = manifest
            .action
            .as_ref()
            .and_then(|action| action.default_popup.as_deref())
            .and_then(PackagePage::parse_popup);
        Self {
            options,
            popup,
            popup_needs_review: false,
        }
    }

    /// Treat profile storage as untrusted. A popup hash route needs a fresh
    /// manifest review because the route can select a different in-page action.
    pub fn restore([options, popup]: &[Option<String>; 2]) -> Self {
        let declaration = popup.as_deref();
        let popup = declaration.and_then(PackagePage::parse);
        let popup_needs_review =
            popup.is_none() && declaration.and_then(PackagePage::parse_popup).is_some();
        Self {
            options: options.as_deref().and_then(PackagePage::parse),
            popup,
            popup_needs_review,
        }
    }

    /// A saved action route can be displayed as needing review, but cannot open.
    pub fn popup_needs_review(&self) -> bool {
        self.popup_needs_review
    }

    /// For inspecting a fresh package. Never use a stored hash route as approval.
    pub fn supports_popup_declaration(path: &str) -> bool {
        PackagePage::parse_popup(path).is_some()
    }

    pub fn paths(&self) -> [Option<String>; 2] {
        [
            self.options.as_ref().map(|p| p.0.clone()),
            self.popup.as_ref().map(|p| p.0.clone()),
        ]
    }

    pub fn has(&self, kind: PageKind) -> bool {
        self.page(kind).is_some()
    }

    /// Build a page URL using the ID that WebView2 returned for this package.
    pub fn extension_url(&self, installed_id: &str, kind: PageKind) -> Option<String> {
        if installed_id.len() != 32 || !installed_id.bytes().all(|byte| matches!(byte, b'a'..=b'p'))
        {
            return None;
        }
        let path = &self.page(kind)?.0;
        Some(format!("chrome-extension://{installed_id}/{path}"))
    }

    fn page(&self, kind: PageKind) -> Option<&PackagePage> {
        match kind {
            PageKind::Options => self.options.as_ref(),
            PageKind::Popup => self.popup.as_ref(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PackagePage(String);

impl PackagePage {
    fn parse(path: &str) -> Option<Self> {
        Self::validate_document(path)?;
        Some(Self(path.to_owned()))
    }

    fn parse_popup(path: &str) -> Option<Self> {
        let Some((document, route)) = path.split_once("#/") else {
            return Self::parse(path);
        };
        // A hash route stays in the reviewed HTML document. Use only literal
        // URL characters so WebView2 can compare the exact approved address.
        if path.len() > MAX_PATH_BYTES
            || !route
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !route.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'-' | b'_' | b'/' | b'?' | b'&' | b'=')
            })
        {
            return None;
        }
        Self::validate_document(document)?;
        Some(Self(path.to_owned()))
    }

    fn validate_document(path: &str) -> Option<()> {
        if path.len() > MAX_PATH_BYTES || path.contains("__MSG_") {
            return None;
        }

        let mut parts = path.split('/');
        let file_name = parts.next_back()?;
        let (stem, suffix) = file_name.rsplit_once('.')?;
        if stem.is_empty()
            || !(suffix.eq_ignore_ascii_case("html") || suffix.eq_ignore_ascii_case("htm"))
            || !package_path_part(file_name)
        {
            return None;
        }
        if parts.clone().count() >= MAX_PATH_PARTS || !parts.all(package_path_part) {
            return None;
        }
        Some(())
    }
}

pub(super) fn package_path_part(part: &str) -> bool {
    // Keep URL and Win32 path interpretations aligned by accepting only these ASCII bytes.
    if part.is_empty()
        || part.len() > MAX_PART_BYTES
        || part.ends_with('.')
        || !part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return false;
    }

    // Windows treats device names as reserved even with an extension.
    let stem = part.split('.').next().unwrap_or_default();
    let reserved = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(name));
    let numbered_device = stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit() && {
        let prefix = &stem[..3];
        prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT")
    };
    !reserved && !numbered_device
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn stored_settings_require_fresh_validation() {
        let pages = Pages::restore(&[Some("../admin.html".into()), Some("ui/popup.html".into())]);
        assert!(!pages.has(PageKind::Options));
        assert_eq!(pages.paths(), [None, Some("ui/popup.html".into())]);
        assert_eq!(Pages::restore(&pages.paths()), pages);
    }

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    fn reviewed_pages(declarations: Value) -> Pages {
        let mut manifest = json!({
            "manifest_version": 3,
            "name": "Local extension",
            "version": "1.0"
        });
        manifest
            .as_object_mut()
            .unwrap()
            .extend(declarations.as_object().unwrap().clone());
        Pages::from_manifest(&serde_json::from_value(manifest).unwrap())
    }

    #[test]
    fn builds_urls_for_the_requested_reviewed_page_kind() {
        let pages = reviewed_pages(json!({
            "options_ui": {"page": "ui.v2/settings_panel.HTML"},
            "options_page": "old-settings.html",
            "action": {"default_popup": "toolbar/menu-main.htm"}
        }));
        assert!(pages.has(PageKind::Options));
        assert!(pages.has(PageKind::Popup));
        assert_eq!(
            pages.extension_url(ID, PageKind::Options),
            Some(format!("chrome-extension://{ID}/ui.v2/settings_panel.HTML"))
        );
        assert_eq!(
            pages.extension_url(ID, PageKind::Popup),
            Some(format!("chrome-extension://{ID}/toolbar/menu-main.htm"))
        );
    }

    #[test]
    fn opens_the_reviewed_seventv_popup_route_in_its_package_document() {
        let popup = "index.html#/popup?noheader=1";
        let pages = reviewed_pages(json!({
            "action": { "default_popup": popup },
            "options_ui": { "page": popup }
        }));
        assert_eq!(
            pages.extension_url(ID, PageKind::Popup),
            Some(format!("chrome-extension://{ID}/{popup}"))
        );
        assert!(!pages.has(PageKind::Options));
        assert!(!pages.popup_needs_review());
        let restored = Pages::restore(&pages.paths());
        assert!(!restored.has(PageKind::Popup));
        assert!(restored.popup_needs_review());

        for popup in [
            "../index.html#/popup",
            "ui/%2findex.html#/popup",
            "index.html?other=1#/popup",
            "index.html#//example.com",
            "index.html#/popup#next",
            "index.html#/popup?next=https://example.com",
            "index.html#/popup?next=%2f",
            "index.html#/popup\n",
            "index.html#/",
        ] {
            let pages = reviewed_pages(json!({"action": {"default_popup": popup}}));
            assert!(!pages.has(PageKind::Popup), "{popup:?}");
            let stored = [None, Some(popup.into())];
            assert!(!Pages::restore(&stored).popup_needs_review(), "{popup:?}");
        }
    }

    #[test]
    fn uses_legacy_options_only_in_the_absence_of_a_modern_declaration() {
        let legacy = reviewed_pages(json!({"options_page": "legacy.html"}));
        assert_eq!(
            legacy.extension_url(ID, PageKind::Options),
            Some(format!("chrome-extension://{ID}/legacy.html"))
        );
        assert!(!legacy.has(PageKind::Popup));
        assert!(legacy.extension_url(ID, PageKind::Popup).is_none());

        for options in [
            json!({}),
            json!({"page": ""}),
            json!({"page": "../evil.html"}),
        ] {
            let pages = reviewed_pages(json!({
                "options_ui": options,
                "options_page": "legacy.html"
            }));
            assert!(!pages.has(PageKind::Options));
            assert!(pages.extension_url(ID, PageKind::Options).is_none());
        }
    }

    #[test]
    fn rejects_paths_that_may_escape_or_alias_the_package() {
        for path in [
            "",
            "https://example.com/page.html",
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/page.html",
            "/page.html",
            "//example.com/page.html",
            r"\\example.com\page.html",
            "C:/page.html",
            "C:page.html",
            r"ui\page.html",
            "ui//page.html",
            "./page.html",
            "ui/../page.html",
            "ui./page.html",
            "ui /page.html",
            "ui/page.html/",
            "ui%2fpage.html",
            "%2e%2e/page.html",
            "ui%5cpage.html",
            "ui/%252epage.html",
            "ui/page.html?settings",
            "ui/page.html#settings",
            "ui/page.html;settings",
            "ui/page.html:stream",
            "ui/page\n.html",
            "ui/page\0.html",
            "ui/page\t.html",
            "ui/pagé.html",
            "ui/page.js",
            "ui/.html",
            "ui/page.html.",
            "ui/CON.html",
            "prn/page.html",
            "ui/AuX.any/page.html",
            "ui/NuL.htm",
            "ui/com9.backup/page.html",
            "lpt1/page.html",
            "ui/COM¹.htm",
            "ui/CONIN$.html",
            "PROGRA~1/page.html",
            "__MSG_folder__/page.html",
        ] {
            let pages = reviewed_pages(json!({"action": {"default_popup": path}}));
            assert!(
                pages.extension_url(ID, PageKind::Popup).is_none(),
                "{path:?}"
            );
        }
    }

    #[test]
    fn bounds_path_and_segment_lengths() {
        let short_segments = "a/".repeat(MAX_PATH_PARTS - 1);
        assert!(PackagePage::parse(&format!("{short_segments}page.html")).is_some());
        assert!(PackagePage::parse(&format!("{short_segments}a/page.html")).is_none());

        let segment = "a".repeat(MAX_PART_BYTES);
        assert!(PackagePage::parse(&format!("{segment}/page.html")).is_some());
        assert!(PackagePage::parse(&format!("{segment}a/page.html")).is_none());

        let directories = format!("{segment}/{segment}/{segment}/a/");
        let file_name = "a".repeat(MAX_PART_BYTES - ".html".len() - 1);
        let max_path = format!("{directories}{file_name}.html");
        assert_eq!(max_path.len(), MAX_PATH_BYTES);
        assert!(PackagePage::parse(&max_path).is_some());
        assert!(PackagePage::parse(&format!("{directories}{file_name}a.html")).is_none());
    }

    #[test]
    fn requires_an_exact_webview2_installed_id() {
        let pages = reviewed_pages(json!({"options_page": "page.html"}));
        for id in [
            &ID[..31],
            "abcdefghijklmnopabcdefghijklmnopa",
            "abcdefghijklmnopabcdefghijklmnoq",
            "Abcdefghijklmnopabcdefghijklmnop",
            "abcdefghijklmnopabcdefghijklmno1",
            "abcdefghijklmnopabcdefghijklmno/",
            "abcdefghijklmnopabcdefghijklmno@",
            "abcdefghijklmnopabcdefghijklmn%",
            "abcdefghijklmnopabcdefghijklmnø",
        ] {
            assert!(
                pages.extension_url(id, PageKind::Options).is_none(),
                "{id:?}"
            );
        }
    }
}
