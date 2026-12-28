use crate::icons::GlyphPainter;
use std::{cell::RefCell, collections::VecDeque};
use windows_sys::Win32::{
    Foundation::{COLORREF, RECT},
    Graphics::Gdi::HDC,
};

const MAX_SIDE: i32 = 96;
const MASK_BUDGET: usize = 48 * 1024;
const SAMPLES: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    Orbit,
    Compass,
    Service(usize),
    Import,
}

struct Mask {
    mark: Mark,
    side: usize,
    coverage: Box<[u8]>,
}

#[derive(Default)]
struct MaskCache {
    entries: VecDeque<Mask>,
    bytes: usize,
}

impl MaskCache {
    fn get(&mut self, mark: Mark, side: usize) -> &[u8] {
        let entry = if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.mark == mark && entry.side == side)
        {
            self.entries.remove(index).unwrap()
        } else {
            let coverage = rasterize(mark, side);
            while self.bytes + coverage.len() > MASK_BUDGET {
                self.bytes -= self.entries.pop_front().unwrap().coverage.len();
            }
            self.bytes += coverage.len();
            Mask {
                mark,
                side,
                coverage,
            }
        };
        self.entries.push_back(entry);
        &self.entries.back().unwrap().coverage
    }
}

thread_local! {
    static MASKS: RefCell<MaskCache> = RefCell::new(MaskCache::default());
}

pub(super) unsafe fn draw(
    painter: &GlyphPainter,
    dc: HDC,
    mark: Mark,
    bounds: RECT,
    side: i32,
    color: COLORREF,
) -> bool {
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let target = side.min(width).min(height);
    if target < 8 {
        return false;
    }
    let left = bounds.left + (width - target) / 2;
    let top = bounds.top + (height - target) / 2;
    let destination = RECT {
        left,
        top,
        right: left + target,
        bottom: top + target,
    };
    let side = target.min(MAX_SIDE);
    MASKS.with(|masks| {
        let mut masks = masks.borrow_mut();
        let mask = masks.get(mark, side as usize);
        painter.draw_mask(dc, destination, side, mask, color)
    })
}

fn rasterize(mark: Mark, side: usize) -> Box<[u8]> {
    let scale = match mark {
        Mark::Orbit | Mark::Compass => 30.0,
        Mark::Service(_) | Mark::Import => 22.0,
    } / side as f32;
    let place = |pixel: usize, sample: usize| {
        (pixel as f32 - side as f32 / 2.0 + (sample as f32 + 0.5) / SAMPLES as f32) * scale
    };
    let mut mask = vec![0; side * side];
    let sample_count = SAMPLES * SAMPLES;
    for (i, covered) in mask.iter_mut().enumerate() {
        let mut matches = 0;
        for y in 0..SAMPLES {
            for x in 0..SAMPLES {
                let point = Point(place(i % side, x), place(i / side, y));
                matches += usize::from(contains(mark, point));
            }
        }
        *covered = ((matches * 255 + sample_count / 2) / sample_count) as u8;
    }
    mask.into_boxed_slice()
}

#[derive(Clone, Copy)]
struct Point(f32, f32);

impl Point {
    fn disk(self, center: (f32, f32), radius: f32) -> bool {
        square(self.0 - center.0) + square(self.1 - center.1) <= square(radius)
    }

    fn ring(self, center: (f32, f32), radius: f32, width: f32) -> bool {
        self.disk(center, radius + width / 2.0) && !self.disk(center, radius - width / 2.0)
    }

    fn ellipse(self, center: (f32, f32), radii: (f32, f32)) -> bool {
        square((self.0 - center.0) / radii.0) + square((self.1 - center.1) / radii.1) <= 1.0
    }

    fn rounded(self, center: (f32, f32), half: (f32, f32), radius: f32) -> bool {
        let x = (self.0 - center.0).abs() - half.0 + radius;
        let y = (self.1 - center.1).abs() - half.1 + radius;
        square(x.max(0.0)) + square(y.max(0.0)) <= square(radius)
    }

    fn stroke(self, vertices: &[(f32, f32)], width: f32) -> bool {
        vertices.windows(2).any(|pair| {
            let (a, b) = (pair[0], pair[1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let along = ((self.0 - a.0) * dx + (self.1 - a.1) * dy) / (square(dx) + square(dy));
            let along = along.clamp(0.0, 1.0);
            self.disk((a.0 + along * dx, a.1 + along * dy), width / 2.0)
        })
    }

    fn polygon(self, vertices: &[(f32, f32)]) -> bool {
        let mut inside = false;
        let mut a = vertices[vertices.len() - 1];
        for &b in vertices {
            if (a.1 > self.1) != (b.1 > self.1)
                && self.0 < (b.0 - a.0) * (self.1 - a.1) / (b.1 - a.1) + a.0
            {
                inside = !inside;
            }
            a = b;
        }
        inside
    }
}

fn square(value: f32) -> f32 {
    value * value
}

fn contains(mark: Mark, p: Point) -> bool {
    match mark {
        Mark::Orbit => {
            // Ellipse tilted to match the Astra compass, with its satellite on the upper arc.
            let rotated = Point(p.0 * 0.848 - p.1 * 0.530, p.0 * 0.530 + p.1 * 0.848);
            (rotated.ellipse((0.0, 0.0), (14.6, 5.6)) && !rotated.ellipse((0.0, 0.0), (13.4, 4.4)))
                || rotated.disk((13.7, -2.1), 1.3)
        }
        Mark::Compass => {
            // Concave sides meet in four points; the vertical axis is slightly longer.
            let x = p.0.abs() / 10.0;
            let y = p.1.abs() / 12.3;
            x + y + 2.9 * x * y <= 1.0
        }
        Mark::Import => {
            p.stroke(&[(-6.7, 1.5), (-6.7, 6.5), (6.7, 6.5), (6.7, 1.5)], 1.7)
                || p.stroke(&[(0.0, -7.8), (0.0, 2.0)], 1.7)
                || p.stroke(&[(-3.8, -1.3), (0.0, 2.4), (3.8, -1.3)], 1.7)
        }
        Mark::Service(index) => service(index, p),
    }
}

fn service(index: usize, p: Point) -> bool {
    match index {
        0 => {
            p.stroke(&[(-6.7, 7.6), (6.7, -7.6)], 1.45)
                || (p.polygon(&[(-8.2, -8.0), (-3.4, -8.0), (8.2, 8.0), (3.4, 8.0)])
                    && !p.stroke(&[(-5.7, -7.0), (5.7, 7.0)], 1.45))
        }
        1 => {
            p.rounded((0.0, 0.0), (9.7, 6.7), 3.5)
                && !p.polygon(&[(-2.4, -3.5), (4.2, 0.0), (-2.4, 3.5)])
        }
        2 => {
            let body = p.polygon(&[
                (-8.0, -8.0),
                (8.0, -8.0),
                (8.0, 3.0),
                (3.0, 7.8),
                (0.0, 7.8),
                (-4.0, 10.0),
                (-4.0, 7.8),
                (-8.0, 7.8),
            ]);
            let cutout = p.polygon(&[
                (-5.3, -5.8),
                (5.8, -5.8),
                (5.8, 1.9),
                (2.0, 5.0),
                (-5.3, 5.0),
            ]);
            (body && !cutout)
                || p.stroke(&[(-1.3, -3.8), (-1.3, 1.6)], 1.5)
                || p.stroke(&[(2.7, -3.8), (2.7, 1.6)], 1.5)
        }
        3 => p.polygon(&[
            (-7.2, -8.0),
            (-2.8, -8.0),
            (-2.8, -3.1),
            (1.8, -3.1),
            (1.8, -8.0),
            (7.2, -8.0),
            (7.2, -3.3),
            (3.7, 0.0),
            (7.2, 3.4),
            (7.2, 8.0),
            (1.8, 8.0),
            (1.8, 3.0),
            (-2.8, 3.0),
            (-2.8, 8.0),
            (-7.2, 8.0),
        ]),
        4 => {
            let head = p.ellipse((0.0, 1.5), (8.0, 5.4))
                || p.disk((-7.7, 0.6), 2.0)
                || p.disk((7.7, 0.6), 2.0);
            let face = p.disk((-3.2, 0.4), 1.0)
                || p.disk((3.2, 0.4), 1.0)
                || p.stroke(&[(-3.2, 3.0), (-1.5, 3.8), (1.5, 3.8), (3.2, 3.0)], 1.05);
            (head && !face)
                || p.stroke(&[(0.8, -3.2), (2.4, -7.9), (6.2, -7.0)], 1.4)
                || p.disk((7.1, -6.8), 2.1)
        }
        5 => {
            p.polygon(&[
                (-10.0, 4.8),
                (-8.0, -3.8),
                (-4.4, -6.8),
                (-2.0, -5.4),
                (2.0, -5.4),
                (4.4, -6.8),
                (8.0, -3.8),
                (10.0, 4.8),
                (5.4, 7.0),
                (2.8, 4.8),
                (-2.8, 4.8),
                (-5.4, 7.0),
            ]) && !p.ellipse((-3.8, 0.1), (1.4, 1.7))
                && !p.ellipse((3.8, 0.1), (1.4, 1.7))
        }
        6 => {
            p.stroke(&[(-4.8, -3.7), (-4.8, 3.7)], 1.5)
                || p.stroke(&[(-4.8, 1.3), (0.2, 1.3), (4.8, -1.7), (4.8, -3.7)], 1.5)
                || p.ring((-4.8, -6.1), 2.0, 1.4)
                || p.ring((4.8, -6.1), 2.0, 1.4)
                || p.ring((-4.8, 6.1), 2.0, 1.4)
        }
        7 => {
            (p.rounded((0.0, -0.8), (8.7, 6.3), 4.1)
                || p.polygon(&[(-5.9, 3.4), (-5.9, 8.7), (-0.5, 3.4)]))
                && ![-4.2, 0.0, 4.2].iter().any(|&x| p.disk((x, -0.8), 1.03))
        }
        8 => {
            (p.ring((0.0, 0.0), 7.4, 2.2) && !(p.0 > 0.1 && p.1 < -0.7 && p.1 > -p.0))
                || p.rounded((4.1, 0.2), (4.2, 1.1), 0.45)
        }
        9 => {
            (p.rounded((0.0, 0.0), (9.0, 6.5), 2.1) && !p.rounded((0.0, 0.0), (7.4, 4.9), 1.0))
                || p.stroke(&[(-7.9, -4.9), (0.0, 1.6), (7.9, -4.9)], 1.6)
        }
        10 => {
            p.polygon(&[(-2.8, -8.2), (3.0, -8.2), (10.0, 3.2), (4.1, 3.2)])
                || p.polygon(&[(-4.0, -7.1), (-1.2, -2.1), (-7.0, 8.4), (-10.0, 3.1)])
                || p.polygon(&[(-3.9, 4.2), (9.9, 4.2), (7.1, 8.8), (-6.6, 8.8)])
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mark_has_transparent_and_antialiased_pixels_at_supported_dpis() {
        for side in [16, 20, 24, 32, 44, 66] {
            let marks = [Mark::Orbit, Mark::Compass, Mark::Import]
                .into_iter()
                .chain((0..super::super::LINKS.len()).map(Mark::Service));
            for mark in marks {
                let coverage = rasterize(mark, side);
                assert_eq!(coverage[0], 0);
                assert_eq!(coverage[side * side - 1], 0);
                assert!(coverage.iter().any(|&value| value > 128));
                assert!(coverage.iter().any(|value| (1..255).contains(value)));
            }
        }
    }

    #[test]
    fn coverage_cache_stays_within_the_pixel_budget() {
        let mut cache = MaskCache::default();
        for side in [44, 55, 66, 88, 96] {
            for mark in [Mark::Orbit, Mark::Compass, Mark::Import, Mark::Service(1)] {
                assert_eq!(cache.get(mark, side).len(), side * side);
                assert!(cache.bytes <= MASK_BUDGET);
            }
        }
        assert_eq!(
            cache.bytes,
            cache
                .entries
                .iter()
                .map(|mask| mask.coverage.len())
                .sum::<usize>()
        );
    }
}
