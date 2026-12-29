use crate::site_search::Site;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{
        Networking::WinHttp::*,
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP},
    },
};

pub(crate) const READY: u32 = WM_APP + 94;
type Rows = Vec<(String, String)>;

fn eligible(text: &str) -> bool {
    let n = text.chars().count();
    (3..=120).contains(&n)
        && text.chars().any(char::is_alphabetic)
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '?'))
        && !text.split_whitespace().any(|part| {
            part.eq_ignore_ascii_case("localhost")
                || part.len() > 36
                || part.bytes().filter(u8::is_ascii_digit).count() >= 6
        })
}

fn parse(site: Site, query: &str, body: &[u8]) -> Rows {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return vec![];
    };
    let Some(items) = value.get(1).and_then(|v| v.as_array()) else {
        return vec![];
    };
    let mut rows = Rows::new();
    for text in items.iter().filter_map(|v| v.as_str()).map(str::trim) {
        if text.len() > 512 || text.eq_ignore_ascii_case(query) || text.contains(|c: char| {
            c.is_control()
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{2028}'|'\u{2029}')
        }) {
            continue;
        }
        if let Some(url) = site.query(text) {
            if !rows.iter().any(|r| r.1 == url) {
                rows.push((format!("Search {} · {text}", site.name()), url));
            }
        }
        if rows.len() == 7 {
            break;
        }
    }
    rows
}

// One replaceable request and one result. The UI never waits on network I/O.
#[derive(Default)]
struct Work {
    generation: u64,
    pending: Option<(Instant, Site, String)>,
    ready: Option<(Site, String, Rows)>,
    running: bool,
}

#[derive(Default)]
pub(super) struct Predictions(Arc<Mutex<Work>>);
impl Predictions {
    pub fn cancel(&self) {
        let mut w = self.0.lock().unwrap();
        w.generation = w.generation.wrapping_add(1);
        w.pending = None;
        w.ready = None;
    }
    pub fn take(&self) -> Option<(Site, String, Rows)> {
        self.0.lock().unwrap().ready.take()
    }
    pub fn request(&self, site: Site, text: &str) {
        if !eligible(text) {
            return;
        }
        let mut w = self.0.lock().unwrap();
        w.pending = Some((
            Instant::now() + Duration::from_millis(170),
            site,
            text.to_owned(),
        ));
        if w.running {
            return;
        }
        let shared = self.0.clone();
        let thread = unsafe { GetCurrentThreadId() };
        w.running = std::thread::Builder::new()
            .name("search-predictions".into())
            .spawn(move || loop {
                let (token, site, text) = {
                    let mut w = shared.lock().unwrap();
                    let Some((deadline, _, _)) = w.pending.as_ref() else {
                        w.running = false;
                        return;
                    };
                    let delay = deadline.saturating_duration_since(Instant::now());
                    if !delay.is_zero() {
                        drop(w);
                        std::thread::sleep(delay);
                        continue;
                    }
                    let (_, site, text) = w.pending.take().unwrap();
                    (w.generation, site, text)
                };
                let Some(bytes) = fetch(site, &text) else {
                    continue;
                };
                let rows = parse(site, &text, &bytes);
                let mut w = shared.lock().unwrap();
                if w.generation == token && !rows.is_empty() {
                    w.ready = Some((site, text, rows));
                    unsafe {
                        PostThreadMessageW(thread, READY, 0, 0);
                    }
                }
            })
            .is_ok();
    }
}
impl Drop for Predictions {
    fn drop(&mut self) {
        self.cancel();
    }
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

fn fetch(site: Site, query: &str) -> Option<Vec<u8>> {
    let mut path = url::form_urlencoded::Serializer::new(String::new());
    path.append_pair("client", "firefox");
    if site == Site::YouTube {
        path.append_pair("ds", "yt");
    }
    path.append_pair("q", query);
    let path: Vec<u16> = format!("/complete/search?{}", path.finish())
        .encode_utf16()
        .chain([0])
        .collect();
    let host = w!("suggestqueries.google.com");
    let started = Instant::now();
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.0, 900, 900, 900, 1200) == 0 {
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
        while started.elapsed().as_secs() < 3 {
            let mut n = 0;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), 8192, &mut n) == 0 {
                return None;
            }
            if n == 0 {
                return Some(body);
            }
            if body.len() + n as usize > 32 * 1024 {
                return None;
            }
            body.extend_from_slice(&buf[..n as usize]);
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prediction_guard() {
        for s in [
            "a",
            "12345678",
            "https://google.com",
            "test@gmail.com",
            "localhost",
            "C:\\foo",
            "a1234567",
            "example.org",
            "a/b",
            "foo:80",
        ] {
            assert!(!eligible(s));
        }
        assert!(eligible("how to learn"));
        assert!(eligible("日本語"));
    }
    #[test]
    fn prediction_rows_are_queries_only() {
        let rows = parse(
            Site::YouTube,
            "test",
            br#"["test",["test","test drive","test drive","https://example.org","a\nb",null]]"#,
        );
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r
            .1
            .starts_with("https://www.youtube.com/results?search_query=")));
    }
    #[test]
    #[ignore = "live suggestion service"]
    fn prediction_live() {
        for site in [Site::Google, Site::YouTube] {
            let q = "how to learn";
            let bytes = fetch(site, q).expect("provider");
            let rows = parse(site, q, &bytes);
            eprintln!("{site:?} {rows:?}");
            assert!(rows.len() >= 2);
        }
    }
}
