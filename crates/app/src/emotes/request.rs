//! One bounded anonymous WinHTTP request to a fixed provider endpoint.
use std::{
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use url::Url;
use windows_sys::{
    core::w,
    Win32::{Foundation::GetLastError, Networking::WinHttp::*},
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_ELAPSED: Duration = Duration::from_secs(15);
const JSON_LIMIT: (usize, usize) = (8192, 65_536);
// A 7TV channel can include hundreds of emotes with several image formats
// and sizes each. Keep the response size and depth limits for that catalog.
const LARGE_CATALOG_LIMIT: (usize, usize) = (24_576, 131_072);
const BAD_DATA: &str = "The provider returned an invalid emote list.";
const NOT_FOUND: &str = "The provider could not find this emote list.";
const TIMED_OUT: &str = "The emote list request timed out.";

struct InternetHandle(NonNull<c_void>);

impl InternetHandle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        NonNull::new(raw).map(Self).ok_or_else(network_error)
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn set(&self, option: u32, value: u32) -> Result<(), &'static str> {
        let value = (&value as *const u32).cast();
        if unsafe { WinHttpSetOption(self.raw(), option, value, size_of::<u32>() as u32) } == 0 {
            return Err("Could not configure the emote list request.");
        }
        Ok(())
    }
}

impl Drop for InternetHandle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

pub(super) fn get_json<T>(
    endpoint: &str,
    closed: &AtomicBool,
    decode: impl FnOnce(&[u8]) -> serde_json::Result<T>,
) -> Result<T, &'static str> {
    get_optional_json(endpoint, closed, decode)?.ok_or(NOT_FOUND)
}

pub(super) fn get_optional_json<T>(
    endpoint: &str,
    closed: &AtomicBool,
    decode: impl FnOnce(&[u8]) -> serde_json::Result<T>,
) -> Result<Option<T>, &'static str> {
    get_optional_bounded_json(endpoint, closed, JSON_LIMIT, decode)
}

pub(super) fn get_optional_large_catalog<T>(
    endpoint: &str,
    closed: &AtomicBool,
    decode: impl FnOnce(&[u8]) -> serde_json::Result<T>,
) -> Result<Option<T>, &'static str> {
    get_optional_bounded_json(endpoint, closed, LARGE_CATALOG_LIMIT, decode)
}

fn get_optional_bounded_json<T>(
    endpoint: &str,
    closed: &AtomicBool,
    limits: (usize, usize),
    decode: impl FnOnce(&[u8]) -> serde_json::Result<T>,
) -> Result<Option<T>, &'static str> {
    let Some(response) = get_body(endpoint, closed)? else {
        return Ok(None);
    };
    limit_json_structure(&response, limits)?;
    decode(&response).map(Some).map_err(|_| BAD_DATA)
}

fn get_body(endpoint: &str, closed: &AtomicBool) -> Result<Option<Vec<u8>>, &'static str> {
    let started = Instant::now();
    check_budget(started, closed)?;
    let url = Url::parse(endpoint).map_err(|_| BAD_DATA)?;
    let host = url.host_str().ok_or(BAD_DATA)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("The emote provider address is invalid.");
    }
    let host = super::wide(host);
    let path = super::wide(url.path());
    let accept_types = [w!("application/json"), null()];

    // WinHTTP has a separate session from WebView2 and never receives browser credentials.
    let session = InternetHandle::new(unsafe {
        WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    if unsafe { WinHttpSetTimeouts(session.raw(), 3_000, 4_000, 4_000, 5_000) } == 0 {
        return Err(network_error());
    }
    session.set(WINHTTP_OPTION_CONNECT_RETRIES, 1)?;
    session.set(
        WINHTTP_OPTION_DISABLE_PROXY_AUTH_SCHEMES,
        WINHTTP_PROXY_DISABLE_SCHEME_BASIC
            | WINHTTP_PROXY_DISABLE_SCHEME_DIGEST
            | WINHTTP_PROXY_DISABLE_SCHEME_NTLM
            | WINHTTP_PROXY_DISABLE_SCHEME_KERBEROS
            | WINHTTP_PROXY_DISABLE_SCHEME_NEGOTIATE,
    )?;
    let connection = InternetHandle::new(unsafe {
        WinHttpConnect(session.raw(), host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0)
    })?;
    let request = InternetHandle::new(unsafe {
        WinHttpOpenRequest(
            connection.raw(),
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            accept_types.as_ptr(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    request.set(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_AUTHENTICATION
            | WINHTTP_DISABLE_COOKIES
            | WINHTTP_DISABLE_REDIRECTS
            | WINHTTP_DISABLE_KEEP_ALIVE,
    )?;
    request.set(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    request.set(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16 * 1024)?;

    check_budget(started, closed)?;
    if unsafe { WinHttpSendRequest(request.raw(), null(), 0, null(), 0, 0, 0) } == 0 {
        return Err(network_error());
    }
    check_budget(started, closed)?;
    if unsafe { WinHttpReceiveResponse(request.raw(), null_mut()) } == 0 {
        return Err(network_error());
    }
    match status(&request)? {
        200 => {}
        404 => return Ok(None),
        407 => return Err("The network proxy requires authentication."),
        429 => return Err("The emote provider is rate limiting requests. Try again later."),
        300..=399 => return Err("The emote provider redirected the request."),
        _ => return Err("The emote provider could not load the list."),
    }

    let mut response = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        check_budget(started, closed)?;
        let limit = chunk.len().min(MAX_BYTES + 1 - response.len());
        let mut len = 0;
        if unsafe {
            WinHttpReadData(
                request.raw(),
                chunk.as_mut_ptr().cast(),
                limit as u32,
                &mut len,
            )
        } == 0
        {
            return Err(network_error());
        }
        if len == 0 {
            break;
        }
        if response.len() + len as usize > MAX_BYTES {
            return Err("The provider's emote list exceeded the size limit.");
        }
        response.extend_from_slice(&chunk[..len as usize]);
    }
    check_budget(started, closed)?;
    Ok(Some(response))
}

// Limit structural work before a provider decodes selected fields. The
// provider decoder still validates JSON syntax and the expected response shape.
fn limit_json_structure(
    bytes: &[u8],
    (max_containers, max_separators): (usize, usize),
) -> Result<(), &'static str> {
    let mut containers = 0;
    let mut separators = 0;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut iter = bytes.iter().copied();
    while let Some(byte) = iter.next() {
        match byte {
            b'\\' if quoted => {
                iter.next();
            }
            b'"' => quoted = !quoted,
            b'[' | b'{' if !quoted => {
                containers += 1;
                depth += 1;
            }
            b']' | b'}' if !quoted => depth = depth.saturating_sub(1),
            b',' if !quoted => separators += 1,
            _ => continue,
        }
        if containers > max_containers || separators > max_separators || depth > 128 {
            return Err("The provider's emote list exceeded the complexity limit.");
        }
    }
    Ok(())
}

fn status(request: &InternetHandle) -> Result<u32, &'static str> {
    let mut result = 0u32;
    let mut size = size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut result as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    } == 0
    {
        return Err(network_error());
    }
    Ok(result)
}

fn check_budget(started: Instant, closed: &AtomicBool) -> Result<(), &'static str> {
    if closed.load(Ordering::Acquire) {
        return Err("The emote picker was closed.");
    }
    if started.elapsed() >= MAX_ELAPSED {
        return Err(TIMED_OUT);
    }
    Ok(())
}

fn network_error() -> &'static str {
    match unsafe { GetLastError() } {
        ERROR_WINHTTP_TIMEOUT => TIMED_OUT,
        ERROR_WINHTTP_SECURE_FAILURE => "Could not verify the emote provider's secure connection.",
        _ => "Could not reach the emote provider. Check your connection and try again.",
    }
}
