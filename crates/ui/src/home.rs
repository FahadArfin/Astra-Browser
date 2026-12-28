use model::Action;
use std::cell::OnceCell;
use windows_sys::Win32::Foundation::{COLORREF, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETHIGHCONTRAST};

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

pub struct HomeLayout {
    body: RECT,
    dpi: u32,
    compact: bool,
    brand: RECT,
    search: RECT,
    quick_heading: RECT,
    links: [RECT; LINKS.len()],
    import: Option<RECT>,
}

impl HomeLayout {
    fn fits(&self, bounds: RECT) -> bool {
        bounds.right > bounds.left && bounds.bottom <= self.body.bottom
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
            .chain(
                self.links()
                    .map(|(index, bounds)| (bounds, Action::Quick(index))),
            )
            .chain(self.import.map(|bounds| (bounds, Action::Import)))
    }
}

struct HomeSpacing {
    top_margin: i32,
    cell_min: i32,
    hero_height: i32,
    search_gap: i32,
    search_height: i32,
    grid_gap: i32,
    heading_height: i32,
    row_height: i32,
    import_gap: i32,
    import_height: i32,
}

impl HomeSpacing {
    fn new(dpi: u32, compact: bool) -> Self {
        let px = |value| scale(value, dpi);
        Self {
            top_margin: px(if compact { 8 } else { 10 }),
            cell_min: px(if compact { 60 } else { 82 }).max(1),
            hero_height: px(if compact { 52 } else { 76 }),
            search_gap: px(if compact { 6 } else { 15 }),
            search_height: px(if compact { 40 } else { 54 }),
            grid_gap: px(if compact { 8 } else { 24 }),
            heading_height: px(if compact { 0 } else { 27 }),
            row_height: px(if compact { 49 } else { 73 }),
            import_gap: px(if compact { 8 } else { 20 }),
            import_height: px(if compact { 30 } else { 35 }),
        }
    }

    fn columns(&self, width: i32) -> usize {
        (width / self.cell_min).clamp(1, 6) as usize
    }

    fn block_height(&self, columns: usize) -> i32 {
        self.hero_height
            + self.search_gap
            + self.search_height
            + self.grid_gap
            + self.heading_height
            + LINKS.len().div_ceil(columns) as i32 * self.row_height
            + self.import_gap
            + self.import_height
    }
}

pub fn layout(body: RECT, dpi: u32) -> HomeLayout {
    let px = |value| scale(value, dpi);
    let width = (body.right - body.left).max(0);
    let height = (body.bottom - body.top).max(0);
    let margin = px(24).min(width / 8);
    let available = width - 2 * margin;
    let center = body.left + width / 2;
    let search_width = available.min(px(552));
    let regular = HomeSpacing::new(dpi, false);
    let regular_height = regular.block_height(regular.columns(search_width)) + regular.top_margin;
    let compact = height < px(420).max(regular_height) || width < px(480);
    let spacing = if compact {
        HomeSpacing::new(dpi, true)
    } else {
        regular
    };
    let columns = spacing.columns(search_width);
    let rows = LINKS.len().div_ceil(columns) as i32;
    let cell_width = search_width / columns as i32;
    let grid_width = columns as i32 * cell_width;
    let block_height = spacing.block_height(columns);
    let top = body.top + ((height - block_height) / 3).clamp(spacing.top_margin, px(142));
    let brand = centered(center, top, available.min(px(220)), spacing.hero_height);
    let search = centered(
        center,
        brand.bottom + spacing.search_gap,
        search_width,
        spacing.search_height,
    );
    let quick_heading = centered(
        center,
        search.bottom + spacing.grid_gap,
        grid_width,
        spacing.heading_height,
    );
    let links = std::array::from_fn(|index| {
        let row = index / columns;
        let in_row = columns.min(LINKS.len() - row * columns);
        let left =
            center - (in_row as i32 * cell_width) / 2 + (index % columns) as i32 * cell_width;
        let top = quick_heading.bottom + row as i32 * spacing.row_height;
        rect(
            left + px(2),
            top,
            cell_width - px(4),
            spacing.row_height - px(2),
        )
    });
    let import = centered(
        center,
        quick_heading.bottom + rows * spacing.row_height + spacing.import_gap,
        available.min(px(226)),
        spacing.import_height,
    );
    let import = (import.right > import.left && import.bottom <= body.bottom).then_some(import);
    HomeLayout {
        body,
        dpi,
        compact,
        brand,
        search,
        quick_heading,
        links,
        import,
    }
}

/// # Safety
/// The HDC must be valid and owned by the current UI thread.
pub unsafe fn paint(
    hdc: HDC,
    layout: &HomeLayout,
    dark: bool,
    hot: Option<&Action>,
    private: bool,
    accent: u32,
) {
    let saved = SaveDC(hdc);
    if saved == 0 {
        return;
    }
    let body = layout.body;
    IntersectClipRect(hdc, body.left, body.top, body.right, body.bottom);
    let colors = Palette::current(dark, private, accent);
    let dpi = layout.dpi;
    let px = |value| scale(value, dpi);
    let compact = layout.compact;
    SetDCBrushColor(hdc, colors.background);
    FillRect(hdc, &body, GetStockObject(DC_BRUSH));
    SetBkMode(hdc, TRANSPARENT as i32);

    let brand_size = if compact { 34 } else { 45 };
    let title = Font::new(dpi, brand_size, FW_SEMIBOLD);
    let label = Font::new(dpi, 12, FW_SEMIBOLD);
    let regular = Font::new(dpi, 13, FW_NORMAL);
    let search_font = Font::new(dpi, if compact { 14 } else { 16 }, FW_NORMAL);

    paint_brand(hdc, layout, &colors, &title, &label, private);

    let search = layout.search;
    let search_hot = hot == Some(&Action::FocusAddress);
    let (search_fill, search_ink) = colors.control(search_hot);
    let search_border = if search_hot {
        colors.accent
    } else {
        colors.border
    };
    let search_center = midpoint(search.top, search.bottom);
    round_box(
        hdc,
        search,
        px(if compact { 11 } else { 15 }),
        search_fill,
        Some(search_border),
    );
    let search_icon = Glyph::new(hdc, dpi, search.left + px(23), search_center);
    search_icon.ring(-2, -2, 6, search_ink);
    search_icon.path(&[(3, 3), (8, 8)], search_ink);
    search_font.draw(
        hdc,
        "Search or enter an address",
        inset_sides(search, px(44), px(40)),
        search_ink,
        DT_LEFT,
    );
    if search.right - search.left > px(152) {
        let arrow = Glyph::new(hdc, dpi, search.right - px(24), search_center);
        arrow.path(&[(-6, 0), (6, 0)], search_ink);
        arrow.path(&[(2, -4), (6, 0), (2, 4)], search_ink);
    }

    if !compact && layout.links().next().is_some() {
        let heading = layout.quick_heading;
        label.draw(hdc, "Quick links", heading, colors.quiet, DT_LEFT);
        let rule_x = heading.left + px(77);
        let rule_y = midpoint(heading.top, heading.bottom);
        if heading.right > rule_x {
            line(hdc, rule_x, rule_y, heading.right, rule_y, colors.border);
        }
    }
    for (index, bounds) in layout.links() {
        let selected = hot == Some(&Action::Quick(index));
        paint_link(hdc, layout, index, bounds, selected, &colors, &regular);
    }
    if let Some(bounds) = layout.import {
        let selected = hot == Some(&Action::Import);
        let (fill, ink) = colors.control(selected);
        round_box(hdc, bounds, px(9), fill, Some(colors.border));
        if bounds.right - bounds.left >= px(146) {
            let icon = Glyph::new(
                hdc,
                dpi,
                bounds.left + px(19),
                midpoint(bounds.top, bounds.bottom),
            );
            icon.path(&[(0, -8), (0, 3)], ink);
            icon.path(&[(-4, -1), (0, 3), (4, -1)], ink);
            icon.path(&[(-7, 1), (-7, 7), (7, 7), (7, 1)], ink);
            regular.draw(
                hdc,
                "Import from Chrome or Edge",
                inset_sides(bounds, px(31), px(8)),
                ink,
                DT_CENTER,
            );
        } else {
            regular.draw(hdc, "Import", bounds, ink, DT_CENTER);
        }
    }
    RestoreDC(hdc, saved);
}

unsafe fn paint_brand(
    hdc: HDC,
    layout: &HomeLayout,
    colors: &Palette,
    title: &Font,
    label: &Font,
    private: bool,
) {
    let dpi = layout.dpi;
    let px = |value| scale(value, dpi);
    let brand = layout.brand;
    // The private label and the shifted title reach past the brand box.
    let damage = RECT {
        top: brand.top - px(16),
        bottom: brand.bottom + px(16),
        ..layout.body
    };
    if RectVisible(hdc, &damage) == 0 {
        return;
    }
    let center = midpoint(brand.left, brand.right);
    let middle = midpoint(brand.top, brand.bottom);
    let compact = layout.compact;
    let word_width = title
        .width(hdc, "Astra")
        .max(px(if compact { 78 } else { 103 }));
    let mark_width = px(if compact { 41 } else { 57 });
    let gap = px(10);
    let row_left = center - (word_width + mark_width + gap) / 2;
    let mark_y = middle - if private { px(7) } else { 0 };
    let mark = Glyph::new(
        hdc,
        if compact { dpi * 4 / 3 } else { dpi * 19 / 10 },
        row_left + mark_width / 2,
        mark_y,
    );
    let orbit_color = if colors.high_contrast {
        colors.ink
    } else {
        mix(colors.accent, colors.background, 56)
    };
    mark.orbit(13.0, 5.0, -32.0, 0, 360, orbit_color);
    mark.area(
        &[
            (0, -11),
            (2, -3),
            (9, 0),
            (2, 2),
            (0, 11),
            (-2, 2),
            (-9, 0),
            (-2, -3),
        ],
        colors.accent,
    );
    mark.dot(9, -6, 1, colors.accent);
    let word = rect(
        row_left + mark_width + gap,
        mark_y - (brand.bottom - brand.top) / 2,
        word_width + px(9),
        brand.bottom - brand.top,
    );
    title.draw(hdc, "Astra", word, colors.ink, DT_LEFT);
    if private {
        let subtitle = centered(
            center,
            brand.bottom - px(13),
            brand.right - brand.left,
            px(15),
        );
        label.draw(hdc, "Private browsing", subtitle, colors.quiet, DT_CENTER);
    }
}

unsafe fn paint_link(
    hdc: HDC,
    layout: &HomeLayout,
    index: usize,
    bounds: RECT,
    selected: bool,
    colors: &Palette,
    font: &Font,
) {
    let dpi = layout.dpi;
    let compact = layout.compact;
    let px = |value| scale(value, dpi);
    let (light, dark) = match index {
        0 => (0x293242, 0xE7ECF5),
        1 => (0xB52338, 0xFFA2AA),
        2 => (0x6637BF, 0xC3A6FF),
        3 => (0x246A37, 0x83D98E),
        4 => (0xA34020, 0xFFAA86),
        5 => (0x484DB3, 0xAEB6FF),
        6 => (0x34445B, 0xBED1F0),
        7 => (0x1C695E, 0x87D9CA),
        8 => (0x2259A7, 0x97C6FF),
        9 => (0xB22E45, 0xFDAEB0),
        _ => (0x246641, 0x9DDCC0),
    };
    let (hover_fill, hover_ink) = colors.control(selected);
    let glyph_ink = if colors.high_contrast {
        hover_ink
    } else {
        rgb(if colors.dark { dark } else { light })
    };
    let tile_fill = if colors.high_contrast {
        hover_fill
    } else {
        mix(
            glyph_ink,
            colors.background,
            if colors.dark { 19 } else { 10 },
        )
    };
    if selected {
        round_box(hdc, bounds, px(12), hover_fill, Some(colors.border));
    }
    let inset = px(if compact { 2 } else { 4 });
    let side = px(if compact { 24 } else { 41 }).min((bounds.right - bounds.left).max(1));
    let center = midpoint(bounds.left, bounds.right);
    let tile = centered(center, bounds.top + inset, side, side);
    round_box(hdc, tile, px(if compact { 6 } else { 11 }), tile_fill, None);
    if side >= px(24) {
        let icon = Glyph::new(hdc, dpi, center, midpoint(tile.top, tile.bottom));
        paint_service(&icon, index, glyph_ink, tile_fill);
    }
    let text = rect(
        bounds.left,
        tile.bottom + inset,
        bounds.right - bounds.left,
        px(17),
    );
    let name = if index == 10 && text.right - text.left < px(82) {
        "Drive"
    } else {
        LINKS[index].0
    };
    font.draw(hdc, name, text, hover_ink, DT_CENTER);
}

unsafe fn paint_service(icon: &Glyph, index: usize, ink: COLORREF, fill: COLORREF) {
    match index {
        0 => {
            icon.path(&[(-7, 8), (7, -8)], ink);
            icon.area(&[(-8, -8), (-3, -8), (8, 8), (3, 8)], ink);
            icon.path(&[(-5, -7), (5, 7)], fill);
        }
        1 => {
            round_box(icon.hdc, icon.bounds(-10, -7, 10, 7), icon.px(4), ink, None);
            icon.area(&[(-2, -4), (5, 0), (-2, 4)], fill);
        }
        2 => {
            icon.area(
                &[
                    (-8, -8),
                    (8, -8),
                    (8, 3),
                    (3, 8),
                    (0, 8),
                    (-4, 11),
                    (-4, 8),
                    (-8, 8),
                ],
                ink,
            );
            icon.area(&[(-5, -6), (6, -6), (6, 2), (2, 5), (-5, 5)], fill);
            icon.path(&[(-1, -4), (-1, 1)], ink);
            icon.path(&[(3, -4), (3, 1)], ink);
        }
        3 => {
            icon.area(
                &[
                    (-7, -8),
                    (-3, -8),
                    (-3, -3),
                    (2, -3),
                    (2, -8),
                    (7, -8),
                    (7, -3),
                    (3, 0),
                    (7, 3),
                    (7, 8),
                    (2, 8),
                    (2, 3),
                    (-3, 3),
                    (-3, 8),
                    (-7, 8),
                ],
                ink,
            );
        }
        4 => {
            icon.path(&[(1, -3), (2, -8), (6, -7)], ink);
            icon.dot(7, -7, 2, ink);
            icon.dot(-8, 0, 2, ink);
            icon.dot(8, 0, 2, ink);
            oval(icon.hdc, icon.bounds(-8, -4, 8, 7), Some(ink), None);
            icon.dot(-3, 0, 1, fill);
            icon.dot(3, 0, 1, fill);
            icon.path(&[(-3, 3), (-1, 4), (1, 4), (3, 3)], fill);
        }
        5 => {
            icon.area(
                &[
                    (-10, 5),
                    (-8, -4),
                    (-4, -7),
                    (-2, -5),
                    (2, -5),
                    (4, -7),
                    (8, -4),
                    (10, 5),
                    (5, 7),
                    (3, 5),
                    (-3, 5),
                    (-5, 7),
                ],
                ink,
            );
            icon.dot(-4, 0, 1, fill);
            icon.dot(4, 0, 1, fill);
        }
        6 => {
            icon.path(&[(-5, -4), (-5, 4)], ink);
            icon.path(&[(-5, 2), (0, 2), (5, -2), (5, -4)], ink);
            icon.ring(-5, -6, 2, ink);
            icon.ring(5, -6, 2, ink);
            icon.ring(-5, 6, 2, ink);
        }
        7 => {
            round_box(icon.hdc, icon.bounds(-9, -7, 9, 6), icon.px(4), ink, None);
            icon.area(&[(-6, 4), (-6, 9), (-1, 4)], ink);
            for x in [-4, 0, 4] {
                icon.dot(x, -1, 1, fill);
            }
        }
        8 => {
            icon.orbit(8.0, 8.0, 0.0, 345, 675, ink);
            icon.orbit(7.0, 7.0, 0.0, 345, 665, ink);
            icon.path(&[(1, -1), (8, -1), (8, 1), (1, 1)], ink);
        }
        9 => {
            round_box(
                icon.hdc,
                icon.bounds(-9, -6, 9, 7),
                icon.px(3),
                fill,
                Some(ink),
            );
            icon.path(&[(-8, -5), (0, 1), (8, -5)], ink);
            icon.path(&[(-8, -4), (0, 2), (8, -4)], ink);
        }
        _ => {
            icon.area(&[(-3, -8), (3, -8), (10, 4), (4, 4)], ink);
            icon.area(&[(-4, -7), (-1, -2), (-7, 8), (-10, 3)], ink);
            icon.area(&[(-4, 4), (10, 4), (7, 9), (-7, 9)], ink);
        }
    }
}

struct Palette {
    dark: bool,
    high_contrast: bool,
    background: COLORREF,
    surface: COLORREF,
    hover: COLORREF,
    hover_ink: COLORREF,
    ink: COLORREF,
    quiet: COLORREF,
    border: COLORREF,
    accent: COLORREF,
}

impl Palette {
    unsafe fn current(dark: bool, private: bool, accent: u32) -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let high_contrast = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&mut contrast as *mut HIGHCONTRASTW).cast(),
            0,
        ) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON != 0;
        if high_contrast {
            return Self {
                dark,
                high_contrast,
                background: GetSysColor(COLOR_WINDOW),
                surface: GetSysColor(COLOR_WINDOW),
                hover: GetSysColor(COLOR_HIGHLIGHT),
                hover_ink: GetSysColor(COLOR_HIGHLIGHTTEXT),
                ink: GetSysColor(COLOR_WINDOWTEXT),
                quiet: GetSysColor(COLOR_WINDOWTEXT),
                border: GetSysColor(COLOR_WINDOWTEXT),
                accent: GetSysColor(COLOR_HOTLIGHT),
            };
        }
        let (background, surface, ink, quiet, border) = if dark {
            (0x1C202A, 0x292E3B, 0xF2F4FB, 0xAFB9CE, 0x3F485B)
        } else {
            (0xF8F9FC, 0xFFFFFF, 0x1B2436, 0x536079, 0xD6DDEA)
        };
        let background = rgb(background);
        let surface = rgb(surface);
        let ink = rgb(ink);
        let accent = rgb(if private { 0x8867DF } else { accent });
        Self {
            dark,
            high_contrast,
            background,
            surface,
            hover: mix(accent, surface, if dark { 19 } else { 9 }),
            hover_ink: ink,
            ink,
            quiet: rgb(quiet),
            border: rgb(border),
            accent: mix(accent, ink, 77),
        }
    }

    fn control(&self, hot: bool) -> (COLORREF, COLORREF) {
        if hot {
            (self.hover, self.hover_ink)
        } else {
            (self.surface, self.ink)
        }
    }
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
            DrawTextW(
                hdc,
                units.as_ptr(),
                units.len() as i32,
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
                CLEARTYPE_QUALITY.into(),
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

struct Glyph {
    hdc: HDC,
    dpi: u32,
    x: i32,
    y: i32,
}

impl Glyph {
    fn new(hdc: HDC, dpi: u32, x: i32, y: i32) -> Self {
        Self { hdc, dpi, x, y }
    }

    fn px(&self, value: i32) -> i32 {
        scale(value, self.dpi)
    }

    fn point(&self, (x, y): (i32, i32)) -> POINT {
        POINT {
            x: self.x + self.px(x),
            y: self.y + self.px(y),
        }
    }

    fn bounds(&self, left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        let upper = self.point((left, top));
        let lower = self.point((right, bottom));
        RECT {
            left: upper.x,
            top: upper.y,
            right: lower.x,
            bottom: lower.y,
        }
    }

    unsafe fn path<const N: usize>(&self, vertices: &[(i32, i32); N], color: COLORREF) {
        let points = vertices.map(|point| self.point(point));
        let previous = select_pen(self.hdc, Some(color));
        Polyline(self.hdc, points.as_ptr(), points.len() as i32);
        SelectObject(self.hdc, previous);
    }

    unsafe fn area<const N: usize>(&self, vertices: &[(i32, i32); N], color: COLORREF) {
        let points = vertices.map(|point| self.point(point));
        let pen = select_pen(self.hdc, None);
        let brush = select_brush(self.hdc, Some(color));
        Polygon(self.hdc, points.as_ptr(), points.len() as i32);
        SelectObject(self.hdc, brush);
        SelectObject(self.hdc, pen);
    }

    unsafe fn ring(&self, x: i32, y: i32, radius: i32, color: COLORREF) {
        oval(
            self.hdc,
            self.bounds(x - radius, y - radius, x + radius + 1, y + radius + 1),
            None,
            Some(color),
        );
    }

    unsafe fn dot(&self, x: i32, y: i32, radius: i32, color: COLORREF) {
        oval(
            self.hdc,
            self.bounds(x - radius, y - radius, x + radius + 1, y + radius + 1),
            Some(color),
            None,
        );
    }

    unsafe fn orbit(&self, rx: f32, ry: f32, tilt: f32, start: i32, end: i32, color: COLORREF) {
        let (tilt_sin, tilt_cos) = tilt.to_radians().sin_cos();
        let dpi_factor = self.dpi as f32 / 96.0;
        let points: Vec<_> = (start..=end)
            .step_by(6)
            .map(|angle| {
                let (sine, cosine) = (angle as f32).to_radians().sin_cos();
                let x = rx * cosine;
                let y = ry * sine;
                POINT {
                    x: self.x + (dpi_factor * (x * tilt_cos - y * tilt_sin)).round() as i32,
                    y: self.y + (dpi_factor * (x * tilt_sin + y * tilt_cos)).round() as i32,
                }
            })
            .collect();
        let pen = select_pen(self.hdc, Some(color));
        Polyline(self.hdc, points.as_ptr(), points.len() as i32);
        SelectObject(self.hdc, pen);
    }
}

unsafe fn line(hdc: HDC, x: i32, y: i32, end_x: i32, end_y: i32, color: COLORREF) {
    let pen = select_pen(hdc, Some(color));
    MoveToEx(hdc, x, y, std::ptr::null_mut());
    LineTo(hdc, end_x, end_y);
    SelectObject(hdc, pen);
}

unsafe fn round_box(hdc: HDC, bounds: RECT, radius: i32, fill: COLORREF, edge: Option<COLORREF>) {
    if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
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

unsafe fn oval(hdc: HDC, bounds: RECT, fill: Option<COLORREF>, edge: Option<COLORREF>) {
    let pen = select_pen(hdc, edge);
    let brush = select_brush(hdc, fill);
    Ellipse(hdc, bounds.left, bounds.top, bounds.right, bounds.bottom);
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
    fn short_home_keeps_all_actions_inside_the_content_area() {
        for dpi in [96, 120, 144, 192] {
            for (width, height) in [(430, 260), (360, 310), (500, 430)] {
                let body = rect(24, 40, scale(width, dpi), scale(height, dpi));
                let home = layout(body, dpi);
                assert!(home.compact);
                assert_eq!(home.quick_heading.top, home.quick_heading.bottom);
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
    fn roomy_home_keeps_the_quick_links_heading() {
        let home = layout(rect(0, 80, 800, 600), 96);
        assert!(!home.compact);
        assert!(home.quick_heading.bottom > home.quick_heading.top);
        assert_eq!(home.links().count(), LINKS.len());
        assert!(home.import.is_some());
    }
}
