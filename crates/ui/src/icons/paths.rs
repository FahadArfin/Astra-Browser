use super::{Glyph, ICON_SIDE, MAX_SIDE, STROKE};

type Point = (f32, f32);
type Bounds = (f32, f32, f32, f32);

pub(super) fn rasterize(glyph: Glyph, side: usize) -> Box<[u8]> {
    let mut raster = Raster {
        side,
        samples: [0; MAX_SIDE * MAX_SIDE],
    };
    raster.glyph(glyph);
    raster.samples[..side * side]
        .iter()
        .map(|samples| ((samples.count_ones() * 255 + 8) / 16) as u8)
        .collect()
}

struct Raster {
    side: usize,
    // A union of covered subpixels keeps overlaps between rounded strokes
    // smooth without darkening the ends or corners.
    samples: [u16; MAX_SIDE * MAX_SIDE],
}

impl Raster {
    fn glyph(&mut self, glyph: Glyph) {
        use Glyph::*;
        match glyph {
            Back | Forward => {
                let arrow = if glyph == Back {
                    [(7.0, 3.5), (2.5, 8.0), (7.0, 12.5), (13.5, 8.0)]
                } else {
                    [(9.0, 3.5), (13.5, 8.0), (9.0, 12.5), (2.5, 8.0)]
                };
                self.path(&arrow[..3]);
                self.line(arrow[1], arrow[3], STROKE);
            }
            Home => {
                self.path(&[
                    (2.5, 7.0),
                    (8.0, 2.4),
                    (13.5, 7.0),
                    (13.5, 13.2),
                    (9.7, 13.2),
                    (9.7, 9.8),
                    (6.3, 9.8),
                    (6.3, 13.2),
                    (2.5, 13.2),
                    (2.5, 7.0),
                ]);
            }
            Reload => {
                self.arc((8.0, 8.0), (5.6, 5.6), 16.0, 325.0);
                self.path(&[(9.8, 5.5), (13.5, 5.5), (13.5, 1.8)]);
            }
            Close | WindowClose => {
                let reach = if glyph == Close { 4.0 } else { 5.0 };
                let (lo, hi) = (8.0 - reach, 8.0 + reach);
                self.line((lo, lo), (hi, hi), STROKE);
                self.line((lo, hi), (hi, lo), STROKE);
            }
            Download => {
                self.line((8.0, 2.3), (8.0, 10.6), STROKE);
                self.path(&[(4.7, 7.5), (8.0, 10.8), (11.3, 7.5)]);
                self.line((2.7, 13.4), (13.3, 13.4), STROKE);
            }
            More => {
                for x in [3.0, 8.0, 13.0] {
                    self.dot((x, 8.0), 1.42);
                }
            }
            Bookmark => self.star((8.0, 8.2), 6.1, 2.75),
            Bookmarks => {
                self.star((5.15, 8.2), 4.45, 2.0);
                for y in [4.9, 8.0, 11.1] {
                    self.line((10.8, y), (14.1, y), STROKE);
                }
            }
            Folder => self.path(&[
                (2.0, 3.5),
                (6.1, 3.5),
                (7.7, 5.2),
                (14.0, 5.2),
                (14.0, 12.7),
                (2.0, 12.7),
                (2.0, 3.5),
            ]),
            Page => {
                self.path(&[
                    (3.5, 2.0),
                    (8.9, 2.0),
                    (12.5, 5.6),
                    (12.5, 14.0),
                    (3.5, 14.0),
                    (3.5, 2.0),
                ]);
                self.path(&[(8.9, 2.0), (8.9, 5.6), (12.5, 5.6)]);
                self.line((6.0, 9.1), (10.0, 9.1), STROKE);
                self.line((6.0, 11.5), (10.0, 11.5), STROKE);
            }
            Settings => {
                // Six facets and a hub stay distinct at toolbar size.
                self.ring((8.0, 8.0), 2.0);
                self.path(&[
                    (6.5, 1.5),
                    (9.5, 1.5),
                    (10.0, 3.0),
                    (11.3, 3.8),
                    (12.8, 3.5),
                    (14.3, 6.1),
                    (13.2, 7.3),
                    (13.2, 8.7),
                    (14.3, 9.9),
                    (12.8, 12.5),
                    (11.3, 12.2),
                    (10.0, 13.0),
                    (9.5, 14.5),
                    (6.5, 14.5),
                    (6.0, 13.0),
                    (4.7, 12.2),
                    (3.2, 12.5),
                    (1.7, 9.9),
                    (2.8, 8.7),
                    (2.8, 7.3),
                    (1.7, 6.1),
                    (3.2, 3.5),
                    (4.7, 3.8),
                    (6.0, 3.0),
                    (6.5, 1.5),
                ]);
            }
            Extension => self.path(&[
                (6.1, 3.8),
                (6.1, 2.9),
                (6.5, 2.0),
                (7.4, 1.6),
                (8.3, 2.0),
                (8.7, 2.9),
                (8.7, 3.8),
                (13.1, 3.8),
                (13.1, 6.5),
                (12.2, 6.5),
                (11.3, 6.9),
                (10.9, 7.8),
                (11.3, 8.7),
                (12.2, 9.1),
                (13.1, 9.1),
                (13.1, 13.6),
                (9.6, 13.6),
                (9.6, 12.7),
                (9.2, 11.8),
                (8.3, 11.4),
                (7.4, 11.8),
                (7.0, 12.7),
                (7.0, 13.6),
                (2.6, 13.6),
                (2.6, 3.8),
                (6.1, 3.8),
            ]),
            Search => {
                self.ring((6.7, 6.7), 4.4);
                self.line((9.8, 9.8), (13.45, 13.45), STROKE);
            }
            HorizontalTabs | Sidebar => {
                self.round_rect((1.8, 2.9, 14.2, 13.1), 2.0);
                if glyph == HorizontalTabs {
                    self.line((1.8, 6.5), (14.2, 6.5), STROKE);
                    self.line((6.5, 2.9), (6.5, 6.5), STROKE);
                } else {
                    self.line((6.2, 2.9), (6.2, 13.1), STROKE);
                }
            }
            Workspace => {
                for (x, y) in [(2.1, 2.1), (9.25, 2.1), (2.1, 9.25), (9.25, 9.25)] {
                    self.round_rect((x, y, x + 4.65, y + 4.65), 0.9);
                }
            }
            Profile => {
                self.ring((8.0, 5.0), 2.65);
                self.arc((8.0, 13.4), (5.5, 3.85), 180.0, 360.0);
            }
            Shield => {
                self.path(&[
                    (8., 1.6),
                    (13.5, 3.6),
                    (13.5, 7.),
                    (12.8, 9.9),
                    (11., 12.3),
                    (8., 14.4),
                    (5., 12.3),
                    (3.2, 9.9),
                    (2.5, 7.),
                    (2.5, 3.6),
                    (8., 1.6),
                ]);
                self.path(&[(5.5, 7.5), (7.3, 9.3), (10.6, 5.9)]);
            }
            Lock => {
                self.round_rect((3.2, 7.0, 12.8, 13.8), 1.6);
                self.path(&[(5.3, 7.0), (5.3, 4.9)]);
                self.arc((8.0, 4.9), (2.7, 2.7), 180.0, 360.0);
                self.line((10.7, 4.9), (10.7, 7.0), STROKE);
                self.dot((8.0, 10.3), 0.92);
            }
            Add => {
                self.line((2.7, 8.0), (13.3, 8.0), STROKE);
                self.line((8.0, 2.7), (8.0, 13.3), STROKE);
            }
            Info => {
                self.ring((8.0, 8.0), 6.0);
                self.dot((8.0, 5.2), 0.92);
                self.line((8.0, 7.8), (8.0, 11.2), STROKE);
            }
            Warning => {
                self.path(&[(8.0, 2.0), (1.75, 13.5), (14.25, 13.5), (8.0, 2.0)]);
                self.line((8.0, 6.15), (8.0, 8.8), STROKE);
                self.dot((8.0, 11.0), 0.86);
            }
            Globe => {
                self.ring((8.0, 8.0), 6.0);
                self.arc((8.0, 8.0), (2.8, 6.0), 0.0, 360.0);
                self.line((2.0, 8.0), (14.0, 8.0), STROKE);
            }
            Pin => {
                self.path(&[
                    (8.9, 2.1),
                    (13.6, 6.8),
                    (11.4, 8.1),
                    (10.1, 11.6),
                    (4.4, 6.0),
                    (8.0, 4.5),
                    (8.9, 2.1),
                ]);
                self.line((7.2, 8.8), (2.8, 13.2), STROKE);
            }
            Volume | Mute => {
                self.path(&[
                    (1.65, 6.0),
                    (4.3, 6.0),
                    (7.6, 3.2),
                    (7.6, 12.8),
                    (4.3, 10.0),
                    (1.65, 10.0),
                    (1.65, 6.0),
                ]);
                if glyph == Volume {
                    self.arc((7.15, 8.0), (4.2, 4.2), -42.0, 42.0);
                    self.arc((7.15, 8.0), (6.9, 6.9), -42.0, 42.0);
                } else {
                    self.line((10.6, 6.4), (13.8, 9.6), STROKE);
                    self.line((13.8, 6.4), (10.6, 9.6), STROKE);
                }
            }
            ChevronRight => self.path(&[(6.25, 4.5), (9.75, 8.0), (6.25, 11.5)]),
            ChevronDown => self.path(&[(4.5, 6.25), (8.0, 9.75), (11.5, 6.25)]),
            Minimize => self.line((3.0, 8.0), (13.0, 8.0), 1.4),
            Maximize => self.round_rect((3.0, 3.0, 13.0, 13.0), 0.9),
            Restore => {
                self.round_rect((2.75, 5.2, 10.8, 13.25), 0.8);
                self.path(&[(5.25, 2.75), (13.25, 2.75), (13.25, 10.8)]);
            }
        }
    }

    fn path(&mut self, points: &[Point]) {
        for pair in points.windows(2) {
            self.line(pair[0], pair[1], STROKE);
        }
    }

    fn line(&mut self, (ax, ay): Point, (bx, by): Point, width: f32) {
        let radius = width / 2.0;
        let (dx, dy) = (bx - ax, by - ay);
        let length_squared = dx * dx + dy * dy;
        self.cover(
            (
                ax.min(bx) - radius,
                ay.min(by) - radius,
                ax.max(bx) + radius,
                ay.max(by) + radius,
            ),
            |(x, y)| {
                let (x, y) = (x - ax, y - ay);
                let fraction = ((x * dx + y * dy) / length_squared).clamp(0.0, 1.0);
                let (x, y) = (x - fraction * dx, y - fraction * dy);
                x * x + y * y <= radius * radius
            },
        );
    }

    fn arc(&mut self, center: Point, radii: Point, from: f32, to: f32) {
        let point = |degrees: f32| {
            let (sin, cos) = degrees.to_radians().sin_cos();
            (center.0 + radii.0 * cos, center.1 + radii.1 * sin)
        };
        let pieces = ((to - from).abs() / 12.0).ceil() as u32;
        let mut last = point(from);
        for step in 1..=pieces {
            let next = point(from + (to - from) * step as f32 / pieces as f32);
            self.line(last, next, STROKE);
            last = next;
        }
    }

    fn star(&mut self, center: Point, outer: f32, inner: f32) {
        let mut points = [(0.0, 0.0); 11];
        for (index, point) in points.iter_mut().enumerate() {
            let (sin, cos) = (index as f32 * 36.0 - 90.0).to_radians().sin_cos();
            let radius = if index % 2 == 0 { outer } else { inner };
            *point = (center.0 + radius * cos, center.1 + radius * sin);
        }
        self.path(&points);
    }

    fn round_rect(&mut self, (left, top, right, bottom): Bounds, corner: f32) {
        let radius = STROKE / 2.0;
        let outer = (left - radius, top - radius, right + radius, bottom + radius);
        let inner = (left + radius, top + radius, right - radius, bottom - radius);
        self.cover(outer, |point| {
            inside_round_rect(outer, corner + radius, point)
                && !inside_round_rect(inner, (corner - radius).max(0.0), point)
        });
    }

    fn dot(&mut self, center: Point, radius: f32) {
        self.circle(center, radius, 0.0);
    }

    fn ring(&mut self, center: Point, radius: f32) {
        self.circle(center, radius + STROKE / 2.0, radius - STROKE / 2.0);
    }

    fn circle(&mut self, (cx, cy): Point, outer: f32, inner: f32) {
        self.cover(
            (cx - outer, cy - outer, cx + outer, cy + outer),
            |(x, y)| {
                let (x, y) = (x - cx, y - cy);
                let distance = x * x + y * y;
                distance <= outer * outer && distance >= inner * inner
            },
        );
    }

    fn cover(&mut self, (left, top, right, bottom): Bounds, contains: impl Fn(Point) -> bool) {
        let scale = self.side as f32 / ICON_SIDE;
        let x_range = (left * scale).floor().max(0.0) as usize
            ..((right * scale).ceil() as usize).min(self.side);
        let y_range = (top * scale).floor().max(0.0) as usize
            ..((bottom * scale).ceil() as usize).min(self.side);
        let to_dip =
            |pixel: usize, sample: usize| (pixel as f32 + (sample as f32 + 0.5) / 4.0) / scale;
        for y in y_range {
            for x in x_range.clone() {
                let covered = &mut self.samples[y * self.side + x];
                if *covered == u16::MAX {
                    continue;
                }
                for sub_y in 0..4 {
                    for sub_x in 0..4 {
                        let bit = 1 << (sub_y * 4 + sub_x);
                        if *covered & bit == 0 && contains((to_dip(x, sub_x), to_dip(y, sub_y))) {
                            *covered |= bit;
                        }
                    }
                }
            }
        }
    }
}

fn inside_round_rect((left, top, right, bottom): Bounds, corner: f32, (x, y): Point) -> bool {
    let dx = (left + corner - x).max(x - right + corner).max(0.0);
    let dy = (top + corner - y).max(y - bottom + corner).max(0.0);
    dx * dx + dy * dy <= corner * corner
}
