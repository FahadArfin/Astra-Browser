use std::mem::size_of;

use qrcode::{Color, QrCode};
use ui::{dialog::Template, theme::Theme};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Graphics::Gdi::{
        FillRect, GetStockObject, SetDCBrushColor, SetStretchBltMode, StretchDIBits, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DC_BRUSH, DIB_RGB_COLORS, SRCCOPY,
    },
    System::SystemServices::{SS_NOPREFIX, SS_OWNERDRAW},
    UI::{Controls::DRAWITEMSTRUCT, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
};

const BUTTON: u16 = 0x0080;
const EDIT: u16 = 0x0081;
const STATIC: u16 = 0x0082;
const CODE: u16 = 100;
const ADDRESS: u16 = 101;
const QUIET_ZONE: usize = 4;
const IMAGE_CONTEXT: i32 = (2 * size_of::<isize>()) as i32;

pub(super) fn show(owner: HWND, url: &str) -> Result<(), String> {
    if model::navigation::storable_url(url).is_none() {
        return Err("A QR code is unavailable for this page address.".into());
    }
    let code = QrCode::new(url.as_bytes())
        .map_err(|_| "This page address is too long for a QR code.".to_owned())?;
    let image = CodeImage::new(&code);
    let mut template = Template::new("Share page with QR code", 240, 270);
    template.add(
        STATIC,
        u16::MAX,
        SS_NOPREFIX,
        0,
        [8, 8, 224, 12],
        "Scan this code with your phone’s camera to open the page.",
    );
    template.add(STATIC, CODE, SS_OWNERDRAW, 0, [8, 24, 224, 192], "QR code");
    template.add(
        EDIT,
        ADDRESS,
        WS_TABSTOP | (ES_READONLY | ES_AUTOHSCROLL) as u32,
        WS_EX_CLIENTEDGE,
        [8, 222, 224, 16],
        url,
    );
    template.add(
        BUTTON,
        IDOK as u16,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        0,
        [178, 246, 54, 16],
        "Close",
    );
    // The modal dialog borrows the raster until its native controls are destroyed.
    let result = unsafe {
        template.show_custom(
            owner,
            Some(dialog_proc),
            &image as *const CodeImage as LPARAM,
        )
    };
    if result == -1 {
        return Err("Astra could not open the QR code dialog.".into());
    }
    Ok(())
}

struct CodeImage {
    side: i32,
    pixels: Vec<u32>,
}

impl CodeImage {
    fn new(code: &QrCode) -> Self {
        let width = code.width();
        let side = width + 2 * QUIET_ZONE;
        let mut pixels = vec![0x00ff_ffff; side * side];
        for y in 0..width {
            for x in 0..width {
                if code[(x, y)] == Color::Dark {
                    pixels[(y + QUIET_ZONE) * side + x + QUIET_ZONE] = 0;
                }
            }
        }
        Self {
            side: side as i32,
            pixels,
        }
    }

    unsafe fn draw(&self, dialog: HWND, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let rect = item.rcItem;
        let theme = Theme::for_window(dialog);
        let brush = GetStockObject(DC_BRUSH);
        let previous_color = SetDCBrushColor(dc, theme.surface);
        FillRect(dc, &rect, brush);
        SetDCBrushColor(dc, previous_color);

        // Whole pixels per module keep the edges sharp and the modules uniform.
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let scale = width.min(height) / self.side;
        if scale == 0 {
            return;
        }
        let drawn = self.side * scale;
        let bitmap = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.side,
                biHeight: -self.side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let previous_mode = SetStretchBltMode(dc, COLORONCOLOR);
        StretchDIBits(
            dc,
            rect.left + (width - drawn) / 2,
            rect.top + (height - drawn) / 2,
            drawn,
            drawn,
            0,
            0,
            self.side,
            self.side,
            self.pixels.as_ptr().cast(),
            &bitmap,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        if previous_mode != 0 {
            SetStretchBltMode(dc, previous_mode);
        }
    }
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dialog, IMAGE_CONTEXT, lp);
            ui::controls::install(dialog);
            SetFocus(GetDlgItem(dialog, IDOK));
            0
        }
        WM_DRAWITEM if wp == usize::from(CODE) && lp != 0 => {
            let image = GetWindowLongPtrW(dialog, IMAGE_CONTEXT) as *const CodeImage;
            if let Some(image) = image.as_ref() {
                image.draw(dialog, &*(lp as *const DRAWITEMSTRUCT));
            }
            1
        }
        WM_COMMAND if matches!((wp & 0xffff) as i32, IDOK | IDCANCEL) => {
            EndDialog(dialog, 0);
            1
        }
        WM_CLOSE => {
            EndDialog(dialog, 0);
            1
        }
        _ => 0,
    }
}
