use png::{BitDepth, ColorType, Decoder, Limits, Transformations};
use std::{io::Cursor, mem::size_of, ptr::null_mut, sync::Mutex};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

const NIGHT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/alpine-night.png"
));
const DAWN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/alpine-dawn.png"
));
const MAX_IMAGE_BYTES: usize = 4_800_000;

struct Wallpaper {
    dark: bool,
    info: BITMAPINFO,
    pixels: Box<[u8]>,
}

// All home panes share one theme's decoded pixels. GDI reads the DIB directly
// from this buffer, so the cache owns no bitmap handles or viewport surfaces.
static WALLPAPER: Mutex<Option<Wallpaper>> = Mutex::new(None);

impl Wallpaper {
    fn decode(dark: bool) -> Option<Self> {
        let mut decoder = Decoder::new_with_limits(
            Cursor::new(if dark { NIGHT } else { DAWN }),
            Limits { bytes: 1024 * 1024 },
        );
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_transformations(Transformations::normalize_to_color8());
        let header = decoder.read_header_info().ok()?;
        let (width, height) = (header.width as usize, header.height as usize);
        if header.interlaced || !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
            return None;
        }
        let stride = (width * 3).next_multiple_of(4);
        let size = stride * height;
        if size > MAX_IMAGE_BYTES {
            return None;
        }

        let mut reader = decoder.read_info().ok()?;
        let (color, depth) = reader.output_color_type();
        if depth != BitDepth::Eight
            || color == ColorType::Indexed
            || reader.info().animation_control.is_some()
        {
            return None;
        }
        let channels = color.samples();
        let matte = if dark {
            [36u8, 23, 14]
        } else {
            [239, 227, 218]
        };
        // Negative height declares top-down rows. Decode directly into padded
        // BGR24 scanlines using the PNG reader's single reusable row buffer.
        let mut pixels = vec![0; size].into_boxed_slice();
        for row in pixels.chunks_exact_mut(stride) {
            let source = reader.next_row().ok()??.data();
            if source.len() != width * channels {
                return None;
            }
            let dest = row[..width * 3].as_chunks_mut::<3>().0.iter_mut();
            if color == ColorType::Rgb {
                for (bgr, rgb) in dest.zip(source.as_chunks::<3>().0) {
                    bgr.copy_from_slice(&[rgb[2], rgb[1], rgb[0]]);
                }
            } else {
                for (bgr, pixel) in dest.zip(source.chunks_exact(channels)) {
                    let (color, alpha) = match *pixel {
                        [r, g, b, a] => ([b, g, r], a),
                        [gray, a] => ([gray; 3], a),
                        [gray] => ([gray; 3], 255),
                        _ => return None,
                    };
                    let alpha = u16::from(alpha);
                    for (index, dest) in bgr.iter_mut().enumerate() {
                        let channel = u16::from(color[index]);
                        let background = u16::from(matte[index]);
                        *dest = ((channel * alpha + background * (255 - alpha) + 127) / 255) as u8;
                    }
                }
            }
        }
        reader.finish().ok()?;

        Some(Self {
            dark,
            info: BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 24,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            },
            pixels,
        })
    }

    fn cover(&self, body: RECT) -> Option<(i32, i32, i32, i32)> {
        let width = i64::from(body.right) - i64::from(body.left);
        let height = i64::from(body.bottom) - i64::from(body.top);
        let image_width = i64::from(self.info.bmiHeader.biWidth);
        let image_height = -i64::from(self.info.bmiHeader.biHeight);
        let (scaled_width, scaled_height) = if width * image_height >= height * image_width {
            (
                width,
                (width * image_height + image_width - 1) / image_width,
            )
        } else {
            (
                (height * image_width + image_height - 1) / image_height,
                height,
            )
        };

        // Keep the low horizon at the same relative height as the viewport
        // widens. Let it sit lower for ultrawide views if that keeps the moon
        // in frame while leaving foreground beneath the horizon.
        let horizon_crop = (scaled_height - height) * 82 / 100;
        let moon_crop = scaled_height * 34 / 100;
        let lowest_horizon_crop = scaled_height * 82 / 100 - height * 95 / 100;
        let crop_y = horizon_crop.min(moon_crop.max(lowest_horizon_crop));
        Some((
            i32::try_from(i64::from(body.left) - (scaled_width - width) / 2).ok()?,
            i32::try_from(i64::from(body.top) - crop_y).ok()?,
            i32::try_from(scaled_width).ok()?,
            i32::try_from(scaled_height).ok()?,
        ))
    }
}

pub(super) fn release() {
    *WALLPAPER.lock().unwrap_or_else(|err| err.into_inner()) = None;
}

/// # Safety
/// The HDC must be valid and owned by the current UI thread.
pub(super) unsafe fn paint(hdc: HDC, body: RECT, dark: bool) -> bool {
    if body.left >= body.right || body.top >= body.bottom {
        return false;
    }
    if RectVisible(hdc, &body) == 0 {
        return true;
    }

    let mut cache = WALLPAPER.lock().unwrap_or_else(|err| err.into_inner());
    if cache.as_ref().is_none_or(|image| image.dark != dark) {
        // Free the old theme before allocating the new one.
        *cache = None;
        *cache = Wallpaper::decode(dark);
    }
    let Some(image) = cache.as_ref() else {
        return false;
    };
    let Some((left, top, width, height)) = image.cover(body) else {
        return false;
    };

    let saved = SaveDC(hdc);
    if saved == 0 {
        return false;
    }
    let clip = IntersectClipRect(hdc, body.left, body.top, body.right, body.bottom);
    let painted = match clip {
        ERROR => false,
        NULLREGION => true,
        _ => {
            SetStretchBltMode(hdc, HALFTONE);
            // The paint buffer may translate the DC to cover only the dirty
            // region. Anchor halftoning in viewport coordinates in either DC.
            let mut origin = POINT {
                x: body.left,
                y: body.top,
            };
            LPtoDP(hdc, &mut origin, 1);
            SetBrushOrgEx(hdc, origin.x, origin.y, null_mut());
            // Keep the sampling geometry identical for every invalidation.
            StretchDIBits(
                hdc,
                left,
                top,
                width,
                height,
                0,
                0,
                image.info.bmiHeader.biWidth,
                -image.info.bmiHeader.biHeight,
                image.pixels.as_ptr().cast(),
                &image.info,
                DIB_RGB_COLORS,
                SRCCOPY,
            ) > 0
        }
    };
    RestoreDC(hdc, saved);
    painted
}
