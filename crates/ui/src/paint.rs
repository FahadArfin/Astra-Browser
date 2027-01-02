mod backdrop;
mod gpu_icons;
mod gpu_text;
mod resident;
pub use resident::ChromeSurface;

use super::{home, icons, layout::group_title, px, rect, Layout, TabMotion};
use model::{Action, Group, Settings, Tab, Window};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashSet,
    mem::size_of,
    ptr::null_mut,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::*,
        System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::{
                IsZoomed, SystemParametersInfoW, HTCLOSE, HTMAXBUTTON, HTMINBUTTON,
                SPI_GETHIGHCONTRAST,
            },
        },
    },
};

// Colors in the model and palette are 0xRRGGBB. Win32 uses 0xBBGGRR.
fn rgb(c: u32) -> u32 {
    (c & 0xff00) | ((c & 0xff) << 16) | ((c >> 16) & 0xff)
}

fn blend(a: u32, b: u32, percent: u32) -> u32 {
    let channel = |shift: u32| {
        ((((a >> shift) & 255) * (100 - percent) + ((b >> shift) & 255) * percent) / 100) << shift
    };
    channel(16) | channel(8) | channel(0)
}

fn tab_ease(t: u32) -> u32 {
    (t * t * (300 - 2 * t) + 5000) / 10000
}

fn luminance(color: u32) -> f64 {
    let channel = |shift: u32| {
        let srgb = f64::from((color >> shift) & 255) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn group_color(group: &Group, p: Palette) -> u32 {
    if p.high {
        return p.ink;
    }
    group_tint(&group.color, p)
}

fn group_tint(hex: &str, p: Palette) -> u32 {
    let color = u32::from_str_radix(hex.trim().trim_start_matches('#'), 16)
        .ok()
        .filter(|value| *value <= 0xFFFFFF)
        .unwrap_or(p.accent);
    let tray = luminance(p.tray) + 0.05;
    // Retain the saved hue where it has enough contrast against the strip.
    for amount in [0, 16, 32, 48, 64, 80] {
        let adjusted = blend(color, p.ink, amount);
        let foreground = luminance(adjusted) + 0.05;
        if foreground.max(tray) >= 3.0 * foreground.min(tray) {
            return adjusted;
        }
    }
    p.ink
}

pub fn high_contrast() -> bool {
    let mut info = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            (&mut info as *mut HIGHCONTRASTW).cast(),
            0,
        ) != 0
            && info.dwFlags & HCF_HIGHCONTRASTON != 0
    }
}

pub fn dark(s: &Settings) -> bool {
    resolve_dark(s, high_contrast())
}

pub fn system_dark() -> bool {
    resolve_system_dark(high_contrast())
}

fn resolve_dark(s: &Settings, high: bool) -> bool {
    if !high && s.theme.eq_ignore_ascii_case("dark") {
        return true;
    }
    if !high && s.theme.eq_ignore_ascii_case("light") {
        return false;
    }
    resolve_system_dark(high)
}

fn resolve_system_dark(high: bool) -> bool {
    if high {
        let color = unsafe { GetSysColor(COLOR_WINDOW) };
        return ((color & 255) * 299 + ((color >> 8) & 255) * 587 + ((color >> 16) & 255) * 114)
            < 128000;
    }
    let mut enabled = 1u32;
    let mut n = 4;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut enabled as *mut u32).cast(),
            &mut n,
        ) == 0
            && enabled == 0
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) dark: bool,
    pub(crate) high: bool,
    pub(crate) tray: u32,
    pub(crate) surface: u32,
    pub(crate) field: u32,
    pub(crate) ink: u32,
    pub(crate) sub: u32,
    pub(crate) edge: u32,
    pub(crate) accent: u32,
    pub(crate) hover: u32,
    pub(crate) hover_text: u32,
}

impl Palette {
    pub(crate) fn new(s: &Settings, private: bool, high: bool) -> Self {
        let dark = resolve_dark(s, high);
        if high {
            let system = |index| rgb(unsafe { GetSysColor(index) });
            let bg = system(COLOR_WINDOW);
            let fg = system(COLOR_WINDOWTEXT);
            return Self {
                dark,
                high: true,
                tray: bg,
                surface: bg,
                field: bg,
                ink: fg,
                sub: fg,
                edge: fg,
                accent: system(COLOR_HIGHLIGHT),
                hover: system(COLOR_HIGHLIGHT),
                hover_text: system(COLOR_HIGHLIGHTTEXT),
            };
        }
        Self::standard(s, private, dark)
    }

    fn for_home(self, s: &Settings, private: bool) -> Self {
        // Wallpaper and its foreground always use a matched palette. The
        // rest of the frame continues to follow the browser theme.
        match s.new_tab_background.as_str() {
            "night" if !self.high && !self.dark => Self::standard(s, private, true),
            "dawn" if !self.high && self.dark => Self::standard(s, private, false),
            _ => self,
        }
    }

    fn standard(s: &Settings, private: bool, dark: bool) -> Self {
        let accent = if private { 0x8150C9 } else { s.accent };
        if dark {
            Self {
                dark,
                high: false,
                tray: if private { 0x251C35 } else { 0x18191D },
                surface: 0x222429,
                field: 0x17181C,
                ink: 0xF3F4F6,
                sub: 0xB5B9C3,
                edge: 0x3C3F47,
                accent: blend(accent, 0xFFFFFF, 41),
                hover: 0x34373F,
                hover_text: 0xFFFFFF,
            }
        } else {
            Self {
                dark,
                high: false,
                tray: if private { 0xEEE7F9 } else { 0xEDEFF2 },
                surface: 0xF9FAFB,
                field: 0xFFFFFF,
                ink: 0x20242C,
                sub: 0x555E6D,
                edge: 0xD2D6DE,
                accent,
                hover: 0xE1E5EB,
                hover_text: 0x20242C,
            }
        }
    }
}

/// Foreground and background COLORREFs for WM_CTLCOLOREDIT.
pub fn address_colors(s: &Settings) -> (u32, u32) {
    let p = Palette::new(s, false, high_contrast());
    (rgb(p.ink), rgb(p.field))
}

// These cues describe the active tab's address. The site dialog obtains
// connection and certificate details from WebView2 on demand.
#[derive(Debug, PartialEq, Eq)]
enum SiteCue {
    NewTab,
    Settings,
    Servo,
    Unknown,
    Failed,
    Http,
    CheckHost,
    Https,
}

const SETTINGS_GLYPH: &str = "\u{e713}";

struct SiteAddress {
    url: url::Url,
    encoded_host: bool,
}

fn site_cue(tab: Option<&Tab>) -> (SiteCue, Option<SiteAddress>) {
    if tab.is_some_and(|tab| tab.servo) {
        return (SiteCue::Servo, None);
    }
    let Some(tab) = tab.filter(|tab| !tab.url.is_empty()) else {
        return (SiteCue::NewTab, None);
    };
    if tab.url == model::SETTINGS_URL {
        return (SiteCue::Settings, None);
    }
    let Some(url) = model::navigation::web_url(&tab.url) else {
        return (SiteCue::Unknown, None);
    };
    let host = url.host_str().unwrap_or_default();
    // Never display only a prefix of an overlong, potentially misleading host.
    if host.len() > 254 {
        return (SiteCue::Unknown, None);
    }
    let encoded_host = host.split('.').any(|label| label.starts_with("xn--"))
        || tab.url.split_once("://").is_some_and(|(_, rest)| {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            !authority.is_ascii() || authority.contains('%')
        });
    let cue = if tab.failed {
        SiteCue::Failed
    } else if url.scheme() == "http" {
        SiteCue::Http
    } else if encoded_host {
        SiteCue::CheckHost
    } else {
        SiteCue::Https
    };
    (cue, Some(SiteAddress { url, encoded_host }))
}

pub fn site_tooltip(tab: Option<&Tab>) -> String {
    const CHECK_HOST: &str =
        "Check the spelling of this encoded domain before sharing information.";
    let (cue, address) = site_cue(tab);
    let details = match cue {
        SiteCue::NewTab => return "New tab · No site connection".into(),
        SiteCue::Settings => return "Astra Settings · Browser page".into(),
        SiteCue::Servo => {
            let address = tab
                .and_then(Tab::servo_launch_address)
                .unwrap_or_else(|| "WebRust2".into());
            return format!(
                "{address}\r\nAstra cannot verify the displayed page address or connection."
            );
        }
        SiteCue::Unknown => {
            return "Cannot identify this site. Avoid entering sensitive information.".into();
        }
        SiteCue::Failed => "Page failed to load. Open Site information for details.",
        SiteCue::Http => "HTTP is unencrypted. Avoid entering passwords or payment details.",
        SiteCue::CheckHost => CHECK_HOST,
        SiteCue::Https => "HTTPS address. Open site information to check the connection.",
    };
    let Some(address) = address else {
        return details.into();
    };
    // The validated URL has no userinfo. Exclude the path, query and fragment.
    let origin = &address.url[..url::Position::BeforePath];
    if address.encoded_host && cue != SiteCue::CheckHost {
        format!("{details}\r\n{CHECK_HOST}\r\n{origin}")
    } else {
        format!("{details}\r\n{origin}")
    }
}

fn inset(r: RECT, x: i32, y: i32) -> RECT {
    rect(r.left + x, r.top + y, r.right - x, r.bottom - y)
}
fn overlaps(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

fn intersection(a: RECT, b: RECT) -> Option<RECT> {
    let r = rect(
        a.left.max(b.left),
        a.top.max(b.top),
        a.right.min(b.right),
        a.bottom.min(b.bottom),
    );
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabDormancy {
    Sleeping,
    Unloaded,
}

impl TabDormancy {
    pub fn of(tab: &Tab) -> Option<Self> {
        if tab.failed || tab.loading {
            None
        } else if tab.discarded {
            Some(Self::Unloaded)
        } else if tab.sleeping {
            Some(Self::Sleeping)
        } else {
            None
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Sleeping => "Sleeping · resumes when selected",
            Self::Unloaded => "Unloaded · reloads when selected",
        }
    }
}

#[derive(Clone, Copy)]
struct GroupHint {
    dragged: u64,
    target: u64,
    color: u32,
    level: u32,
    ready: bool,
}

impl GroupHint {
    fn includes(self, id: u64) -> bool {
        self.dragged == id || self.target == id
    }
}

#[derive(Clone, Copy)]
struct GroupTint {
    group: u64,
    dragged: u64,
    color: u32,
    level: u32,
}

struct ChromeState<'a> {
    group_tints: [Option<GroupTint>; 2],
    grouping: Option<GroupHint>,
    selection: Option<(u64, u32)>,
    active_left: Option<i32>,
    window: &'a Window,
    toolbar_extensions: &'a [model::ToolbarExtension],
    site_muted_tabs: &'a HashSet<u64>,
    selected_tabs: &'a HashSet<u64>,
    hover: Option<Action>,
    hover_level: &'a dyn Fn(Action) -> u32,
    private: bool,
    focus_level: u32,
    load_progress: Option<u32>,
}

impl ChromeState<'_> {
    fn address_layers(
        &self,
        r: RECT,
        p: Palette,
        dpi: u32,
    ) -> impl Iterator<Item = (RECT, i32, u32)> + Clone {
        let hover = (self.hover_level)(Action::FocusAddress);
        let edge = blend(p.edge, p.sub, 38 * hover / 100);
        let focus = self.focus_level;
        let idle_width = px(1, dpi).max(1);
        let focused_width = px(2, dpi).max(idle_width);
        let width = if focus == 0 {
            idle_width
        } else {
            focused_width
        };
        let accent = if p.high && p.accent == p.field {
            p.ink
        } else {
            p.accent
        };
        // Fade the extra stroke pixels through the field color. Both renderers
        // retain the native shape and widths at the transition endpoints.
        [
            Some((r, 8, blend(edge, accent, focus))),
            (focused_width > idle_width && (1..100).contains(&focus)).then(|| {
                (
                    inset(r, idle_width, idle_width),
                    7,
                    blend(p.field, accent, focus),
                )
            }),
            Some((
                inset(r, width, width),
                if focus == 0 { 7 } else { 6 },
                p.field,
            )),
        ]
        .into_iter()
        .flatten()
    }
}

// Antialias the address field in Direct2D. Draw the surrounding flat toolbar
// directly to the paint DC so it does not take space in the DC target's bitmap.
mod accelerated {
    use super::{overlaps, px, rect, ChromeState, Layout, Palette, RectVisible, HDC, RECT};
    use windows::Win32::Graphics::Direct2D::{Common::*, *};

    fn color(rgb: u32) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: ((rgb >> 16) & 255) as f32 / 255.0,
            g: ((rgb >> 8) & 255) as f32 / 255.0,
            b: (rgb & 255) as f32 / 255.0,
            a: 1.0,
        }
    }

    // The DC target draws to an internal BGRA bitmap before copying to GDI.
    // Limit each address-field strip to 512 KiB of pixels even at high DPI.
    const MAX_TILE_PIXELS: u32 = 512 * 256;

    // Keep the surface bounded on wide, high-DPI monitors. Group equal
    // sizes together so BindDC can reuse its backing store. Even when the
    // width is indivisible, the size changes at most once per pass.
    fn address_tiles(area: RECT, max_side: u32) -> Option<impl Iterator<Item = RECT>> {
        let width = area.right.checked_sub(area.left)?;
        let height = area.bottom.checked_sub(area.top)?;
        if width <= 0 || height <= 0 || height as u32 > max_side {
            return None;
        }
        let limit = max_side.min(MAX_TILE_PIXELS / height as u32);
        if limit == 0 {
            return None;
        }
        let count = (width as u32).div_ceil(limit);
        // Preserve the previously supported span after lowering the pixel
        // cap. A half-cap tile can round down to one-third the old width.
        if count > 96 {
            return None;
        }
        let count = count as i32;
        let step = width / count;
        let extra = width % count;
        Some((0..count).map(move |i| {
            let left = area.left + i * step + i.min(extra);
            let right = left + step + i32::from(i < extra);
            rect(left, area.top, right, area.bottom)
        }))
    }

    #[test]
    fn address_tiles_partition_high_dpi_and_partial_updates() {
        for (area, side, count) in [
            (rect(20, 40, 1220, 86), 4096, 1),
            (rect(0, 60, 3840, 129), 4096, 3),
            (rect(27, 90, 7708, 228), 8192, 9),
            (rect(11, 33, 4110, 66), 2048, 3),
        ] {
            let mut tiles = address_tiles(area, side).unwrap();
            let mut x = area.left;
            for _ in 0..count {
                let tile = tiles.next().unwrap();
                assert_eq!(
                    (tile.left, tile.top, tile.bottom),
                    (x, area.top, area.bottom)
                );
                assert!(tile.right > x && (tile.right - x) as u32 <= side);
                assert!(super::pixels(tile) <= i64::from(MAX_TILE_PIXELS));
                x = tile.right;
            }
            assert_eq!(x, area.right);
            assert!(tiles.next().is_none());
        }
        assert!(address_tiles(rect(0, 0, 400, 40), 0).is_none());
        assert!(address_tiles(rect(0, 0, 400, 0), 4096).is_none());
        assert!(address_tiles(rect(0, 0, 400, 40), 32).is_none());
        assert!(address_tiles(rect(0, 0, 6208, 40), 64).is_none());
    }

    #[test]
    fn address_surface_excludes_flat_toolbar_and_other_damage() {
        use super::address_area;
        let mut layout = Layout::default();
        layout.toolbar = rect(0, 60, 3840, 129);
        layout.omnibox = rect(252, 67, 3480, 121);
        assert_eq!(
            super::pixels(address_area(&layout, layout.toolbar).unwrap()),
            super::pixels(layout.omnibox)
        );
        let area = address_area(&layout, rect(235, 70, 270, 136)).unwrap();
        assert_eq!(
            (area.left, area.top, area.right, area.bottom),
            (252, 70, 270, 121)
        );
        assert!(address_area(&layout, rect(0, 60, 252, 129)).is_none());
    }

    pub(super) unsafe fn address(
        dc: HDC,
        area: RECT,
        l: &Layout,
        dpi: u32,
        p: Palette,
        state: &ChromeState<'_>,
    ) -> Option<RECT> {
        let bar = l.toolbar;
        if l.omnibox.right - l.omnibox.left <= 2 * px(2, dpi) {
            return None;
        }
        let address = state.address_layers(l.omnibox, p, dpi);
        let tiles = address_tiles(area, 4096)?;
        let divider = rect(bar.left, bar.bottom - px(1, dpi), bar.right, bar.bottom);
        let mut submitted = false;
        for tile in tiles {
            if RectVisible(dc, &tile) == 0 {
                continue;
            }
            if !crate::vector::render(dc, tile, true, |surface, _, _| {
                let (target, brush) = (&surface.target, &surface.brush);
                // Translate the complete shapes, never round the corners
                // of individual tiles. The target clips at each seam.
                let local = |r: RECT| D2D_RECT_F {
                    left: (r.left - tile.left) as f32,
                    top: (r.top - tile.top) as f32,
                    right: (r.right - tile.left) as f32,
                    bottom: (r.bottom - tile.top) as f32,
                };
                target.Clear(Some(&color(p.surface)));
                if overlaps(divider, tile) {
                    brush.SetColor(&color(p.edge));
                    target.FillRectangle(&local(divider), brush);
                }
                for (r, radius, ink) in address.clone() {
                    if !overlaps(r, tile) {
                        continue;
                    }
                    let radius = px(radius, dpi) as f32;
                    brush.SetColor(&color(ink));
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: local(r),
                            radiusX: radius,
                            radiusY: radius,
                        },
                        brush,
                    );
                }
            }) {
                return None;
            }
            submitted = true;
        }
        if !submitted {
            return None;
        }
        Some(area)
    }
}

/// Release cached resources on the UI thread. The next paint recreates them.
pub fn release_paint_cache() {
    crate::text::release();
    crate::vector::release();
    home::release_wallpaper();
    crate::vector::release();
    icons::release_glyph_cache();
}

fn address_area(layout: &Layout, dirty: RECT) -> Option<RECT> {
    intersection(intersection(dirty, layout.toolbar)?, layout.omnibox)
}

#[derive(Clone, Copy)]
enum AddressPainter {
    Direct2d,
    Gdi,
    Fallback,
    Failed,
}

/// Visible address background updates for one native browser window.
#[derive(Clone, Copy, Default)]
pub struct AddressPaintStats {
    last: Option<AddressPainter>,
    direct2d: u32,
    gdi: u32,
    fallback: u32,
    failed: u32,
}

impl AddressPaintStats {
    fn record(&mut self, painter: AddressPainter) {
        self.last = Some(painter);
        let count = match painter {
            AddressPainter::Direct2d => &mut self.direct2d,
            AddressPainter::Gdi => &mut self.gdi,
            AddressPainter::Fallback => &mut self.fallback,
            AddressPainter::Failed => &mut self.failed,
        };
        *count = count.saturating_add(1);
    }

    pub fn summary(self) -> String {
        let last = match self.last {
            None => "No visible update yet",
            Some(AddressPainter::Direct2d) => "Direct2D hardware target",
            Some(AddressPainter::Gdi) => "GDI",
            Some(AddressPainter::Fallback) => "GDI fallback",
            Some(AddressPainter::Failed) => "Draw failed",
        };
        format!(
            "Native address background (this window)\nLast visible update    {last}\nUpdates since opening    Direct2D hardware {} · GDI {} · GDI fallback {} · failed {}\nShared Direct2D target    {}",
            self.direct2d,
            self.gdi,
            self.fallback,
            self.failed,
            crate::vector::backend()
        )
    }
}

#[test]
fn address_stats_distinguish_hardware_updates_and_gdi_paths() {
    let mut stats = AddressPaintStats::default();
    assert!(stats.summary().contains("No visible update yet"));
    stats.record(AddressPainter::Direct2d);
    stats.record(AddressPainter::Gdi);
    stats.record(AddressPainter::Failed);
    stats.record(AddressPainter::Fallback);
    stats.record(AddressPainter::Fallback);
    let report = stats.summary();
    assert!(report.contains("Last visible update    GDI fallback"));
    assert!(report.contains("Direct2D hardware 1 · GDI 1 · GDI fallback 2 · failed 1"));
}

#[derive(Clone, Copy)]
enum Face {
    Body,
    Strong,
    Small,
    Icon,
    Mini,
}

// Share lazily-created fonts across the regions of this WM_PAINT only.
// Every Canvas restores its DC before the handles are released.
struct PaintResources {
    fonts: [OnceCell<HFONT>; 5],
    text: RefCell<[u16; 512]>,
    buffer_dc: OnceCell<HDC>,
    glyphs: icons::GlyphPainter,
}

impl Face {
    fn font_spec(self) -> (i32, i32, *const u16) {
        match self {
            Face::Body => (14, 400, w!("Segoe UI")),
            Face::Strong => (14, 600, w!("Segoe UI")),
            Face::Small => (12, 600, w!("Segoe UI")),
            Face::Icon => (16, 400, w!("Segoe Fluent Icons")),
            Face::Mini => (12, 400, w!("Segoe Fluent Icons")),
        }
    }
}
impl PaintResources {
    fn font(&self, face: Face, dpi: u32) -> HFONT {
        let (size, weight, family) = face.font_spec();
        *self.fonts[face as usize].get_or_init(|| unsafe {
            CreateFontW(
                -px(size, dpi),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                0,
                0,
                // One coverage value per pixel prevents RGB fringes on tab text.
                if matches!(face, Face::Icon | Face::Mini) {
                    CLEARTYPE_QUALITY
                } else {
                    ANTIALIASED_QUALITY
                }
                .into(),
                DEFAULT_PITCH.into(),
                family,
            )
        })
    }
}

impl Drop for PaintResources {
    fn drop(&mut self) {
        if let Some(&dc) = self.buffer_dc.get().filter(|dc| !dc.is_null()) {
            unsafe { DeleteDC(dc) };
        }
        for &font in self.fonts.iter().filter_map(OnceCell::get) {
            if !font.is_null() {
                unsafe { DeleteObject(font) };
            }
        }
    }
}

struct Canvas<'a> {
    gpu: Option<&'a resident::Gpu<'a>>,
    dc: HDC,
    dpi: u32,
    colors: Palette,
    saved: i32,
    resources: &'a PaintResources,
    dirty: RECT,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabStyle {
    Static,
    Sliding,
    Lifted,
}

impl Drop for Canvas<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.gpu.is_none() {
                RestoreDC(self.dc, self.saved);
            }
        }
    }
}

impl<'a> Canvas<'a> {
    unsafe fn new(
        dc: HDC,
        dpi: u32,
        colors: Palette,
        resources: &'a PaintResources,
        dirty: RECT,
    ) -> Option<Self> {
        let saved = SaveDC(dc);
        if saved == 0 {
            return None;
        }
        SetBkMode(dc, TRANSPARENT as i32);
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(NULL_PEN));
        Some(Self {
            gpu: None,
            dc,
            dpi,
            colors,
            saved,
            resources,
            dirty,
        })
    }
    fn d(&self, dip: i32) -> i32 {
        px(dip, self.dpi)
    }
    fn fill(&self, r: RECT, color: u32) {
        if !overlaps(r, self.dirty) {
            return;
        }
        unsafe {
            if let Some(gpu) = self.gpu {
                gpu.ctx.FillRectangle(&resident::bounds(r), gpu.ink(color));
                return;
            }
            SetDCBrushColor(self.dc, rgb(color));
            FillRect(self.dc, &r, GetStockObject(DC_BRUSH));
        }
    }
    fn fill_outside(&self, r: RECT, cutout: RECT, color: u32) {
        let Some(r) = intersection(r, self.dirty) else {
            return;
        };
        let Some(inner) = intersection(r, cutout) else {
            self.fill(r, color);
            return;
        };
        for part in [
            rect(r.left, r.top, r.right, inner.top),
            rect(r.left, inner.bottom, r.right, r.bottom),
            rect(r.left, inner.top, inner.left, inner.bottom),
            rect(inner.right, inner.top, r.right, inner.bottom),
        ] {
            if part.left < part.right && part.top < part.bottom {
                self.fill(part, color);
            }
        }
    }
    fn rounded(&self, r: RECT, radius: i32, color: u32) -> bool {
        if r.right <= r.left || r.bottom <= r.top || !overlaps(r, self.dirty) {
            return false;
        }
        let diameter = self.d(radius * 2);
        unsafe {
            if let Some(gpu) = self.gpu {
                gpu.rounded(r, diameter as f32 / 2., color, false);
                return true;
            }
            if crate::vector::rounded(self.dc, r, diameter as f32 / 2., rgb(color), None) {
                return true;
            }
            SetDCBrushColor(self.dc, rgb(color));
            RoundRect(
                self.dc, r.left, r.top, r.right, r.bottom, diameter, diameter,
            ) != 0
        }
    }
    fn label(&self, mut r: RECT, text: &str, face: Face, color: u32, center: bool) {
        if r.right <= r.left || text.is_empty() || !overlaps(r, self.dirty) {
            return;
        }
        if let Some(gpu) = self.gpu {
            if !unsafe { gpu_text::label(gpu.ctx, gpu.ink(color), r, text, face, self.dpi, center) }
            {
                gpu.ok.set(false)
            }
            return;
        }
        // Bound work on page-provided titles and URLs.
        let mut units = self.resources.text.borrow_mut();
        let mut len = 0;
        for (slot, unit) in units.iter_mut().zip(text.encode_utf16()) {
            *slot = unit;
            len += 1;
        }
        if len == units.len() && (0xd800..=0xdbff).contains(&units[len - 1]) {
            len -= 1;
        }
        let flags = DT_NOPREFIX
            | DT_VCENTER
            | DT_SINGLELINE
            | if center {
                DT_CENTER
            } else {
                DT_LEFT | DT_END_ELLIPSIS
            };
        unsafe {
            SelectObject(self.dc, self.resources.font(face, self.dpi));
            SetTextColor(self.dc, rgb(color));
            crate::text::label(self.dc, &units[..len], &mut r, flags);
        }
    }
    fn glyph(&self, r: RECT, symbol: &str, color: u32, small: bool) {
        if !overlaps(r, self.dirty) {
            return;
        }
        let side = self.d(if small { 12 } else { 16 });
        if unsafe {
            if let Some(gpu) = self.gpu {
                gpu.icons
                    .borrow_mut()
                    .glyph(gpu.ctx, symbol, r, side, rgb(color))
            } else {
                self.resources
                    .glyphs
                    .draw(self.dc, symbol, r, side, rgb(color))
            }
        } {
            return;
        }
        self.label(
            r,
            symbol,
            if small { Face::Mini } else { Face::Icon },
            color,
            true,
        );
    }

    unsafe fn favicon(&self, id: u64, r: RECT, side: i32, bg: u32) -> bool {
        icons::get(id).is_some_and(|icon| self.favicon_image(&icon, r, side, bg))
    }

    unsafe fn favicon_image(
        &self,
        icon: &std::sync::Arc<icons::Icon>,
        r: RECT,
        side: i32,
        bg: u32,
    ) -> bool {
        if let Some(gpu) = self.gpu {
            gpu.icons.borrow_mut().favicon(gpu.ctx, icon, r, side)
        } else {
            icons::draw_image(self.dc, icon, r, side, bg)
        }
    }

    fn bookmark_button(
        &self,
        bounds: RECT,
        label: &str,
        glyph: &str,
        origin: Option<&str>,
        hover: u32,
    ) {
        let p = self.colors;
        let background = blend(p.surface, p.hover, hover);
        if hover != 0 {
            self.rounded(bounds, self.d(5), background);
        }
        let icon_bounds = rect(
            bounds.left + self.d(7),
            bounds.top,
            bounds.left + self.d(23),
            bounds.bottom,
        );
        let cached = origin.and_then(icons::bookmark).is_some_and(|icon| unsafe {
            self.favicon_image(&icon, icon_bounds, self.d(16), background)
        });
        if !cached {
            self.glyph(icon_bounds, glyph, blend(p.sub, p.hover_text, hover), false);
        }
        self.label(
            rect(
                bounds.left + self.d(29),
                bounds.top,
                bounds.right - self.d(5),
                bounds.bottom,
            ),
            label,
            Face::Small,
            blend(p.ink, p.hover_text, hover),
            false,
        );
    }
    fn focus_ring(&self, bounds: RECT) {
        let p = self.colors;
        let margin = self.d(1);
        let mut r = inset(bounds, margin, margin);
        unsafe {
            if let Some(gpu) = self.gpu {
                for stroke in 0..self.d(2) {
                    gpu.rounded(r, (self.d(6) - stroke) as f32, p.accent, true);
                    r = inset(r, 1, 1);
                }
                return;
            }
            let pen = SelectObject(self.dc, GetStockObject(DC_PEN));
            let brush = SelectObject(self.dc, GetStockObject(HOLLOW_BRUSH));
            for stroke in 0..self.d(2) {
                if r.left >= r.right || r.top >= r.bottom {
                    break;
                }
                let color = if !p.high {
                    p.accent
                } else if stroke == 0 {
                    p.ink
                } else {
                    p.field
                };
                let diameter = 2 * (self.d(6) - stroke);
                if !crate::vector::rounded_outline(self.dc, r, diameter as f32 / 2., rgb(color), 1.)
                {
                    SetDCPenColor(self.dc, rgb(color));
                    RoundRect(
                        self.dc, r.left, r.top, r.right, r.bottom, diameter, diameter,
                    );
                }
                r = inset(r, 1, 1);
            }
            SelectObject(self.dc, brush);
            SelectObject(self.dc, pen);
        }
    }

    fn dormancy_mark(&self, r: RECT, over_favicon: bool, fg: u32, bg: u32) {
        if !overlaps(r, self.dirty) {
            return;
        }
        let size = self
            .d(if over_favicon { 10 } else { 14 })
            .min(r.right - r.left)
            .min(r.bottom - r.top);
        if size < 6 {
            return;
        }
        let x = r.left + (r.right - r.left) / 2;
        let y = r.top + (r.bottom - r.top) / 2;
        let bounds = if over_favicon {
            // Sit at the lower right of the favicon within the same icon slot.
            let right = (x + self.d(10)).min(r.right);
            let bottom = (y + self.d(10)).min(r.bottom);
            rect(right - size, bottom - size, right, bottom)
        } else {
            let left = x - size / 2;
            let top = y - size / 2;
            rect(left, top, left + size, top + size)
        };
        let oval = |bounds: RECT, color| unsafe {
            if let Some(gpu) = self.gpu {
                gpu.oval(bounds, color);
            } else if !crate::vector::ellipse(self.dc, bounds, rgb(color), None) {
                SetDCBrushColor(self.dc, rgb(color));
                Ellipse(
                    self.dc,
                    bounds.left,
                    bounds.top,
                    bounds.right,
                    bounds.bottom,
                );
            }
        };
        if over_favicon {
            oval(bounds, bg);
        }
        // Cut an offset oval out of the filled oval to make a crescent.
        let unit = (size / 5).max(1);
        let crescent = rect(
            bounds.left + unit,
            bounds.top + unit,
            bounds.right - unit,
            bounds.bottom - unit,
        );
        oval(crescent, fg);
        oval(
            rect(
                crescent.left + unit,
                crescent.top - unit,
                crescent.right + unit,
                crescent.bottom - unit,
            ),
            bg,
        );
    }

    fn caption_controls(
        &self,
        l: &Layout,
        hot: u32,
        hover_level: &impl Fn(u32) -> u32,
        pressed: u32,
        maximized: bool,
    ) {
        let p = self.colors;
        for (r, code) in l.controls {
            if !overlaps(r, self.dirty) {
                continue;
            }
            let symbol = match code {
                HTMINBUTTON => "\u{e921}",
                HTMAXBUTTON if maximized => "\u{e923}",
                HTMAXBUTTON => "\u{e922}",
                HTCLOSE => "\u{e8bb}",
                _ => continue,
            };
            let mut ink = p.ink;
            let amount = if p.high || pressed != 0 {
                100 * u32::from(hot == code && (pressed == 0 || pressed == code))
            } else {
                hover_level(code).min(100)
            };
            if amount != 0 {
                let close = code == HTCLOSE && !p.high;
                let fill = if close { 0xC42B1C } else { p.hover };
                let fg = if close { 0xffffff } else { p.hover_text };
                let base = if overlaps(r, l.toolbar) {
                    p.surface
                } else {
                    p.tray
                };
                let bg = if pressed == code && !p.high {
                    blend(fill, fg, 12)
                } else {
                    blend(base, fill, amount)
                };
                ink = if close && !p.dark && amount != 100 {
                    // A dark-to-white blend would lose contrast over the red fade.
                    let lightness = luminance(bg);
                    if (lightness + 0.05) / (luminance(p.ink) + 0.05) >= 4.5 {
                        p.ink
                    } else if lightness >= 0.179 {
                        0x000000
                    } else {
                        fg
                    }
                } else {
                    blend(p.ink, fg, amount)
                };
                self.fill(r, bg);
            }
            self.glyph(r, symbol, ink, true);
        }
    }

    // The active tab shares the toolbar surface. Paint the convex top and
    // concave feet at pixel centers so fractional DPI keeps the join smooth.
    fn foreground_tab(&self, r: RECT, color: u32) {
        let radius = self
            .d(8)
            .min((r.right - r.left) / 2)
            .min((r.bottom - r.top) / 2);
        let foot = self.d(6).min(radius);
        if let Some(gpu) = self.gpu {
            let area = rect(r.left - foot, r.top, r.right + foot, r.bottom);
            unsafe {
                let path = gpu.ctx.GetFactory().ok().and_then(|factory| {
                    crate::vector::tab_path(
                        &factory,
                        area,
                        radius,
                        foot,
                        area.left as f32,
                        area.top as f32,
                    )
                });
                if let Some(path) = path {
                    gpu.ctx.FillGeometry(&path, gpu.ink(color), None)
                } else {
                    gpu.ok.set(false)
                }
            }
            return;
        }
        if unsafe { crate::vector::tab(self.dc, r, radius, foot, rgb(color)) } {
            return;
        }
        self.fill(
            rect(r.left, r.top + radius, r.right, r.bottom - foot),
            color,
        );
        let arc = |y: i32, inset: f64| {
            let offset = inset.floor() as i32;
            let left = r.left + offset;
            let right = r.right - offset;
            self.fill(rect(left + 1, y, right - 1, y + 1), color);
            let edge = blend(
                color,
                self.colors.tray,
                ((inset - offset as f64) * 100.).round() as u32,
            );
            self.fill(rect(left, y, left + 1, y + 1), edge);
            self.fill(rect(right - 1, y, right, y + 1), edge);
        };
        for y in 0..radius {
            let dy = (radius - y) as f64 - 0.5;
            arc(
                r.top + y,
                radius as f64 - ((radius * radius) as f64 - dy * dy).sqrt(),
            );
        }
        for y in 0..foot {
            let dy = y as f64 + 0.5;
            arc(
                r.bottom - foot + y,
                ((foot * foot) as f64 - dy * dy).sqrt() - foot as f64,
            );
        }
    }

    fn tab_background(
        &self,
        tab: &Tab,
        hot: u32,
        style: TabStyle,
        horizontal: bool,
        state: &ChromeState<'_>,
    ) -> u32 {
        let p = self.colors;
        let id = tab.id;
        let w = state.window;
        if let Some((old, t)) = state.selection {
            if id == old || id == w.active {
                return blend(
                    blend(p.tray, p.hover, hot),
                    p.surface,
                    if id == old { 100 - t } else { t },
                );
            }
        }
        if horizontal && (style == TabStyle::Lifted || id == w.active) && !p.high {
            return p.surface;
        }
        if style == TabStyle::Lifted || id == w.active {
            if p.high {
                p.hover
            } else {
                let lift = if style == TabStyle::Lifted { 10 } else { 0 };
                blend(p.surface, p.accent, 8 + lift + 6 * hot / 100)
            }
        } else {
            let base = if state.selected_tabs.contains(&id) {
                if p.high {
                    return p.hover;
                }
                blend(p.tray, p.accent, if p.dark { 28 } else { 18 })
            } else if !p.high && Some(id) == w.split {
                blend(p.tray, p.accent, 5)
            } else {
                p.tray
            };
            blend(base, p.hover, hot)
        }
    }

    fn group_chip(&self, r: RECT, group: &Group, color: u32, hot: u32) {
        let p = self.colors;
        let (background, ink) = if p.high {
            if hot != 0 {
                (p.hover, p.hover_text)
            } else {
                (p.ink, p.tray)
            }
        } else {
            // Black and white meet 4.5:1 at their contrast crossover.
            let ink = if luminance(color) >= 0.179 {
                0
            } else {
                0xFFFFFF
            };
            (blend(color, 0xFFFFFF ^ ink, hot * 16 / 100), ink)
        };
        if p.high {
            self.rounded(r, 7, p.ink);
            self.rounded(inset(r, self.d(1), self.d(1)), 6, background);
        } else {
            unsafe {
                if let Some(gpu) = self.gpu {
                    gpu.rounded(r, self.d(7) as f32, background, false)
                } else {
                    crate::controls::smooth_round(
                        self.dc,
                        r,
                        self.d(7),
                        rgb(background),
                        rgb(p.tray),
                    );
                }
            }
        }
        let width = r.right - r.left;
        let title = group_title(group);
        if width < self.d(38) {
            let initial = title
                .chars()
                .next()
                .map_or("", |ch| &title[..ch.len_utf8()]);
            self.label(r, initial, Face::Small, ink, true);
            return;
        }
        self.label(inset(r, self.d(5), 0), title, Face::Small, ink, true);
    }

    fn tab(&self, r: RECT, tab: &Tab, state: &ChromeState<'_>, horizontal: bool, style: TabStyle) {
        let p = self.colors;
        let d = |n| self.d(n);
        let (w, hover_level) = (state.window, state.hover_level);
        let active = tab.id == w.active;
        let selected = state.selected_tabs.contains(&tab.id);
        let split = Some(tab.id) == w.split;
        let lifted = style == TabStyle::Lifted;
        let hot_level =
            (hover_level(Action::Select(tab.id)) + hover_level(Action::Close(tab.id))).min(100);
        let hot_level = if horizontal && !p.high {
            tab_ease(hot_level)
        } else {
            hot_level
        };
        let base = self.tab_background(tab, hot_level, style, horizontal, state);
        let hint = state.grouping.filter(|hint| hint.includes(tab.id));
        let group_tint = state
            .group_tints
            .iter()
            .flatten()
            .filter(|tint| tint.dragged == tab.id || tab.group == Some(tint.group))
            .fold(None, |tint, next| {
                Some(match tint {
                    None => (next.color, next.level),
                    Some((color, level)) => {
                        let total = level + next.level;
                        (blend(color, next.color, next.level * 100 / total), total)
                    }
                })
            });
        let feedback = group_tint.or_else(|| hint.map(|hint| (hint.color, hint.level)));
        let tint = feedback.filter(|_| !p.high);
        let bg = tint.map_or(base, |(color, level)| {
            let strength = if p.dark { 18 } else { 14 };
            blend(base, color, level.min(100) * strength / 100)
        });
        let highlighted = p.high && (active || selected || lifted || hot_level != 0);
        let fg = if highlighted {
            p.hover_text
        } else {
            let ink = if active || selected || split || lifted {
                p.ink
            } else {
                // A saturated preview can reduce contrast for an inactive title.
                tint.map_or(p.sub, |(_, level)| {
                    blend(p.sub, p.ink, level.min(100) * 35 / 100)
                })
            };
            blend(ink, p.hover_text, hot_level)
        };
        if horizontal && (lifted || active || state.selection.is_some_and(|(old, _)| old == tab.id))
        {
            self.foreground_tab(
                rect(
                    r.left,
                    r.top - if tab.group.is_none() { d(2) } else { 0 },
                    r.right,
                    r.bottom + d(2),
                ),
                bg,
            );
        } else if lifted || (active && !p.high) || split {
            let edge = if lifted {
                if p.high {
                    p.ink
                } else {
                    p.accent
                }
            } else if p.high {
                fg
            } else if active {
                blend(p.edge, p.accent, 31)
            } else {
                p.edge
            };
            let inset_width = d(if lifted { 2 } else { 1 });
            self.rounded(r, 8, edge);
            self.rounded(inset(r, inset_width, inset_width), 7, bg);
        } else if hot_level != 0
            || active
            || selected
            || style == TabStyle::Sliding
            || tint.is_some()
        {
            self.rounded(r, 8, bg);
        }
        if selected {
            let rail = if horizontal {
                rect(
                    r.left + d(9),
                    r.bottom - d(3),
                    r.right - d(9),
                    r.bottom - d(1),
                )
            } else {
                rect(
                    r.right - d(4),
                    r.top + d(7),
                    r.right - d(2),
                    r.bottom - d(7),
                )
            };
            self.rounded(rail, 1, if p.high { p.hover_text } else { p.accent });
        }
        if let Some((color, level)) = feedback.filter(|_| {
            (lifted && group_tint.is_some()) || hint.is_some_and(|hint| !p.high || hint.ready)
        }) {
            let rail = if horizontal {
                rect(r.left + d(3), r.top, r.right - d(3), r.top + d(2))
            } else {
                rect(r.left, r.top + d(3), r.left + d(2), r.bottom - d(3))
            };
            let color = if p.high {
                color
            } else {
                blend(p.tray, color, level.min(100))
            };
            self.rounded(rail, 1, color);
        }
        if active && !horizontal {
            let y = (r.top + r.bottom) / 2;
            let mark = rect(r.left + d(2), y - d(7), r.left + d(4), y + d(7));
            self.fill(mark, if p.high { fg } else { p.accent });
        }
        let compact = r.right - r.left < d(88);
        if tab.group.is_none()
            && horizontal
            && !active
            && !selected
            && !split
            && !lifted
            && hot_level == 0
            && !compact
            && state.active_left != Some(r.right + d(4))
        {
            self.fill(
                rect(r.right - d(1), r.top + d(8), r.right, r.bottom - d(8)),
                p.edge,
            );
        }
        let mut left = r.left + d(8);
        let mut right = r.right - d(8);
        let show_close = !compact && (!tab.pinned || hot_level != 0);
        if show_close {
            right = r.right - d(32);
        }
        let dormant = TabDormancy::of(tab).is_some();
        let cue_ink = if highlighted { fg } else { p.ink };
        let pending = tab.failed || tab.loading;
        let attention = pending || dormant;
        let settings = tab.url == model::SETTINGS_URL;
        let status = if settings {
            SETTINGS_GLYPH
        } else if tab.failed {
            "\u{e7ba}"
        } else if tab.loading {
            "\u{e895}"
        } else if tab.url.is_empty() {
            "\u{e80f}"
        } else {
            "\u{e774}"
        };
        let site_muted = state.site_muted_tabs.contains(&tab.id);
        let speaker = crate::tab_speaker_bounds(r, self.dpi, tab, site_muted);
        let audio = if tab.muted || site_muted {
            Some("\u{e74f}")
        } else if tab.audio {
            Some("\u{e767}")
        } else {
            None
        };
        let status_color = if p.high || highlighted {
            fg
        } else if tab.failed {
            if p.dark {
                0xFF997E
            } else {
                0xB93620
            }
        } else if tab.loading || tab.pinned {
            cue_ink
        } else if active {
            p.accent
        } else {
            fg
        };
        let icon = |bounds| {
            !pending
                && !settings
                && !tab.servo
                && overlaps(bounds, self.dirty)
                && !tab.url.is_empty()
                && unsafe { self.favicon(tab.id, bounds, d(16), bg) }
        };
        let dormant_icon = |bounds| {
            let over_favicon = icon(bounds);
            self.dormancy_mark(bounds, over_favicon, fg, bg);
        };
        if compact {
            let width = r.right - r.left;
            if speaker.is_none() && hot_level != 0 && width >= d(24) {
                if width >= d(40) {
                    let slot = rect(r.left, r.top, r.right - d(21), r.bottom);
                    if dormant {
                        dormant_icon(slot);
                    } else if !icon(slot) {
                        self.glyph(slot, status, status_color, true);
                    }
                }
                return;
            }
            let show_pin = tab.pinned && width >= d(28);
            let audio_badge = audio.filter(|_| attention && width >= d(36));
            let mut primary = r;
            if let Some(audio) = audio_badge {
                primary.right -= d(15);
                self.glyph(
                    rect(primary.right, r.top + d(4), r.right, r.bottom),
                    audio,
                    cue_ink,
                    true,
                );
            }
            if let Some(speaker) = speaker {
                self.glyph(speaker, "\u{e767}", cue_ink, true);
            } else if dormant {
                dormant_icon(primary);
            } else if attention || settings || tab.servo {
                self.glyph(primary, status, status_color, false);
            } else if let Some(audio) = audio {
                self.glyph(primary, audio, cue_ink, false);
            } else if !icon(primary) && !self.site_initial(primary, tab, fg) {
                let symbol = if tab.pinned && !show_pin {
                    "\u{e718}"
                } else {
                    status
                };
                self.glyph(primary, symbol, status_color, false);
            }
            if show_pin {
                self.rounded(
                    rect(r.right - d(8), r.top + d(3), r.right - d(3), r.top + d(8)),
                    3,
                    cue_ink,
                );
            }
            return;
        }
        if let Some(audio) = audio {
            let bounds = speaker.unwrap_or_else(|| rect(right - d(20), r.top, right, r.bottom));
            self.glyph(bounds, audio, cue_ink, true);
            right = bounds.left;
        }
        let available = right - left;
        if available >= d(54) || ((settings || pending || tab.pinned) && available >= d(28)) {
            let bounds = rect(left, r.top, (left + d(20)).min(right), r.bottom);
            if dormant {
                dormant_icon(bounds);
            } else if !icon(bounds) {
                self.glyph(bounds, status, status_color, false);
            }
            if tab.pinned {
                self.rounded(
                    rect(
                        bounds.right - d(5),
                        r.top + d(3),
                        bounds.right,
                        r.top + d(8),
                    ),
                    3,
                    cue_ink,
                );
            }
            left += d(24);
        }
        let title = if !tab.title.trim().is_empty() {
            &tab.title
        } else if tab.servo {
            "WebRust2"
        } else if settings {
            "Settings"
        } else if tab.url.is_empty() {
            "New tab"
        } else {
            &tab.url
        };
        self.label(
            rect(left, r.top, right, r.bottom),
            title,
            if active { Face::Strong } else { Face::Body },
            fg,
            false,
        );
    }

    // Use local site initials in icon-only layouts. There is no background
    // favicon fetch, including for sleeping or restored tabs.
    fn site_initial(&self, r: RECT, tab: &Tab, fg: u32) -> bool {
        let Ok(url) = url::Url::parse(&tab.url) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        let host = host.strip_prefix("www.").unwrap_or(host);
        let Some(first) = host.chars().next() else {
            return false;
        };
        let x = (r.left + r.right) / 2;
        let y = (r.top + r.bottom) / 2;
        let half = self.d(10);
        let bounds = rect(x - half, y - half, x + half, y + half);
        let ink = if self.colors.high {
            fg
        } else {
            let tones = [0x395BD9, 0x006A7C, 0x7447A3, 0x9B4357, 0x216849, 0x665138];
            let index = host.bytes().map(usize::from).sum::<usize>() % tones.len();
            self.rounded(bounds, 6, tones[index]);
            0xffffff
        };
        self.label(
            bounds,
            first.to_ascii_uppercase().encode_utf8(&mut [0; 4]),
            Face::Strong,
            ink,
            true,
        );
        true
    }

    fn button(&self, r: RECT, action: Action, base: u32, state: &ChromeState<'_>, hidden: usize) {
        let w = state.window;
        let private = state.private;
        let p = self.colors;
        let d = |n| self.d(n);
        let wide = r.right - r.left >= d(86);
        let mut label = "";
        let mut mini = false;
        let mut pin_initial = None;
        let amount = (state.hover_level)(action);
        let mut color = blend(p.ink, p.hover_text, amount);
        let icon = match action {
            Action::Back => "\u{e72b}",
            Action::Forward => "\u{e72a}",
            Action::Home => "\u{e80f}",
            Action::Reload => "\u{e72c}",
            Action::Stop => "\u{e711}",
            Action::Profiles => "\u{e77b}",
            Action::Downloads => "\u{e896}",
            Action::Menu => "\u{e712}",
            Action::Bookmark => "\u{e734}",
            Action::Bookmarks => "\u{e728}",
            Action::Extensions => "\u{ea86}",
            Action::PinnedExtension(id) => {
                pin_initial = state
                    .toolbar_extensions
                    .iter()
                    .find(|pin| pin.id == id)
                    .and_then(|pin| pin.name.chars().find(|c| c.is_alphanumeric()))
                    .and_then(|initial| initial.to_uppercase().next());
                "\u{ea86}"
            }
            Action::SearchTabs => "\u{e721}",
            Action::Vertical => {
                if wide {
                    label = "Horizontal tabs";
                }
                "\u{e89f}"
            }
            Action::CollapseSidebar => "\u{e700}",
            Action::Workspace => {
                if wide {
                    label = if private {
                        "Private"
                    } else if w.workspace.is_empty() {
                        "Default"
                    } else {
                        &w.workspace
                    };
                }
                if private {
                    "\u{e72e}"
                } else {
                    "\u{e81e}"
                }
            }
            Action::NewTab => {
                if wide {
                    label = "New tab";
                }
                "\u{e710}"
            }
            Action::Close(id) => {
                mini = true;
                let highlighted =
                    id == w.active || state.hover == Some(Action::Select(id)) || base == p.hover;
                let rest = if p.high && highlighted {
                    p.hover_text
                } else {
                    p.sub
                };
                color = blend(rest, p.hover_text, amount);
                "\u{e711}"
            }
            Action::SiteInfo => {
                let (cue, _) = site_cue(w.active_tab());
                color = match cue {
                    _ if p.high => color,
                    SiteCue::Failed | SiteCue::Unknown => {
                        if p.dark {
                            0xFFA09B
                        } else {
                            0xAD211C
                        }
                    }
                    SiteCue::Http | SiteCue::CheckHost => {
                        if p.dark {
                            0xFFCA72
                        } else {
                            0x884500
                        }
                    }
                    _ => blend(p.sub, p.hover_text, amount),
                };
                match cue {
                    SiteCue::NewTab => "\u{e721}",
                    SiteCue::Settings => SETTINGS_GLYPH,
                    SiteCue::Servo => "\u{e774}",
                    SiteCue::Https => "\u{e946}",
                    _ => "\u{e7ba}",
                }
            }
            _ => return,
        };
        let private_workspace = action == Action::Workspace && private && !p.high;
        let base = if private_workspace {
            blend(p.tray, p.accent, 18)
        } else {
            base
        };
        let background = blend(base, p.hover, amount);
        if amount != 0 || private_workspace {
            self.rounded(r, if mini { 5 } else { 7 }, background);
        }
        if let Some(initial) = pin_initial {
            let badge = inset(r, d(7), d(7));
            if !p.high {
                self.rounded(badge, 5, blend(background, p.accent, 18));
            }
            self.label(
                badge,
                initial.encode_utf8(&mut [0; 4]),
                Face::Strong,
                color,
                true,
            );
        } else if label.is_empty() {
            self.glyph(r, icon, color, mini);
        } else {
            self.glyph(
                rect(r.left + d(4), r.top, r.left + d(28), r.bottom),
                icon,
                color,
                mini,
            );
            self.label(
                rect(r.left + d(32), r.top, r.right - d(5), r.bottom),
                label,
                Face::Body,
                color,
                false,
            );
        }
        if action == Action::SearchTabs && hidden > 0 {
            self.rounded(
                rect(r.right - d(9), r.top + d(3), r.right - d(3), r.top + d(9)),
                3,
                if p.high { color } else { p.accent },
            );
        }
    }

    fn pane_header(&self, r: RECT, tab: &Tab, active: bool, hot: bool, hot_level: u32) {
        let p = self.colors;
        let d = |n| self.d(n);
        let highlighted = hot || (p.high && active);
        let bg = if p.high && active {
            p.hover
        } else if active {
            blend(blend(p.surface, p.accent, 9), p.hover, hot_level)
        } else {
            blend(p.surface, p.hover, hot_level)
        };
        let fg = if highlighted {
            p.hover_text
        } else if active {
            p.ink
        } else {
            p.sub
        };
        self.fill(r, bg);
        let mut end = r.right - d(8);
        if active {
            let accent = if p.high { fg } else { p.accent };
            self.fill(rect(r.left, r.bottom - d(2), r.right, r.bottom), accent);
            if end - r.left > d(170) {
                let badge = rect(end - d(54), r.top, end, r.bottom - d(2));
                self.label(badge, "Active", Face::Small, fg, true);
                let y = (badge.top + badge.bottom) / 2;
                self.rounded(
                    rect(badge.left - d(5), y - d(3), badge.left + d(1), y + d(3)),
                    3,
                    accent,
                );
                end = badge.left - d(12);
            }
        } else {
            self.fill(rect(r.left, r.bottom - 1, r.right, r.bottom), p.edge);
        }
        let mark = rect(r.left + d(6), r.top, r.left + d(26), r.bottom - d(1));
        if overlaps(mark, self.dirty)
            && (tab.servo || !unsafe { self.favicon(tab.id, mark, d(14), bg) })
        {
            self.glyph(
                mark,
                if tab.url.is_empty() && !tab.servo {
                    "\u{e80f}"
                } else {
                    "\u{e774}"
                },
                fg,
                true,
            );
        }
        let title = rect(mark.right + d(4), r.top, end, r.bottom - d(1));
        if overlaps(title, self.dirty) {
            let location = tab
                .servo_launch_address()
                .unwrap_or_else(|| pane_location(&tab.url));
            self.label(
                title,
                &location,
                if active { Face::Strong } else { Face::Body },
                fg,
                false,
            );
        }
    }

    fn tab_control(
        &self,
        r: RECT,
        action: Action,
        state: &ChromeState<'_>,
        horizontal: bool,
        style: TabStyle,
    ) {
        let w = state.window;
        match action {
            Action::Select(id) => {
                if let Some(tab) = w.tabs.iter().find(|tab| tab.id == id) {
                    self.tab(r, tab, state, horizontal, style);
                }
            }
            Action::Close(id) => {
                let level = state.hover_level;
                let hot = (level(Action::Select(id)) + level(action)).min(100);
                if hot == 0
                    && (r.right - r.left < self.d(23)
                        || w.tabs.iter().any(|t| t.id == id && t.pinned))
                {
                    return;
                }
                let hot = if horizontal && !self.colors.high {
                    tab_ease(hot)
                } else {
                    hot
                };
                let Some(tab) = w.tabs.iter().find(|tab| tab.id == id) else {
                    return;
                };
                let base = self.tab_background(tab, hot, style, horizontal, state);
                self.button(r, action, base, state, 0);
            }
            _ => {}
        }
    }

    fn draw_folded(&self, r: RECT, clip: Option<RECT>, draw: impl FnOnce()) {
        if let Some(bounds) = clip {
            if intersection(r, bounds).is_none() {
                return;
            }
            unsafe {
                if let Some(gpu) = self.gpu {
                    gpu.ctx.PushAxisAlignedClip(
                        &resident::bounds(bounds),
                        windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
                    );
                    draw();
                    gpu.ctx.PopAxisAlignedClip();
                } else {
                    let saved = SaveDC(self.dc);
                    if saved != 0 {
                        if IntersectClipRect(
                            self.dc,
                            bounds.left,
                            bounds.top,
                            bounds.right,
                            bounds.bottom,
                        ) != ERROR
                        {
                            draw();
                        }
                        RestoreDC(self.dc, saved);
                    }
                }
            }
        } else {
            draw();
        }
    }

    fn moving_plus_shift(&self, l: &Layout, motion: &TabMotion) -> i32 {
        if l.fold_clip.is_none() || l.toolbar.left != 0 {
            return motion.plus_shift;
        }
        // During a fold the plus button is itself moving. Measure the
        // overhang from this frame, rather than the final collapsed strip.
        let hits = &l.hits[..l.chrome_count];
        let find = |action| hits.iter().find_map(|(r, a)| (*a == action).then_some(r));
        match (find(Action::Select(motion.dragged)), find(Action::NewTab)) {
            (Some(tab), Some(plus)) => {
                let dx = motion
                    .offsets
                    .iter()
                    .find_map(|&(id, dx)| (id == motion.dragged).then_some(dx))
                    .unwrap_or(0);
                (tab.right + dx + self.d(4) - plus.left)
                    .max(-motion.squeeze.map_or(0, |(_, amount)| amount))
            }
            _ => motion.plus_shift,
        }
    }

    fn moving_tabs(
        &self,
        l: &Layout,
        state: &ChromeState<'_>,
        motion: &TabMotion,
        visible: &impl Fn(RECT) -> bool,
        paint_groups: &impl Fn(),
    ) -> bool {
        let horizontal = l.toolbar.left == 0;
        let hits = &l.hits[..l.chrome_count];
        let strip = hits
            .iter()
            .filter_map(|&(r, action)| {
                matches!(action, Action::Select(_) | Action::ToggleGroup(_)).then_some(r)
            })
            .reduce(|a, b| {
                rect(
                    a.left.min(b.left),
                    a.top.min(b.top),
                    a.right.max(b.right),
                    a.bottom.max(b.bottom),
                )
            });
        let strip = strip.map(|mut r| {
            if horizontal {
                r.top = 0;
                r.left -= self.d(6);
                r.right += self.moving_plus_shift(l, motion) + self.d(6);
                r.bottom = l.toolbar.top;
            }
            r
        });
        let Some(strip) = strip.filter(|&r| visible(r)) else {
            paint_groups();
            return true;
        };
        // Clip each moving layer to the strip. Group rails can extend
        // beyond that clip and belong immediately below the dragged tab.
        for style in [TabStyle::Sliding, TabStyle::Lifted] {
            if style == TabStyle::Lifted {
                paint_groups();
            }
            unsafe {
                let saved = if let Some(gpu) = self.gpu {
                    gpu.ctx.PushAxisAlignedClip(
                        &resident::bounds(strip),
                        windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
                    );
                    0
                } else {
                    SaveDC(self.dc)
                };
                if self.gpu.is_none() {
                    if saved == 0 {
                        return false;
                    }
                    if IntersectClipRect(self.dc, strip.left, strip.top, strip.right, strip.bottom)
                        == ERROR
                    {
                        RestoreDC(self.dc, saved);
                        return false;
                    }
                }
                for &(mut r, action) in hits.iter().rev() {
                    let (Action::Select(id) | Action::Close(id)) = action else {
                        continue;
                    };
                    if (id == motion.dragged) != (style == TabStyle::Lifted) {
                        continue;
                    }
                    let mut folded_shift = 0;
                    let clip = l.fold_clip.and_then(|(gid, mut bounds)| {
                        if !state
                            .window
                            .tabs
                            .iter()
                            .any(|t| t.id == id && t.group == Some(gid))
                        {
                            return None;
                        }
                        if let Some(&(_, shift, _)) = motion.runs.iter().find(|run| run.0 == gid) {
                            // Closing members are animation-only. Their slots are
                            // already gone, so keep them aligned with the moving chip.
                            if state
                                .window
                                .groups
                                .iter()
                                .any(|g| g.id == gid && g.collapsed)
                            {
                                folded_shift = shift;
                            }
                            if horizontal {
                                bounds.left += shift;
                                bounds.right += shift;
                            } else {
                                bounds.top += shift;
                                bounds.bottom += shift;
                            }
                        }
                        Some(bounds)
                    });
                    let offset = motion
                        .offsets
                        .iter()
                        .find_map(|&(tab, offset)| (tab == id).then_some(offset))
                        .unwrap_or(folded_shift);
                    if horizontal {
                        r.left += offset;
                        r.right += offset;
                        if let Some((_, amount)) = motion.squeeze.filter(|(tab, _)| *tab == id) {
                            if matches!(action, Action::Close(_)) {
                                r.left -= amount;
                            }
                            r.right -= amount;
                        }
                    } else {
                        r.top += offset;
                        r.bottom += offset;
                    }
                    if intersection(r, strip).is_some_and(visible) {
                        let style = if style == TabStyle::Sliding && offset == 0 {
                            TabStyle::Static
                        } else {
                            style
                        };
                        self.draw_folded(r, clip, || {
                            self.tab_control(r, action, state, horizontal, style)
                        });
                    }
                }
                if let Some(gpu) = self.gpu {
                    gpu.ctx.PopAxisAlignedClip()
                } else {
                    RestoreDC(self.dc, saved);
                }
            }
        }
        true
    }

    fn chrome(
        &self,
        l: &Layout,
        state: &ChromeState<'_>,
        sparse: bool,
        address_ready: Option<RECT>,
        tab_motion: Option<&TabMotion>,
    ) -> bool {
        let (w, hover, hover_level) = (state.window, state.hover, state.hover_level);
        let p = self.colors;
        let bar = l.toolbar;
        let dirty = self.dirty;
        if l.chrome_count == 0 {
            self.fill(dirty, p.tray);
            return false;
        }
        // The toolbar is opaque. Cover only the surrounding tray so a
        // direct repaint never clears the toolbar to a different color.
        let chrome_background = rect(
            bar.left,
            bar.top,
            bar.right,
            bar.bottom.max(l.bookmark_bar.bottom),
        );
        self.fill_outside(dirty, chrome_background, p.tray);
        if overlaps(l.bookmark_bar, dirty) {
            self.fill(l.bookmark_bar, p.surface);
            let row = l.bookmark_bar;
            self.fill(
                rect(row.left, row.bottom - self.d(1), row.right, row.bottom),
                p.edge,
            );
        }
        // A direct paint retains the window's exact update region. Avoid
        // finding tabs, parsing addresses and drawing icons in the gap
        // between two independently invalidated controls.
        let visible =
            |r| overlaps(r, self.dirty) && (!sparse || unsafe { RectVisible(self.dc, &r) != 0 });
        let divider = rect(bar.left, bar.bottom - self.d(1), bar.right, bar.bottom);
        let mut gdi_address = false;
        if let Some(area) = address_ready {
            self.fill_outside(bar, area, p.surface);
            self.fill_outside(divider, area, p.edge);
        } else {
            self.fill(bar, p.surface);
            self.fill(divider, p.edge);
            if visible(l.omnibox) {
                gdi_address = true;
                for (r, radius, color) in state.address_layers(l.omnibox, p, self.dpi) {
                    if visible(r) {
                        // Finish every visible layer even if an earlier draw failed.
                        gdi_address &= self.rounded(r, radius, color);
                    }
                }
            }
        }
        if let Some((track, progress)) = l
            .load_progress_bounds(self.dpi)
            .filter(|r| visible(*r))
            .zip(state.load_progress)
        {
            let width = track.right - track.left;
            let segment = width / 4;
            let progress = if p.high { 500 } else { progress.min(1_000) };
            let left = track.left + ((width - segment) as i64 * i64::from(progress) / 1_000) as i32;
            if !p.high {
                self.fill(track, blend(p.surface, p.accent, 18));
            }
            self.fill(
                rect(left, track.top, left + segment, track.bottom),
                if p.high {
                    p.ink
                } else {
                    blend(p.surface, p.accent, 78)
                },
            );
        }
        if bar.left > 0 {
            self.fill(
                rect(bar.left - self.d(1), bar.top, bar.left, l.content.bottom),
                p.edge,
            );
        }
        if let (Some(headers), Some(second)) = (l.headers, w.split) {
            for (bounds, id) in headers.into_iter().zip([w.active, second]) {
                if visible(bounds) {
                    if let Some(tab) = w.tabs.iter().find(|t| t.id == id) {
                        self.pane_header(
                            bounds,
                            tab,
                            id == w.active,
                            hover == Some(Action::Select(id)),
                            hover_level(Action::Select(id)),
                        );
                    }
                }
            }
        }
        // Keep each chip above sliding neighbors but below the lifted tab.
        let paint_layer = |raised: bool| {
            for run in &l.group_runs {
                if l.raised_group.is_some_and(|(gid, _, _)| gid == run.id) != raised {
                    continue;
                }
                let mut chip = run.chip;
                let mut rail = run.rail;
                if let Some(&(_, shift, grow)) =
                    tab_motion.and_then(|m| m.runs.iter().find(|r| r.0 == run.id))
                {
                    if bar.left == 0 {
                        chip.left += shift;
                        chip.right += shift;
                        rail.left += shift;
                        rail.right = (rail.right + shift + grow).max(chip.right);
                    } else {
                        chip.top += shift;
                        chip.bottom += shift;
                        rail.top += shift;
                        rail.bottom = (rail.bottom + shift + grow).max(chip.bottom);
                    }
                }
                let rail_visible = visible(rail);
                let chip_visible = visible(chip);
                if !rail_visible && !chip_visible {
                    continue;
                }
                if let Some(group) = w.groups.iter().find(|group| group.id == run.id) {
                    let color = group_color(group, p);
                    if rail_visible {
                        self.rounded(rail, 1, color);
                    }
                    if chip_visible {
                        let level = state
                            .group_tints
                            .iter()
                            .flatten()
                            .find(|g| g.group == group.id)
                            .map_or(0, |g| g.level * 40 / 100);
                        let hot = hover_level(Action::ToggleGroup(group.id)).max(level);
                        self.group_chip(chip, group, color, hot);
                    }
                }
            }
        };
        let paint_groups = || paint_layer(false);
        let moving = tab_motion
            .is_some_and(|motion| self.moving_tabs(l, state, motion, &visible, &paint_groups));
        if let Some((motion, tab)) = l
            .tab_lifecycle
            .as_ref()
            .filter(|motion| !moving && visible(motion.bounds))
            .and_then(|motion| motion.closed.as_deref().map(|tab| (motion, tab)))
        {
            self.draw_folded(motion.bounds, Some(motion.clip), || {
                self.tab(motion.bounds, tab, state, bar.left == 0, TabStyle::Static);
            });
        }
        // Hit precedence is the reverse of draw order.
        for (index, &(r, a)) in l.hits[..l.chrome_count].iter().enumerate().rev() {
            if let Some((_, _, cover)) = l.raised_group.filter(|(_, count, _)| index + 1 == *count)
            {
                paint_groups();
                self.fill(cover, p.tray);
            }
            let mut r = r;
            if moving && a == Action::NewTab {
                let shift = tab_motion.map_or(0, |m| self.moving_plus_shift(l, m));
                r.left += shift;
                r.right += shift;
            }
            // Partial repaints can touch just the curved foot outside the hit box.
            let paint_bounds = if bar.left == 0
                && (a == Action::Select(w.active)
                    || state
                        .selection
                        .is_some_and(|(old, _)| a == Action::Select(old)))
            {
                inset(r, -self.d(6), -self.d(2))
            } else {
                r
            };
            if !visible(paint_bounds) {
                continue;
            }
            match a {
                Action::BookmarkBarItem(index) => {
                    let button = &l.bookmark_buttons[index];
                    let glyph = if button.origin.is_some() {
                        "\u{e774}"
                    } else {
                        "\u{e8b7}"
                    };
                    self.bookmark_button(
                        r,
                        &button.title,
                        glyph,
                        button.origin.as_deref(),
                        hover_level(a),
                    );
                }
                Action::BookmarkBarOverflow if l.bookmark_buttons.is_empty() => {
                    self.bookmark_button(r, "Manage bookmarks", "\u{e728}", None, hover_level(a));
                }
                Action::BookmarkBarOverflow => {
                    let level = hover_level(a);
                    if level != 0 {
                        self.rounded(r, self.d(5), blend(p.surface, p.hover, level));
                    }
                    self.glyph(r, "\u{e76c}", blend(p.ink, p.hover_text, level), true);
                }
                Action::Select(id) | Action::Close(id) => {
                    if !moving {
                        let lifecycle = l.tab_lifecycle.as_ref().filter(|tab| tab.id == id);
                        let clip = lifecycle.map(|tab| tab.clip).or_else(|| {
                            l.fold_clip.and_then(|(gid, bounds)| {
                                w.tabs
                                    .iter()
                                    .any(|tab| tab.id == id && tab.group == Some(gid))
                                    .then_some(bounds)
                            })
                        });
                        self.draw_folded(r, clip, || {
                            self.tab_control(r, a, state, bar.left == 0, TabStyle::Static);
                        });
                    }
                }
                Action::ToggleGroup(_) | Action::FocusAddress => {}
                _ => {
                    let base = match a {
                        Action::SiteInfo | Action::Bookmark if overlaps(r, l.omnibox) => p.field,
                        _ if overlaps(r, bar) => p.surface,
                        _ => p.tray,
                    };
                    self.button(r, a, base, state, l.hidden);
                }
            }
        }
        if !moving {
            paint_layer(l.raised_group.is_some());
        }
        gdi_address
    }
}

// Omit credentials, query parameters, fragments and untrusted page titles.
// Paths distinguish panes showing different pages of the same origin.
fn pane_location(raw: &str) -> String {
    if raw.is_empty() {
        return "New tab".into();
    }
    let Ok(url) = url::Url::parse(raw) else {
        return "Page".into();
    };
    match url.scheme() {
        "file" => "Local file".into(),
        "https" | "http" => {
            let mut label = url.origin().ascii_serialization();
            if url.path() != "/" {
                label.extend(url.path().chars().take(256));
            }
            label
        }
        _ => "Page".into(),
    }
}

#[test]
fn panes_show_origin_and_path_only() {
    assert_eq!(
        pane_location("https://user:password@example.org:8443/docs?token=secret#fragment"),
        "https://example.org:8443/docs"
    );
    assert_eq!(pane_location("https://example.org/"), "https://example.org");
    assert_eq!(pane_location("file:///C:/private.txt"), "Local file");
    assert_eq!(pane_location(""), "New tab");
}

#[test]
fn servo_site_cue_only_describes_the_launch_address() {
    let tab = Tab {
        url: "https://example.org:8443/path?view=private".into(),
        servo: true,
        ..Default::default()
    };
    assert_eq!(site_cue(Some(&tab)).0, SiteCue::Servo);
    assert_eq!(
        site_tooltip(Some(&tab)),
        "WebRust2 · Launch address · https://example.org:8443\r\nAstra cannot verify the displayed page address or connection."
    );
}

#[test]
fn tab_dormancy_distinguishes_unloaded_from_suspended() {
    let mut tab = Tab::default();
    assert_eq!(TabDormancy::of(&tab), None);
    tab.sleeping = true;
    assert_eq!(TabDormancy::of(&tab), Some(TabDormancy::Sleeping));
    tab.discarded = true;
    tab.pinned = true;
    assert_eq!(TabDormancy::of(&tab), Some(TabDormancy::Unloaded));
    tab.loading = true;
    assert_eq!(TabDormancy::of(&tab), None);
    tab.loading = false;
    tab.failed = true;
    assert_eq!(TabDormancy::of(&tab), None);
}

// At 32 bpp allow 512 KiB for contiguous paints. When the clip has
// holes, keep double buffering for small hover updates only (64 KiB).
// Larger updates use the DWM-redirected window DC and its exact clip.
const MAX_BUFFER_PIXELS: i64 = 512 * 256;
const MAX_COMPLEX_BUFFER_PIXELS: i64 = 128 * 128;

fn pixels(r: RECT) -> i64 {
    i64::from(r.right - r.left) * i64::from(r.bottom - r.top)
}

fn paint_regions(dirty: RECT, layout: &Layout) -> [RECT; 5] {
    let RECT {
        left,
        top,
        right,
        bottom,
    } = dirty;
    // A sidebar, split divider and toolbar can produce a window-sized
    // bounding box even when both web panes are completely clipped out.
    // Partition even small windows before considering a scratch bitmap.
    let body = layout.content.top.clamp(top, bottom);
    let start = layout.content.left.clamp(left, right);
    let end = layout.content.right.clamp(start, right);
    let second = layout.second.map_or(right, |r| r.left.clamp(end, right));
    [
        rect(left, top, right, body),
        rect(left, body, start, bottom),
        rect(start, body, end, bottom),
        rect(end, body, second, bottom),
        rect(second, body, right, bottom),
    ]
}

#[derive(Clone, Copy)]
enum Layer {
    Chrome,
    Home(RECT),
    Solid(u32),
}

// Each visible region lies wholly within one of these layers. Resolve only
// after RectVisible so a covered pane never incurs a tab lookup.
fn layer(region: RECT, l: &Layout, w: &Window, p: Palette) -> Layer {
    if region.top < l.content.top || region.left < l.content.left {
        return Layer::Chrome;
    }
    let (bounds, tab) = if overlaps(l.content, region) {
        (l.content, w.active_tab())
    } else if let Some(second) = l.second.filter(|r| overlaps(*r, region)) {
        (
            second,
            w.split.and_then(|id| w.tabs.iter().find(|t| t.id == id)),
        )
    } else {
        return Layer::Solid(p.tray);
    };
    if tab.is_none_or(|t| t.url.is_empty()) {
        Layer::Home(bounds)
    } else {
        Layer::Solid(p.surface)
    }
}

#[test]
fn paint_regions_cover_only_dirty_pixels_without_overlap() {
    let mut layout = Layout::default();
    layout.content = rect(220, 128, 2027, 2160);
    layout.second = Some(rect(2033, 128, 3840, 2160));
    for dirty in [
        rect(0, 0, 3840, 2160),
        rect(140, 82, 2500, 1460),
        rect(2080, 160, 3720, 2100),
        rect(20, 10, 84, 44),
    ] {
        let regions = paint_regions(dirty, &layout);
        assert_eq!(regions.into_iter().map(pixels).sum::<i64>(), pixels(dirty));
        for (i, &region) in regions.iter().enumerate() {
            if pixels(region) > 0 {
                assert!(region.left >= dirty.left && region.right <= dirty.right);
                assert!(region.top >= dirty.top && region.bottom <= dirty.bottom);
                for &other in &regions[..i] {
                    assert!(pixels(other) == 0 || !overlaps(region, other));
                }
            }
        }
    }
}

// The draw callback returns None if it cannot use the DC, or whether it
// submitted an address shape. A buffered update counts only after BitBlt.
unsafe fn present_region(
    target: HDC,
    dirty: RECT,
    resources: &PaintResources,
    buffer_limit: i64,
    draw: &impl Fn(HDC, RECT) -> Option<bool>,
) -> bool {
    if pixels(dirty) <= buffer_limit {
        let width = dirty.right - dirty.left;
        let height = dirty.bottom - dirty.top;
        // Share the memory DC within WM_PAINT. Each bitmap is deselected
        // and freed before another region can allocate its own.
        let buffer = *resources
            .buffer_dc
            .get_or_init(|| CreateCompatibleDC(target));
        if !buffer.is_null() {
            let bitmap = CreateCompatibleBitmap(target, width, height);
            let mut presented = None;
            if !bitmap.is_null() {
                let old = SelectObject(buffer, bitmap);
                if !old.is_null() {
                    if SetViewportOrgEx(buffer, -dirty.left, -dirty.top, null_mut()) != 0 {
                        presented = draw(buffer, dirty).filter(|_| {
                            BitBlt(
                                target, dirty.left, dirty.top, width, height, buffer, dirty.left,
                                dirty.top, SRCCOPY,
                            ) != 0
                        });
                    }
                    SelectObject(buffer, old);
                }
                DeleteObject(bitmap);
            }
            if let Some(gdi_address) = presented {
                return gdi_address;
            }
        }
    }
    // Also recover from GDI allocation, setup or transfer failures without
    // copying an uninitialized bitmap to the window.
    draw(target, dirty).unwrap_or(false)
}

/// Draw only the invalidated portion. The edit control and WebView2 child
/// windows are clipped by the host's WS_CLIPCHILDREN window style.
/// The optional loading indicator position is in thousandths of its travel.
///
/// # Safety
/// `hwnd` must be the live window receiving WM_PAINT on its owning UI thread.
/// The layout must belong to the same client, DPI and window state.
#[allow(clippy::too_many_arguments)]
pub unsafe fn paint(
    hwnd: HWND,
    l: &Layout,
    dpi: u32,
    w: &Window,
    s: &Settings,
    site_muted_tabs: &HashSet<u64>,
    selected_tabs: &HashSet<u64>,
    hover: Option<Action>,
    hover_level: impl Fn(Action) -> u32,
    private: bool,
    backdrop_height: i32,
    focused: bool,
    focus_level: u32,
    caption_hover: u32,
    caption_hover_level: impl Fn(u32) -> u32,
    caption_pressed: u32,
    control_focus: Option<RECT>,
    tab_drop_marker: Option<RECT>,
    tab_motion: Option<&TabMotion>,
    selection: Option<(u64, u32)>,
    load_progress: Option<u32>,
    address_stats: &Cell<AddressPaintStats>,
    strip: &ChromeSurface,
) {
    let mut ps = PAINTSTRUCT::default();
    let target = BeginPaint(hwnd, &mut ps);
    let dirty = ps.rcPaint;
    // Retain hardware batching for the address layers in Performance mode.
    let streaming = s.lean_streaming
        || w.active_tab()
            .is_some_and(|tab| tab.url.starts_with(model::player::ROOT));
    let accelerate =
        !streaming && l.chrome_count != 0 && s.mode.eq_ignore_ascii_case("Performance");
    crate::vector::performance(accelerate);

    if !target.is_null() && dirty.left < dirty.right && dirty.top < dirty.bottom {
        // WS_CLIPCHILDREN applies to the target, not to a memory DC. Skip
        // entirely occluded panes before resolving fonts, theme or tab state.
        let mut regions = paint_regions(dirty, l)
            .into_iter()
            .filter(|r| r.left < r.right && r.top < r.bottom && RectVisible(target, r) != 0)
            .peekable();
        if regions.peek().is_none() {
            EndPaint(hwnd, &ps);
            return;
        }
        // rcPaint is only a bounding box. Check complexity once per
        // WM_PAINT, before any temporary region clips are installed.
        let complex = (streaming || pixels(dirty) > MAX_COMPLEX_BUFFER_PIXELS)
            && GetClipBox(target, &mut RECT::default()) == COMPLEXREGION;
        let buffer_limit = if complex {
            MAX_COMPLEX_BUFFER_PIXELS
        } else {
            MAX_BUFFER_PIXELS
        };
        let p = Palette::new(s, private, high_contrast());

        let hover_level = |action| {
            if p.high {
                if hover == Some(action)
                    || matches!(
                        (hover, action),
                        (Some(Action::Reload), Action::Stop) | (Some(Action::Stop), Action::Reload)
                    )
                {
                    100
                } else {
                    0
                }
            } else {
                hover_level(action).min(100)
            }
        };
        let focus_level = if p.high {
            if focused {
                100
            } else {
                0
            }
        } else {
            focus_level.min(100)
        };
        let resources = PaintResources {
            fonts: Default::default(),
            text: RefCell::new([0; 512]),
            buffer_dc: OnceCell::new(),
            glyphs: icons::GlyphPainter::new(),
        };
        let chrome = ChromeState {
            group_tints: tab_motion.map_or([None; 2], |motion| {
                motion.group_tints.map(|entry| {
                    let (gid, level) = entry.filter(|(_, level)| *level > 0)?;
                    let group = w.groups.iter().find(|g| g.id == gid)?;
                    Some(GroupTint {
                        group: gid,
                        dragged: motion.dragged,
                        color: group_color(group, p),
                        level,
                    })
                })
            }),
            grouping: tab_motion.and_then(|motion| {
                let (target, level, ready) = motion.group_preview?;
                Some(GroupHint {
                    dragged: motion.dragged,
                    target,
                    color: if p.high {
                        p.ink
                    } else {
                        group_tint(model::AUTO_GROUP_COLOR, p)
                    },
                    level,
                    ready,
                })
            }),
            selection: selection.filter(|_| !p.high && !s.vertical && tab_motion.is_none()),
            selected_tabs,
            active_left: l.hits[..l.chrome_count]
                .iter()
                .find_map(|(r, a)| (*a == Action::Select(w.active)).then_some(r.left)),
            window: w,
            toolbar_extensions: &s.toolbar_extensions,
            site_muted_tabs,
            hover,
            hover_level: &hover_level,
            private,
            focus_level,
            load_progress,
        };
        let band = rect(
            0,
            0,
            l.toolbar.right,
            l.toolbar.bottom.max(l.bookmark_bar.bottom),
        );
        let eligible = s.gpu_strip
            && l.chrome_count != 0
            && !p.high
            && !s.vertical
            && !streaming
            && (s.mode.eq_ignore_ascii_case("Balanced")
                || s.mode.eq_ignore_ascii_case("Performance"))
            && band.right > 0
            && band.bottom > 0;
        let composed = if eligible {
            strip.paint(hwnd, band, dirty, |gpu, damage| {
                let canvas = Canvas {
                    gpu: Some(gpu),
                    dc: null_mut(),
                    dpi,
                    colors: p,
                    saved: 0,
                    resources: &resources,
                    dirty: damage,
                };
                canvas.chrome(l, &chrome, false, None, tab_motion);
                canvas.caption_controls(
                    l,
                    caption_hover,
                    &caption_hover_level,
                    caption_pressed,
                    IsZoomed(hwnd) != 0,
                );
                if let Some(r) = tab_drop_marker.filter(|r| overlaps(*r, band)) {
                    canvas.fill(r, p.accent);
                }
                if let Some(r) = control_focus.filter(|r| overlaps(*r, band)) {
                    canvas.focus_ring(r);
                }
            })
        } else {
            if strip.active() {
                strip.release();
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            false
        };
        if composed && overlaps(l.omnibox, dirty) {
            let mut stats = address_stats.get();
            stats.record(AddressPainter::Direct2d);
            address_stats.set(stats);
        }
        let draw = |dc: HDC, dirty: RECT, layer: Layer, address_ready: Option<RECT>| {
            let canvas = Canvas::new(dc, dpi, p, &resources, dirty)?;
            // Canvas restores the original paint clip before the next region.
            if dc == target
                && IntersectClipRect(dc, dirty.left, dirty.top, dirty.right, dirty.bottom) == ERROR
            {
                return None;
            }
            let mut gdi_address = false;
            if let Layer::Chrome = layer {
                gdi_address = canvas.chrome(
                    l,
                    &chrome,
                    complex && dc == target,
                    address_ready,
                    tab_motion,
                );
                if l.chrome_count != 0 && l.controls.iter().any(|&(r, _)| overlaps(r, dirty)) {
                    canvas.caption_controls(
                        l,
                        caption_hover,
                        &caption_hover_level,
                        caption_pressed,
                        IsZoomed(hwnd) != 0,
                    );
                }
            } else if let Layer::Solid(color) = layer {
                canvas.fill(dirty, color);
            } else if let Layer::Home(r) = layer {
                canvas.fill(r, p.surface);
                // The region already clips to this pane on both DCs.
                if let Some(button) = l.activate_second.filter(|b| overlaps(*b, r)) {
                    let select = w.split.map(Action::Select);
                    let hot = hover == select;
                    let amount = select.map_or(0, hover_level);
                    canvas.rounded(button, 8, blend(p.edge, p.hover, amount));
                    canvas.label(
                        button,
                        "Activate new tab",
                        Face::Strong,
                        if hot {
                            p.hover_text
                        } else if p.high {
                            p.surface
                        } else {
                            p.ink
                        },
                        true,
                    );
                } else {
                    home::paint(
                        dc,
                        &home::selected_layout(r, dpi, s.home_sites),
                        &crate::theme::Theme::from_palette(p.for_home(s, private)),
                        s.new_tab_background != "plain",
                        hover.as_ref(),
                        private,
                        &hover_level,
                    );
                }
            }
            if let Some(r) = tab_drop_marker.filter(|r| overlaps(*r, dirty)) {
                canvas.fill(r, if p.high { p.ink } else { p.accent });
            }
            if let Some(r) = control_focus.filter(|r| overlaps(*r, dirty)) {
                canvas.focus_ring(r);
            }
            Some(gdi_address)
        };
        for mut region in regions {
            if composed {
                region.top = region.top.max(band.bottom);
                if region.top >= region.bottom {
                    continue;
                }
            }
            // The horizontal title band is the only area extended into
            // glass. Resolve alpha uniformly across the grip, tabs and
            // controls. Keep the address box on its existing GDI/D2D path.
            if !p.high && region.top < backdrop_height {
                let title = RECT {
                    bottom: backdrop_height.min(region.bottom),
                    ..region
                };
                if backdrop::present(target, title, &resources, p.tray, |dc, tile| {
                    draw(dc, tile, Layer::Chrome, None).is_some()
                }) {
                    region.top = title.bottom;
                    if region.top >= region.bottom || RectVisible(target, &region) == 0 {
                        continue;
                    }
                }
            }
            let part = layer(region, l, w, p);
            // A divider or an exposed strip awaiting WebView resize needs
            // just one clipped fill. Keep the home page and overlays on the
            // normal path, even if the browser controller has not attached.
            if let Layer::Solid(color) = part {
                if !control_focus.is_some_and(|r| overlaps(r, region))
                    && !tab_drop_marker.is_some_and(|r| overlaps(r, region))
                {
                    let old = SetDCBrushColor(target, rgb(color));
                    let filled = FillRect(target, &region, GetStockObject(DC_BRUSH));
                    SetDCBrushColor(target, old);
                    if filled != 0 {
                        continue;
                    }
                }
            }
            // Lean streaming uses the redirected window surface directly
            // for browser controls, including small hover animations. This
            // avoids a compatible DC, a scratch bitmap and the final blit.
            let controls = matches!(part, Layer::Chrome);
            let damage = if controls && l.chrome_count != 0 {
                address_area(l, region).filter(|area| RectVisible(target, area) != 0)
            } else {
                None
            };
            let use_hardware = accelerate && !p.high;
            let address_ready = if use_hardware {
                damage.and_then(|area| accelerated::address(target, area, l, dpi, p, &chrome))
            } else {
                None
            };
            // A hybrid paint also needs the GDI controls to be drawn. If its
            // DC setup fails, repaint the region through the normal GDI path.
            let direct2d = address_ready
                .and_then(|area| draw(target, region, part, Some(area)))
                .is_some();
            let gdi_address = !direct2d
                && if streaming && controls {
                    draw(target, region, part, None).unwrap_or(false)
                } else {
                    present_region(target, region, &resources, buffer_limit, &|dc, r| {
                        draw(dc, r, part, None)
                    })
                };
            if damage.is_some() {
                let painter = match (direct2d, gdi_address, use_hardware) {
                    (true, _, _) => AddressPainter::Direct2d,
                    (_, true, true) => AddressPainter::Fallback,
                    (_, true, false) => AddressPainter::Gdi,
                    _ => AddressPainter::Failed,
                };
                let mut stats = address_stats.get();
                stats.record(painter);
                address_stats.set(stats);
            }
        }
    }
    EndPaint(hwnd, &ps);
}

#[test]
fn toolbar_and_caption_buttons_fade_between_resting_and_hovered_fill() {
    let bounds = rect(0, 0, 34, 34);
    let mut layout = Layout::default();
    layout.controls[2] = (bounds, HTCLOSE);
    let resources = PaintResources {
        fonts: Default::default(),
        text: RefCell::new([0; 512]),
        buffer_dc: OnceCell::new(),
        glyphs: icons::GlyphPainter::new(),
    };
    let window = Window::default();
    let muted = HashSet::new();
    for theme in ["dark", "light"] {
        let settings = Settings {
            theme: theme.into(),
            ..Settings::default()
        };
        let colors = Palette::new(&settings, false, false);
        let levels = [0, 25, 70, 100, 70, 25, 0];
        let actual = unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let bitmap = CreateBitmap(bounds.right, bounds.bottom, 1, 32, null_mut());
            let original = SelectObject(dc, bitmap);
            assert!(!original.is_null());
            let samples = levels.map(|amount| {
                let state = ChromeState {
                    group_tints: [None; 2],
                    grouping: None,
                    selection: None,
                    load_progress: None,
                    active_left: None,
                    window: &window,
                    toolbar_extensions: &[],
                    site_muted_tabs: &muted,
                    selected_tabs: &HashSet::new(),
                    hover: (amount == 100).then_some(Action::Menu),
                    hover_level: &|_| amount,
                    private: false,
                    focus_level: 0,
                };
                let canvas = Canvas::new(dc, 96, colors, &resources, bounds).unwrap();
                canvas.fill(bounds, colors.surface);
                canvas.button(bounds, Action::Menu, colors.surface, &state, 0);
                let toolbar_fill = GetPixel(dc, 5, 17);
                canvas.fill(bounds, colors.tray);
                canvas.caption_controls(&layout, 0, &|_| amount, 0, false);
                (toolbar_fill, GetPixel(dc, 5, 17))
            });
            SelectObject(dc, original);
            DeleteObject(bitmap);
            DeleteDC(dc);
            samples
        };
        for (amount, (toolbar_fill, caption_fill)) in levels.into_iter().zip(actual) {
            assert_eq!(
                toolbar_fill,
                rgb(blend(colors.surface, colors.hover, amount)),
                "{theme} toolbar at hover level {amount}"
            );
            assert_eq!(
                caption_fill,
                rgb(blend(colors.tray, 0xC42B1C, amount)),
                "{theme} caption at hover level {amount}"
            );
        }
    }
}

#[test]
fn contrast_chrome_paints_windows_system_colors() {
    let settings = Settings {
        theme: "dark".into(),
        accent: 0xD70C84,
        ..Settings::default()
    };
    let window = Window {
        tabs: vec![Tab {
            id: 1,
            title: "Contrast sample".into(),
            ..Tab::default()
        }],
        active: 1,
        ..Window::default()
    };
    let (width, dpi) = (960, 96);
    let layout = crate::layout(width, 600, dpi, &window, &settings, false);
    let dirty = rect(0, 0, width, layout.content.top);
    let active = layout.hits[..layout.chrome_count]
        .iter()
        .find_map(|&(bounds, action)| (action == Action::Select(window.active)).then_some(bounds))
        .unwrap();
    let close = layout
        .controls
        .into_iter()
        .find_map(|(bounds, code)| (code == HTCLOSE).then_some(bounds))
        .unwrap();
    let grip = layout.caption_backdrop;
    let address = layout.omnibox;
    let address_x = (address.left + address.right) / 2;
    let resources = PaintResources {
        fonts: Default::default(),
        text: RefCell::new([0; 512]),
        buffer_dc: OnceCell::new(),
        glyphs: icons::GlyphPainter::new(),
    };
    // Select only the contrast branch here. It still reads the actual
    // GetSysColor values and uses the normal GDI chrome and caption painters.
    let colors = Palette::new(&settings, true, true);
    let samples = [
        (
            "caption drag grip",
            (grip.left + grip.right) / 2,
            4,
            COLOR_WINDOW,
        ),
        (
            "toolbar divider",
            width / 2,
            layout.toolbar.bottom - 1,
            COLOR_WINDOWTEXT,
        ),
        (
            "selected tab",
            active.left + 12,
            active.bottom - 3,
            COLOR_HIGHLIGHT,
        ),
        (
            "selected tab joins toolbar",
            active.left + 15,
            layout.toolbar.top - 1,
            COLOR_HIGHLIGHT,
        ),
        (
            "address outline",
            address_x,
            address.top + 1,
            if colors.accent == colors.field {
                COLOR_WINDOWTEXT
            } else {
                COLOR_HIGHLIGHT
            },
        ),
        ("address fill", address_x, address.top + 8, COLOR_WINDOW),
        (
            "pressed Close",
            close.left + 1,
            close.top + 1,
            COLOR_HIGHLIGHT,
        ),
    ];
    let (actual, expected) = unsafe {
        let dc = CreateCompatibleDC(null_mut());
        assert!(!dc.is_null());
        let bitmap = CreateBitmap(width, dirty.bottom, 1, 32, null_mut());
        let original = SelectObject(dc, bitmap);
        assert!(!original.is_null());
        {
            let canvas = Canvas::new(dc, dpi, colors, &resources, dirty).unwrap();
            let state = ChromeState {
                group_tints: [None; 2],
                grouping: None,
                selection: None,
                load_progress: None,
                active_left: None,
                window: &window,
                toolbar_extensions: &[],
                site_muted_tabs: &HashSet::new(),
                selected_tabs: &HashSet::new(),
                hover: None,
                hover_level: &|_| 0,
                private: true,
                focus_level: 100,
            };
            assert!(canvas.chrome(&layout, &state, false, None, None));
            canvas.caption_controls(&layout, HTCLOSE, &|_| 0, HTCLOSE, false);
        }
        let actual = samples.map(|(_, x, y, _)| GetPixel(dc, x, y));
        let expected = samples.map(|(_, _, _, index)| GetSysColor(index));
        SelectObject(dc, original);
        DeleteObject(bitmap);
        DeleteDC(dc);
        (actual, expected)
    };
    for ((name, _, _, _), (pixel, system_color)) in
        samples.into_iter().zip(actual.into_iter().zip(expected))
    {
        assert_eq!(pixel, system_color, "{name} at 96 DPI");
    }
}
