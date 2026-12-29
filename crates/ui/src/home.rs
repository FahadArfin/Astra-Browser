use crate::{icons::GlyphPainter, theme::Theme};
use glyphs::Mark;
use model::Action;
use std::cell::OnceCell;
use windows_sys::Win32::Foundation::{COLORREF, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

mod glyphs;
mod wallpaper;

/// Release decoded artwork as soon as the last visible home pane goes away.
pub fn release_wallpaper() {
    wallpaper::release();
}

pub const LINKS: &[(&str, &str)] = &[
    ("X", "https://x.com/"),
    ("YouTube", "https://www.youtube.com/"),
    ("Twitch", "https://www.twitch.tv/"),
    ("Kick", "https://kick.com/"),
    ("Reddit", "https://www.reddit.com/"),
    ("Discord", "https://discord.com/app"),
    ("GitHub", "https://github.com/"),
    ("ChatGPT", "https://chatgpt.com/"),
    ("Google", "https://www.google.com/"),
    ("Gmail", "https://mail.google.com/"),
    ("Google Drive", "https://drive.google.com/"),
];
pub const EXTRA: &[(&str, &str)] = &[
    ("Bing", "https://www.bing.com/"),
    ("Wikipedia", "https://www.wikipedia.org/"),
    ("Amazon", "https://www.amazon.com/"),
    ("Netflix", "https://www.netflix.com/"),
    ("Outlook", "https://outlook.live.com/"),
    ("Instagram", "https://www.instagram.com/"),
    ("LinkedIn", "https://www.linkedin.com/"),
];
pub const COUNT: usize = LINKS.len() + EXTRA.len();
pub fn site(index: usize) -> Option<&'static (&'static str, &'static str)> {
    LINKS.iter().chain(EXTRA).nth(index)
}
const ART: [&[u8]; COUNT] = [
    include_bytes!("../../../assets/quick/x.com.png"),
    include_bytes!("../../../assets/quick/youtube.com.png"),
    include_bytes!("../../../assets/quick/twitch.tv.png"),
    include_bytes!("../../../assets/quick/kick.com.png"),
    include_bytes!("../../../assets/quick/reddit.com.png"),
    include_bytes!("../../../assets/quick/discord.com.png"),
    include_bytes!("../../../assets/quick/github.com.png"),
    include_bytes!("../../../assets/quick/chatgpt.com.png"),
    include_bytes!("../../../assets/quick/google.com.png"),
    include_bytes!("../../../assets/quick/mail.google.com.png"),
    include_bytes!("../../../assets/quick/drive.google.com.png"),
    include_bytes!("../../../assets/quick/bing.com.png"),
    include_bytes!("../../../assets/quick/wikipedia.org.png"),
    include_bytes!("../../../assets/quick/amazon.com.png"),
    include_bytes!("../../../assets/quick/netflix.com.png"),
    include_bytes!("../../../assets/quick/outlook.live.com.png"),
    include_bytes!("../../../assets/quick/instagram.com.png"),
    include_bytes!("../../../assets/quick/linkedin.com.png"),
];

pub struct HomeLayout {
    body: RECT,
    dpi: u32,
    density: Density,
    brand: Option<RECT>,
    search: RECT,
    links: [RECT; COUNT],
    import: Option<RECT>,
}

impl HomeLayout {
    fn fits(&self, bounds: RECT) -> bool {
        bounds.left >= self.body.left
            && bounds.right <= self.body.right
            && bounds.top >= self.body.top
            && bounds.bottom <= self.body.bottom
            && bounds.right > bounds.left
            && bounds.bottom > bounds.top
    }

    fn links(&self) -> impl Iterator<Item = (usize, RECT)> + '_ {
        self.links
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, bounds)| self.fits(bounds))
    }

    pub fn hits(&self) -> impl Iterator<Item = (RECT, Action)> + '_ {
        self.fits(self.search)
            .then_some((self.search, Action::FocusAddress))
            .into_iter()
            .chain(self.tiles())
    }

    fn tiles(&self) -> impl Iterator<Item = (RECT, Action)> + '_ {
        self.links()
            .map(|(index, bounds)| (bounds, Action::Quick(index)))
            .chain(self.import.map(|bounds| (bounds, Action::Import)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Density {
    Regular,
    Compact,
    Minimal,
}

struct HomeSpacing {
    top_margin: i32,
    cell_min: i32,
    brand_height: i32,
    search_gap: i32,
    search_height: i32,
    grid_gap: i32,
    row_height: i32,
}

impl HomeSpacing {
    fn new(dpi: u32, density: Density) -> Self {
        let px = |value| scale(value, dpi);
        match density {
            Density::Regular => Self {
                top_margin: px(12),
                cell_min: px(80).max(1),
                brand_height: px(76),
                search_gap: px(20),
                search_height: px(54),
                grid_gap: px(30),
                row_height: px(84),
            },
            Density::Compact => Self {
                top_margin: px(8),
                cell_min: px(56).max(1),
                brand_height: px(44),
                search_gap: px(8),
                search_height: px(38),
                grid_gap: px(10),
                row_height: px(48),
            },
            Density::Minimal => Self {
                top_margin: px(3),
                cell_min: px(42).max(1),
                brand_height: px(44),
                search_gap: px(4),
                search_height: px(32),
                grid_gap: px(4),
                row_height: px(32),
            },
        }
    }

    fn columns(&self, width: i32) -> usize {
        (width / self.cell_min).clamp(1, 6) as usize
    }

    fn controls_height(&self, rows: usize) -> i32 {
        self.search_height + self.grid_gap + rows as i32 * self.row_height
    }

    fn fits(&self, width: i32, height: i32, count: usize) -> bool {
        let rows = count.div_ceil(self.columns(width));
        self.brand_height + self.search_gap + self.controls_height(rows) + self.top_margin <= height
    }
}

#[cfg(test)]
fn layout(body: RECT, dpi: u32) -> HomeLayout {
    selected_layout(body, dpi, model::Settings::default().home_sites)
}
pub fn selected_layout(body: RECT, dpi: u32, sites: u32) -> HomeLayout {
    let sites = sites & ((1 << COUNT) - 1);
    let count = sites.count_ones() as usize + 1;
    let px = |value| scale(value, dpi);
    let width = (body.right - body.left).max(0);
    let height = (body.bottom - body.top).max(0);
    let margin = px(if width < px(528) { 16 } else { 24 }).min(width / 8);
    let available = width - 2 * margin;
    let center = body.left + width / 2;
    let search_width = available.min(px(588));
    let regular = HomeSpacing::new(dpi, Density::Regular);
    let compact = HomeSpacing::new(dpi, Density::Compact);
    let (density, spacing) = if width >= px(528) && regular.fits(search_width, height, count) {
        (Density::Regular, regular)
    } else if compact.fits(search_width, height, count) {
        (Density::Compact, compact)
    } else {
        (Density::Minimal, HomeSpacing::new(dpi, Density::Minimal))
    };
    let columns = spacing.columns(search_width);
    let rows = count.div_ceil(columns);
    let cell_width = search_width / columns as i32;
    let controls_height = spacing.controls_height(rows);
    let brand_height = spacing.brand_height + spacing.search_gap;
    let show_brand =
        search_width >= px(120) && controls_height + brand_height + spacing.top_margin <= height;
    let block_height = controls_height + if show_brand { brand_height } else { 0 };
    // Reserve the horizon for the landscape and keep the grid in open sky.
    let top = body.top + ((height - block_height) * 31 / 100).max(spacing.top_margin);
    let brand = show_brand.then(|| centered(center, top, search_width, spacing.brand_height));
    let search = centered(
        center,
        brand.map_or(top, |bounds| bounds.bottom + spacing.search_gap),
        search_width,
        spacing.search_height,
    );
    let grid_top = search.bottom + spacing.grid_gap;
    let cell = |index| {
        let row = index / columns;
        let row_items = columns.min(count - row * columns);
        let left =
            center - (row_items as i32 * cell_width) / 2 + (index % columns) as i32 * cell_width;
        let top = grid_top + row as i32 * spacing.row_height;
        rect(
            left + px(2),
            top,
            cell_width - px(4),
            spacing.row_height - px(2),
        )
    };
    let mut slot = 0;
    let links = std::array::from_fn(|index| {
        if sites & (1 << index) == 0 {
            return RECT::default();
        }
        let r = cell(slot);
        slot += 1;
        r
    });
    let import = cell(slot);
    let import = (import.right > import.left && import.bottom <= body.bottom).then_some(import);
    HomeLayout {
        body,
        dpi,
        density,
        brand,
        search,
        links,
        import,
    }
}

/// # Safety
/// The HDC must be valid and owned by the current UI thread.
pub unsafe fn paint(
    hdc: HDC,
    layout: &HomeLayout,
    theme: &Theme,
    show_wallpaper: bool,
    hot: Option<&Action>,
    private: bool,
    hover_level: &dyn Fn(Action) -> u32,
) {
    let saved = SaveDC(hdc);
    if saved == 0 {
        return;
    }
    let body = layout.body;
    IntersectClipRect(hdc, body.left, body.top, body.right, body.bottom);
    let dpi = layout.dpi;
    let regular = layout.density == Density::Regular;
    if theme.high || !show_wallpaper || !wallpaper::paint(hdc, body, theme.dark) {
        SetDCBrushColor(hdc, page_color(theme));
        FillRect(hdc, &body, GetStockObject(DC_BRUSH));
    }
    SetBkMode(hdc, TRANSPARENT as i32);

    let icons = GlyphPainter::new();
    let title = Font::new(dpi, if regular { 54 } else { 30 }, FW_SEMIBOLD);
    let label = Font::new(dpi, 13, FW_SEMIBOLD);
    let link_font = Font::new(dpi, if regular { 13 } else { 12 }, FW_NORMAL);
    let search_font = Font::new(dpi, if regular { 16 } else { 14 }, FW_NORMAL);

    paint_brand(hdc, layout, theme, &title, &label, &icons, private);
    if layout.fits(layout.search) && RectVisible(hdc, &layout.search) != 0 {
        paint_search(
            hdc,
            layout,
            theme,
            &search_font,
            &icons,
            hover_level(Action::FocusAddress),
            private,
        );
    }
    for tile @ (bounds, action) in layout.tiles() {
        if RectVisible(hdc, &bounds) != 0 {
            paint_link(
                hdc,
                layout,
                tile,
                if theme.high {
                    u32::from(hot == Some(&action)) * 100
                } else {
                    hover_level(action)
                },
                theme,
                &link_font,
                &icons,
            );
        }
    }
    RestoreDC(hdc, saved);
}

fn page_color(theme: &Theme) -> COLORREF {
    if theme.high {
        theme.surface
    } else {
        mix(theme.tray, theme.surface, if theme.dark { 36 } else { 18 })
    }
}

fn control_colors(theme: &Theme, hot: bool) -> (COLORREF, COLORREF) {
    if hot {
        (theme.hover, theme.hover_text)
    } else {
        (theme.field, theme.text)
    }
}

unsafe fn paint_search(
    hdc: HDC,
    layout: &HomeLayout,
    theme: &Theme,
    font: &Font,
    icons: &GlyphPainter,
    level: u32,
    private: bool,
) {
    let dpi = layout.dpi;
    let px = |value| scale(value, dpi);
    let bounds = layout.search;
    let width = bounds.right - bounds.left;
    let hot = level != 0;
    let (fill, ink, edge) = if theme.high {
        let (fill, ink) = control_colors(theme, hot);
        (fill, ink, ink)
    } else {
        let (surface, line, subtle) = if theme.dark {
            (rgb(0x151E38), rgb(0x485679), rgb(0xCCD6EE))
        } else {
            (rgb(0xFDFEFF), rgb(0xBACAE2), rgb(0x415273))
        };
        (
            mix(theme.primary, surface, level * 6 / 100),
            mix(theme.text, subtle, level),
            mix(theme.primary, line, level),
        )
    };
    let focus_ink = if theme.high {
        ink
    } else {
        mix(theme.primary, ink, 68)
    };
    round_box(
        hdc,
        bounds,
        (bounds.bottom - bounds.top) / 2,
        fill,
        Some(edge),
    );

    let icon_bounds = rect(
        bounds.left + px(19).min((width - px(16)).max(0) / 2),
        bounds.top,
        px(16),
        bounds.bottom - bounds.top,
    );
    if width >= px(36) {
        icons.draw(hdc, "\u{e721}", icon_bounds, px(16), ink);
    }
    let show_arrow = width >= px(216);
    let text_bounds = inset_sides(bounds, px(48), px(if show_arrow { 46 } else { 8 }));
    let text = if private && layout.brand.is_none() {
        "Search in private window"
    } else {
        "Search or enter an address"
    };
    font.draw(hdc, text, text_bounds, ink, DT_LEFT);
    if show_arrow {
        let arrow_ink = if hot && !theme.high { focus_ink } else { ink };
        let arrow_bounds = rect(
            bounds.right - px(36) + (px(3) * level as i32 / 100),
            bounds.top,
            px(16),
            bounds.bottom - bounds.top,
        );
        icons.draw(hdc, "\u{e72a}", arrow_bounds, px(16), arrow_ink);
    }
}

unsafe fn paint_brand(
    hdc: HDC,
    layout: &HomeLayout,
    theme: &Theme,
    title: &Font,
    label: &Font,
    icons: &GlyphPainter,
    private: bool,
) {
    let Some(brand) = layout.brand else {
        return;
    };
    let dpi = layout.dpi;
    let px = |value| scale(value, dpi);
    if RectVisible(hdc, &brand) == 0 {
        return;
    }
    let center = midpoint(brand.left, brand.right);
    let middle = midpoint(brand.top, brand.bottom) - if private { px(6) } else { 0 };
    let regular = layout.density == Density::Regular;
    let word_width = title.width(hdc, "Astra") + px(2);
    let mark_width = px(if regular { 60 } else { 33 });
    let gap = px(if regular { 10 } else { 8 });
    let row_left = center - (word_width + mark_width + gap) / 2;
    let mark_color = if theme.high {
        theme.text
    } else {
        mix(theme.primary, theme.text, 80)
    };
    let orbit_color = if theme.high {
        theme.text
    } else {
        mix(mark_color, theme.muted, 58)
    };
    let mark_bounds = rect(row_left, middle - mark_width / 2, mark_width, mark_width);
    use windows_sys::Win32::{System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*};
    let icon = if theme.high {
        std::ptr::null_mut()
    } else {
        LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            1usize as _,
            IMAGE_ICON,
            mark_width,
            mark_width,
            LR_SHARED,
        )
    };
    let drawn = if !icon.is_null()
        && DrawIconEx(
            hdc,
            mark_bounds.left,
            mark_bounds.top,
            icon,
            mark_width,
            mark_width,
            0,
            std::ptr::null_mut(),
            DI_NORMAL,
        ) != 0
    {
        true
    } else {
        glyphs::draw(
            icons,
            hdc,
            Mark::Orbit,
            mark_bounds,
            mark_width,
            orbit_color,
        );
        glyphs::draw(
            icons,
            hdc,
            Mark::Compass,
            mark_bounds,
            mark_width,
            mark_color,
        )
    };
    let title_height = px(if regular { 66 } else { 32 });
    let word = rect(
        if drawn {
            row_left + mark_width + gap
        } else {
            center - word_width / 2
        },
        middle - title_height / 2,
        word_width,
        title_height,
    );
    title.draw(hdc, "Astra", word, theme.text, DT_LEFT);
    if private {
        let subtitle = centered(
            center,
            brand.bottom - px(15),
            brand.right - brand.left,
            px(15),
        );
        label.draw(hdc, "Private browsing", subtitle, theme.muted, DT_CENTER);
    }
}

unsafe fn paint_link(
    hdc: HDC,
    layout: &HomeLayout,
    (bounds, action): (RECT, Action),
    level: u32,
    theme: &Theme,
    font: &Font,
    icons: &GlyphPainter,
) {
    let index = match action {
        Action::Quick(index) => Some(index),
        _ => None,
    };
    let dpi = layout.dpi;
    let px = |value| scale(value, dpi);
    let (light, dark) = match index {
        Some(0) => (0x293242, 0xE7ECF5),
        Some(1) => (0xB52338, 0xFFA2AA),
        Some(2) => (0x6637BF, 0xC3A6FF),
        Some(3) => (0x246A37, 0x83D98E),
        Some(4) => (0xA34020, 0xFFAA86),
        Some(5) => (0x484DB3, 0xAEB6FF),
        Some(6) => (0x34445B, 0xBED1F0),
        Some(7) => (0x1C695E, 0x87D9CA),
        Some(8) => (0x2259A7, 0x97C6FF),
        Some(9) => (0xB22E45, 0xFDAEB0),
        _ => (0x246641, 0x9DDCC0),
    };
    let selected = level != 0;
    let (control_fill, control_ink) = if theme.high {
        control_colors(theme, selected)
    } else if theme.dark {
        (rgb(0x15203C), rgb(0xF6F8FF))
    } else {
        (rgb(0xFBFDFF), rgb(0x172648))
    };
    let glyph_ink = if theme.high {
        control_ink
    } else if index.is_none() {
        mix(theme.primary, theme.text, 78)
    } else {
        rgb(if theme.dark { dark } else { light })
    };
    let tile_fill = if layout.density == Density::Minimal && !selected {
        page_color(theme)
    } else if layout.density == Density::Minimal || theme.high {
        control_fill
    } else if index.is_none() {
        mix(glyph_ink, control_fill, if theme.dark { 16 } else { 8 })
    } else {
        mix(
            glyph_ink,
            control_fill,
            if theme.dark {
                10 + level * 17 / 100
            } else {
                3 + level * 12 / 100
            },
        )
    };
    if selected && theme.high {
        round_box(hdc, bounds, px(8), control_fill, Some(theme.edge));
    }
    let (tile_size, glyph_size, inset, gap, label_height) = match layout.density {
        Density::Regular => (47, 26, 5, 6, 19),
        Density::Compact => (28, 21, 1, 2, 16),
        Density::Minimal => (16, 16, 0, 0, 14),
    };
    let rise = if layout.density == Density::Regular && !theme.high {
        px(4) * level as i32 / 100
    } else {
        0
    };
    let side = px(tile_size).min(bounds.right - bounds.left);
    let center = midpoint(bounds.left, bounds.right);
    let tile = centered(center, bounds.top + px(inset) - rise, side, side);
    if layout.density != Density::Minimal {
        let tile_edge = if theme.high {
            Some(control_ink)
        } else if index.is_none() {
            Some(mix(glyph_ink, tile_fill, 46))
        } else {
            Some(mix(glyph_ink, tile_fill, 16 + level * 32 / 100))
        };
        round_box(
            hdc,
            tile,
            px(if layout.density == Density::Regular {
                15
            } else {
                9
            }),
            tile_fill,
            tile_edge,
        );
    }
    let mark = index.map_or(Mark::Import, Mark::Service);
    if !index.is_some_and(|i| {
        crate::icons::site_icon(hdc, i, ART[i], tile, px(glyph_size), rgb(tile_fill))
    }) {
        glyphs::draw(icons, hdc, mark, tile, px(glyph_size), glyph_ink);
    }
    let text_top = tile.bottom + px(gap) + rise;
    let text = RECT {
        top: text_top,
        bottom: (text_top + px(label_height)).min(bounds.bottom),
        ..bounds
    };
    let name = match index {
        Some(10) if font.width(hdc, LINKS[10].0) > text.right - text.left => "Drive",
        Some(index) => site(index).unwrap().0,
        None => "Import",
    };
    if !theme.high {
        let shadow = RECT {
            top: text.top + 1,
            bottom: text.bottom + 1,
            ..text
        };
        font.draw(
            hdc,
            name,
            shadow,
            if theme.dark {
                rgb(0x090E20)
            } else {
                rgb(0xEAF3FF)
            },
            DT_CENTER,
        );
    }
    font.draw(hdc, name, text, control_ink, DT_CENTER);
}

struct Font {
    handle: OnceCell<HFONT>,
    height: i32,
    weight: FONT_WEIGHT,
}

impl Font {
    fn new(dpi: u32, size: i32, weight: FONT_WEIGHT) -> Self {
        Self {
            handle: OnceCell::new(),
            height: -scale(size, dpi),
            weight,
        }
    }

    unsafe fn draw(&self, hdc: HDC, text: &str, mut bounds: RECT, color: COLORREF, align: u32) {
        if bounds.left >= bounds.right
            || bounds.top >= bounds.bottom
            || RectVisible(hdc, &bounds) == 0
        {
            return;
        }
        let previous = SelectObject(hdc, self.object());
        SetTextColor(hdc, color);
        with_utf16(text, |units| {
            crate::text::label(
                hdc,
                units,
                &mut bounds,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        });
        SelectObject(hdc, previous);
    }

    unsafe fn width(&self, hdc: HDC, text: &str) -> i32 {
        let previous = SelectObject(hdc, self.object());
        let mut bounds = windows_sys::Win32::Foundation::SIZE::default();
        with_utf16(text, |units| {
            GetTextExtentPoint32W(hdc, units.as_ptr(), units.len() as i32, &mut bounds);
        });
        SelectObject(hdc, previous);
        bounds.cx
    }

    unsafe fn object(&self) -> HGDIOBJ {
        let handle = *self.handle.get_or_init(|| {
            CreateFontW(
                self.height,
                0,
                0,
                0,
                self.weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                OUT_DEFAULT_PRECIS.into(),
                CLIP_DEFAULT_PRECIS.into(),
                ANTIALIASED_QUALITY.into(),
                DEFAULT_PITCH.into(),
                windows_sys::w!("Segoe UI"),
            )
        });
        if handle.is_null() {
            GetStockObject(DEFAULT_GUI_FONT)
        } else {
            handle
        }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        if let Some(&handle) = self.handle.get().filter(|handle| !handle.is_null()) {
            unsafe { DeleteObject(handle) };
        }
    }
}

fn with_utf16(text: &str, draw: impl FnOnce(&[u16])) {
    let mut stack = [0; 64];
    // UTF-16 never needs more units than the same string has UTF-8 bytes.
    if text.len() <= stack.len() {
        let mut len = 0;
        for (index, unit) in text.encode_utf16().enumerate() {
            stack[index] = unit;
            len = index + 1;
        }
        draw(&stack[..len]);
    } else {
        draw(&text.encode_utf16().collect::<Vec<_>>());
    }
}

unsafe fn round_box(hdc: HDC, bounds: RECT, radius: i32, fill: COLORREF, edge: Option<COLORREF>) {
    if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
        return;
    }
    if crate::vector::rounded(
        hdc,
        bounds,
        radius as f32,
        fill,
        edge.map(|color| (color, 1.0)),
    ) {
        return;
    }
    let pen = select_pen(hdc, edge);
    let brush = select_brush(hdc, Some(fill));
    RoundRect(
        hdc,
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
        radius * 2,
        radius * 2,
    );
    SelectObject(hdc, brush);
    SelectObject(hdc, pen);
}

unsafe fn select_pen(hdc: HDC, color: Option<COLORREF>) -> HGDIOBJ {
    let stock = if let Some(color) = color {
        SetDCPenColor(hdc, color);
        DC_PEN
    } else {
        NULL_PEN
    };
    SelectObject(hdc, GetStockObject(stock))
}

unsafe fn select_brush(hdc: HDC, color: Option<COLORREF>) -> HGDIOBJ {
    let stock = if let Some(color) = color {
        SetDCBrushColor(hdc, color);
        DC_BRUSH
    } else {
        NULL_BRUSH
    };
    SelectObject(hdc, GetStockObject(stock))
}

fn scale(value: i32, dpi: u32) -> i32 {
    let scaled = i64::from(value) * i64::from(dpi.max(1));
    ((scaled + scaled.signum() * 48) / 96) as i32
}

fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn centered(center: i32, top: i32, width: i32, height: i32) -> RECT {
    rect(center - width / 2, top, width, height)
}

fn inset_sides(bounds: RECT, left: i32, right: i32) -> RECT {
    RECT {
        left: bounds.left + left,
        right: bounds.right - right,
        ..bounds
    }
}

fn midpoint(from: i32, to: i32) -> i32 {
    from + (to - from) / 2
}

fn rgb(color: u32) -> COLORREF {
    (color & 0x00FF00) | ((color & 0xFF0000) >> 16) | ((color & 0x0000FF) << 16)
}

fn mix(front: COLORREF, back: COLORREF, percent: u32) -> COLORREF {
    let channel = |shift: u32| -> u32 {
        let a = (front >> shift) & 0xFF;
        let b = (back >> shift) & 0xFF;
        ((a * percent + b * (100 - percent) + 50) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_sites_keep_ids_and_pack_visible_shortcuts() {
        for (i, png) in ART.iter().enumerate() {
            assert!(crate::icons::valid_site_icon(png), "{}", site(i).unwrap().0);
        }
        let body = rect(0, 0, 1000, 700);
        let home = selected_layout(body, 96, (1 << 3) | (1 << 17) | (1 << 31));
        assert_eq!(home.links().map(|(i, _)| i).collect::<Vec<_>>(), [3, 17]);
        assert_eq!(home.links[3].top, home.import.unwrap().top);
        assert_eq!(selected_layout(body, 96, 0).hits().count(), 2);
    }

    #[test]
    fn short_home_keeps_all_actions_inside_the_content_area() {
        for dpi in [96, 120, 144, 192] {
            for (width, height) in [(430, 260), (360, 310), (500, 430), (300, 104)] {
                let body = rect(24, 40, scale(width, dpi), scale(height, dpi));
                let home = layout(body, dpi);
                assert!(home.density != Density::Regular);
                assert!(home.links[0].top >= home.search.bottom);
                let expected = std::iter::once(Action::FocusAddress)
                    .chain((0..LINKS.len()).map(Action::Quick))
                    .chain(std::iter::once(Action::Import));
                assert!(home.hits().map(|(_, action)| action).eq(expected));
                for (bounds, _) in home.hits() {
                    assert!(bounds.left >= body.left && bounds.right <= body.right);
                    assert!(bounds.top >= body.top && bounds.bottom <= body.bottom);
                    assert!(bounds.left < bounds.right && bounds.top < bounds.bottom);
                }
            }
        }
    }

    #[test]
    fn roomy_home_keeps_a_clear_search_gap_and_two_complete_rows() {
        let home = layout(rect(0, 80, 800, 600), 96);
        assert!(home.density == Density::Regular);
        assert!(home.links[0].top - home.search.bottom >= 24);
        assert_eq!(home.links().count(), LINKS.len());
        for column in 0..5 {
            assert_eq!(home.links[column].left, home.links[column + 6].left);
            assert_eq!(home.links[column].right, home.links[column + 6].right);
        }
        let import = home
            .import
            .expect("import occupies column six in the second row");
        assert_eq!(home.links[5].left, import.left);
        assert_eq!(home.links[5].right, import.right);
        assert_eq!(home.links[10].top, import.top);
    }

    #[test]
    fn narrow_home_centers_a_partial_final_row() {
        for dpi in [96, 120, 144, 192] {
            let body = rect(21, 80, scale(360, dpi), scale(310, dpi));
            let home = layout(body, dpi);
            let import = home.import.expect("import follows the last shortcut");
            let last_link = home.links[LINKS.len() - 1];
            assert_eq!(last_link.top, import.top);
            assert!(home.links[LINKS.len() - 2].top < last_link.top);
            assert!((last_link.left + import.right - body.left - body.right).abs() <= 1);
        }
    }

    #[test]
    fn shallow_home_uses_the_last_grid_slot_for_import() {
        let home = layout(rect(0, 80, 320, 108), 96);
        assert!(home.density == Density::Minimal);
        assert!(home.brand.is_none());
        let first_row_last = home.links[5];
        let last_link = home.links[LINKS.len() - 1];
        let import = home.import.expect("import fits in the last grid slot");
        assert_eq!(last_link.top, import.top);
        assert_eq!(first_row_last.left, import.left);
        assert!(last_link.right <= import.left);
    }
}
