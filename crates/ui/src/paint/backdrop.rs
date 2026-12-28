//! The compositor expects premultiplied alpha in a frame extended by DWM.
//! GDI text and fills do not reliably write the high byte. Resolve that byte
//! in the caption only so changing the backdrop cannot wash out the controls.

use super::*;

const MAX_TILE_PIXELS: i32 = 32 * 1024;
const MATERIAL_ALPHA: u32 = 224;

fn matte(rgb: u32) -> u32 {
    let channel = |shift: u32| (((rgb >> shift & 255) * MATERIAL_ALPHA + 127) / 255) << shift;
    MATERIAL_ALPHA << 24 | channel(0) | channel(8) | channel(16)
}

fn resolve(pixels: &mut [u32], tray: u32) {
    let base = matte(tray);
    for pixel in pixels {
        let rgb = *pixel & 0x00ff_ffff;
        *pixel = if rgb == tray { base } else { 0xff00_0000 | rgb };
    }
}

/// Paint a small top-down 32-bit scratch tile. No page pixels are read back.
/// GDI resources are released before returning to the normal toolbar pass.
pub(super) unsafe fn present(
    target: HDC,
    rect: RECT,
    resources: &PaintResources,
    tray: u32,
    draw: impl Fn(HDC, RECT) -> bool,
) -> bool {
    let height = rect.bottom - rect.top;
    if height <= 0 || height > MAX_TILE_PIXELS || rect.right <= rect.left {
        return false;
    }
    let width = (MAX_TILE_PIXELS / height).min(rect.right - rect.left);
    let dc = *resources
        .buffer_dc
        .get_or_init(|| CreateCompatibleDC(target));
    if dc.is_null() {
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = null_mut();
    let bitmap = CreateDIBSection(target, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() {
        return false;
    }
    if bits.is_null() {
        DeleteObject(bitmap);
        return false;
    }
    let old = SelectObject(dc, bitmap);
    if old.is_null() {
        DeleteObject(bitmap);
        return false;
    }
    let mut complete = true;
    let mut tile = rect;
    let count = (width * height) as usize;
    // The final tile can be narrower than the allocation. Initialize the
    // unused tail too, before forming a Rust slice over the full stride.
    bits.cast::<u32>().write_bytes(0, count);
    while tile.left < rect.right {
        tile.right = tile.left.saturating_add(width).min(rect.right);
        if RectVisible(target, &tile) != 0 {
            if SetViewportOrgEx(dc, -tile.left, -tile.top, null_mut()) == 0
                || !draw(dc, tile)
                || GdiFlush() == 0
            {
                complete = false;
                break;
            }
            // SAFETY: DIB_RGB_COLORS + BI_RGB at 32 bpp has one aligned
            // u32 per pixel, no padding. GDI finished writing before access.
            resolve(
                std::slice::from_raw_parts_mut(bits.cast::<u32>(), count),
                tray,
            );
            if BitBlt(
                target,
                tile.left,
                tile.top,
                tile.right - tile.left,
                height,
                dc,
                tile.left,
                tile.top,
                SRCCOPY,
            ) == 0
            {
                complete = false;
                break;
            }
        }
        tile.left = tile.right;
    }
    SelectObject(dc, old);
    DeleteObject(bitmap);
    complete
}

#[test]
fn backdrop_is_continuous_and_controls_remain_opaque() {
    for tray in [0x161922, 0xe8ecf4] {
        let mut row = [tray, 0, 0xf2f4fb, 0x12395bd9, tray | 0xff000000];
        resolve(&mut row, tray);
        assert_eq!(row[0], row[4]);
        assert_eq!(row[0] >> 24, MATERIAL_ALPHA);
        for shift in [0, 8, 16] {
            assert!(((row[0] >> shift) & 0xff) <= MATERIAL_ALPHA);
        }
        assert_eq!(&row[1..4], &[0xff000000, 0xfff2f4fb, 0xff395bd9]);
    }
}
