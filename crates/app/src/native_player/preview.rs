use image::{GenericImageView, ImageReader, Limits};
use std::{
    ffi::c_void,
    io::{Cursor, Write},
    ptr::{null, null_mut},
    sync::mpsc,
    time::Instant,
};
use windows_sys::{core::w, Win32::Networking::WinHttp::*};

pub(super) struct Sheet {
    pub url: String,
    pub cols: u32,
    pub rows: u32,
    pub fps: f64,
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
impl Handle {
    fn new(p: *mut c_void) -> Option<Self> {
        (!p.is_null()).then_some(Self(p))
    }
    fn option(&self, key: u32, value: u32) -> Option<()> {
        (unsafe { WinHttpSetOption(self.0, key, (&value as *const u32).cast(), 4) } != 0)
            .then_some(())
    }
}

// No credentials, cookies, redirects or arbitrary destinations. Each image has
// both a wire limit and a separate decoded pixel budget.
fn fetch(raw: &str) -> Option<Vec<u8>> {
    let url = url::Url::parse(raw).ok()?;
    let host = match url.host_str()? {
        "i.ytimg.com" => w!("i.ytimg.com"),
        "static-cdn.jtvnw.net" => w!("static-cdn.jtvnw.net"),
        _ => return None,
    };
    let path: Vec<u16> = url[url::Position::BeforePath..]
        .encode_utf16()
        .chain([0])
        .collect();
    let started = Instant::now();
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.0, 2000, 2000, 2000, 2500) == 0 {
            return None;
        }
        let conn = Handle::new(WinHttpConnect(session.0, host, 443, 0))?;
        let req = Handle::new(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        req.option(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS,
        )?;
        req.option(
            WINHTTP_OPTION_AUTOLOGON_POLICY,
            WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
        )?;
        if WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(req.0, null_mut()) == 0
        {
            return None;
        }
        let mut code = 0u32;
        let mut size = 4;
        if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut code as *mut u32).cast(),
            &mut size,
            null_mut(),
        ) == 0
            || code != 200
        {
            return None;
        }
        let mut body = Vec::new();
        let mut buf = [0u8; 8192];
        while started.elapsed().as_secs() < 6 {
            let mut n = 0;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), 8192, &mut n) == 0 {
                return None;
            }
            if n == 0 {
                return Some(body);
            }
            if body.len() + n as usize > 1024 * 1024 {
                return None;
            }
            body.extend_from_slice(&buf[..n as usize]);
        }
    }
    None
}

fn decode(bytes: Vec<u8>) -> Option<image::DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Jpeg | image::ImageFormat::WebP)
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(1600);
    limits.max_image_height = Some(1000);
    limits.max_alloc = Some(8 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

pub(super) struct Tile {
    pub path: std::path::PathBuf,
    pub key: u32,
}
impl Drop for Tile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
fn tile(sheet: &Sheet, img: &image::DynamicImage, key: u32) -> Option<Tile> {
    let (w, h) = img.dimensions();
    let (tw, th) = (w / sheet.cols, h / sheet.rows);
    if tw == 0 || th == 0 {
        return None;
    }
    let col = key % sheet.cols;
    let row = (key / sheet.cols) % sheet.rows;
    let frame = img.crop_imm(col * tw, row * th, tw, th);
    let mut rgba = frame
        .resize_exact(288, 162, image::imageops::FilterType::Triangle)
        .into_rgba8();
    for (x, y, p) in rgba.enumerate_pixels_mut() {
        let dx = 10_u32.saturating_sub(x.min(287 - x));
        let dy = 10_u32.saturating_sub(y.min(161 - y));
        let distance = dx * dx + dy * dy;
        if distance > 100 {
            p.0 = [0; 4];
        } else if distance > 64 {
            p.0 = [25, 22, 20, 255];
        } else {
            p.0.swap(0, 2);
        }
    }
    let path = std::env::temp_dir().join(format!(
        "astra-preview-{:032x}.bgra",
        super::mpv::random_id().ok()?
    ));
    let mut file = std::fs::File::create_new(&path).ok()?;
    let output = Tile { path, key };
    file.write_all(&rgba).ok()?;
    Some(output)
}

pub(super) struct Worker {
    pub request: mpsc::Sender<u32>,
    pub ready: mpsc::Receiver<Tile>,
    pub displayed: Option<Tile>,
}
impl Worker {
    pub fn new(sheets: Vec<Sheet>) -> Option<Self> {
        sheets.first()?;
        let (request, rx) = mpsc::channel::<u32>();
        let (tx, ready) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("astra-preview".into())
            .spawn(move || {
                let mut cache: Option<(usize, image::DynamicImage, Instant)> = None;
                while let Ok(mut key) = rx.recv() {
                    for latest in rx.try_iter() {
                        key = latest;
                    }
                    let index = (key / (sheets[0].cols * sheets[0].rows)) as usize;
                    let Some(sheet) = sheets.get(index) else {
                        continue;
                    };
                    let fresh = cache.as_ref().is_some_and(|(i, _, time)| {
                        *i == index && (sheet.fps > 0. || time.elapsed().as_secs() < 30)
                    });
                    if !fresh {
                        cache = None;
                        let Some(img) = fetch(&sheet.url).and_then(decode) else {
                            continue;
                        };
                        cache = Some((index, img, Instant::now()));
                    }
                    if let Some((_, img, _)) = &cache {
                        if let Some(output) = tile(sheet, img, key) {
                            if tx.send(output).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            request,
            ready,
            displayed: None,
        })
    }
}
