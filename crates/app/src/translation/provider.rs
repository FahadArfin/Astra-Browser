use serde_json::Value;
use std::{
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    time::{Duration, Instant},
};
use url::{Position, Url};
use windows_sys::{
    core::w,
    Win32::{Foundation::GetLastError, Networking::WinHttp::*},
};

const ENDPOINT: &str = "https://api.mymemory.translated.net/get";
const TEXT_BYTE_LIMIT: usize = 500;
const RESPONSE_BYTE_LIMIT: usize = 64 * 1024;
const OUTPUT_CHAR_LIMIT: usize = 2_000;
const BAD_RESPONSE: &str = "MyMemory returned an invalid response. Try again later.";
const TIMED_OUT: &str = "MyMemory timed out. Try again.";
const TOO_LONG: &str = "Select up to 500 UTF-8 bytes to translate with MyMemory.";
const RATE_LIMIT: &str = "MyMemory reached its translation limit. Try again later.";

struct InternetHandle(NonNull<c_void>);

impl InternetHandle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        NonNull::new(raw).map(Self).ok_or_else(network_error)
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn set_option(&self, option: u32, value: u32) -> Result<(), &'static str> {
        let value_ptr = (&value as *const u32).cast();
        // SAFETY: The handle is live and the DWORD remains valid for the call.
        if unsafe { WinHttpSetOption(self.as_ptr(), option, value_ptr, size_of::<u32>() as u32) }
            == 0
        {
            return Err("Could not prepare a secure request to MyMemory.");
        }
        Ok(())
    }
}

impl Drop for InternetHandle {
    fn drop(&mut self) {
        // SAFETY: Each handle is owned once. Requests drop before connections and sessions.
        unsafe { WinHttpCloseHandle(self.as_ptr()) };
    }
}

pub(super) fn fetch(text: &str, from: &str, to: &str) -> Result<String, &'static str> {
    let url = request_url(text, from, to)?;
    let host = wide(url.host_str().ok_or(BAD_RESPONSE)?);
    let target = wide(&url[Position::BeforePath..Position::AfterQuery]);
    let content_types = [w!("application/json"), null()];
    let started = Instant::now();

    // SAFETY: String arguments are NUL-terminated and remain live for the call.
    let session = InternetHandle::new(unsafe {
        WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    // SAFETY: The session handle is live and synchronous.
    if unsafe { WinHttpSetTimeouts(session.as_ptr(), 3_000, 4_000, 4_000, 6_000) } == 0 {
        return Err(network_error());
    }
    session.set_option(WINHTTP_OPTION_CONNECT_RETRIES, 1)?;
    session.set_option(
        WINHTTP_OPTION_DISABLE_PROXY_AUTH_SCHEMES,
        WINHTTP_PROXY_DISABLE_SCHEME_BASIC
            | WINHTTP_PROXY_DISABLE_SCHEME_DIGEST
            | WINHTTP_PROXY_DISABLE_SCHEME_NTLM
            | WINHTTP_PROXY_DISABLE_SCHEME_KERBEROS
            | WINHTTP_PROXY_DISABLE_SCHEME_NEGOTIATE,
    )?;

    // SAFETY: The handle is live and the host is a NUL-terminated string.
    let connection = InternetHandle::new(unsafe {
        WinHttpConnect(
            session.as_ptr(),
            host.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    // SAFETY: The handle and request arguments remain live for the call. The URL is already escaped.
    let request = InternetHandle::new(unsafe {
        WinHttpOpenRequest(
            connection.as_ptr(),
            w!("GET"),
            target.as_ptr(),
            null(),
            null(),
            content_types.as_ptr(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_ESCAPE_DISABLE,
        )
    })?;
    request.set_option(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_AUTHENTICATION
            | WINHTTP_DISABLE_COOKIES
            | WINHTTP_DISABLE_REDIRECTS
            | WINHTTP_DISABLE_KEEP_ALIVE,
    )?;
    request.set_option(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;

    // SAFETY: WinHTTP operates synchronously on a live request with no headers or body supplied.
    if unsafe { WinHttpSendRequest(request.as_ptr(), null(), 0, null(), 0, 0, 0) } == 0
        || unsafe { WinHttpReceiveResponse(request.as_ptr(), null_mut()) } == 0
    {
        return Err(network_error());
    }

    check_status(http_status(&request)?)?;
    parse_response(&read_response(&request, started)?)
}

fn request_url(text: &str, from: &str, to: &str) -> Result<Url, &'static str> {
    if text.len() > TEXT_BYTE_LIMIT {
        return Err(TOO_LONG);
    }
    if text.trim().is_empty() {
        return Err("Select some text to translate.");
    }
    let valid_language =
        |code: &str| code.len() == 2 && code.bytes().all(|c| c.is_ascii_alphabetic());
    if !valid_language(from) || !valid_language(to) {
        return Err("Choose two languages supported by MyMemory.");
    }
    if from.eq_ignore_ascii_case(to) {
        return Err("Choose different source and target languages.");
    }
    let pair = format!("{}|{}", from.to_ascii_lowercase(), to.to_ascii_lowercase());
    let mut url = Url::parse(ENDPOINT).map_err(|_| BAD_RESPONSE)?;
    url.query_pairs_mut()
        .append_pair("q", text)
        .append_pair("langpair", &pair);
    Ok(url)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn network_error() -> &'static str {
    // SAFETY: Reads the last error on the thread that called WinHTTP.
    match unsafe { GetLastError() } {
        ERROR_WINHTTP_TIMEOUT => TIMED_OUT,
        ERROR_WINHTTP_SECURE_FAILURE => {
            "Could not verify MyMemory’s secure connection. Try again later."
        }
        _ => "Could not reach MyMemory. Check your connection and try again.",
    }
}

fn http_status(request: &InternetHandle) -> Result<u32, &'static str> {
    let mut status = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: The live request has received headers. The output buffer holds a DWORD.
    if unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut len,
            null_mut(),
        )
    } == 0
    {
        return Err(BAD_RESPONSE);
    }
    Ok(status)
}

fn check_status(status: u32) -> Result<(), &'static str> {
    match status {
        200 => Ok(()),
        300..=399 => Err("MyMemory redirected the request. Try again later."),
        400 | 422 => Err("MyMemory rejected the request. Check the text and languages."),
        403 => Err("MyMemory rejected the request. Check the languages or try again later."),
        407 => Err(
            "Your network proxy requires authentication. Try a connection that allows MyMemory.",
        ),
        408 | 504 => Err(TIMED_OUT),
        413 | 414 => Err(TOO_LONG),
        429 => Err(RATE_LIMIT),
        _ => Err("MyMemory could not translate this selection. Try again later."),
    }
}

fn read_response(request: &InternetHandle, started: Instant) -> Result<Vec<u8>, &'static str> {
    let mut body = Vec::new();
    let mut chunk = [0u8; 8_192];
    loop {
        if started.elapsed() > Duration::from_secs(15) {
            return Err(TIMED_OUT);
        }
        let limit = chunk.len().min(RESPONSE_BYTE_LIMIT + 1 - body.len());
        let mut read = 0;
        // SAFETY: The live synchronous request writes at most `limit` bytes into `chunk`.
        if unsafe {
            WinHttpReadData(
                request.as_ptr(),
                chunk.as_mut_ptr().cast(),
                limit as u32,
                &mut read,
            )
        } == 0
        {
            return Err(network_error());
        }
        if read == 0 {
            return Ok(body);
        }
        if body.len() + read as usize > RESPONSE_BYTE_LIMIT {
            return Err("MyMemory returned an oversized response. Try a shorter selection.");
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }
}

fn parse_response(body: &[u8]) -> Result<String, &'static str> {
    let data: Value = serde_json::from_slice(body).map_err(|_| BAD_RESPONSE)?;
    if data["quotaFinished"].as_bool() == Some(true) {
        return Err(RATE_LIMIT);
    }
    let status = &data["responseStatus"];
    let status = status
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| status.as_str()?.parse().ok())
        .ok_or(BAD_RESPONSE)?;
    check_status(status)?;
    let translation = data["responseData"]["translatedText"]
        .as_str()
        .ok_or(BAD_RESPONSE)?;
    let plain: String = translation
        .chars()
        .filter(|c| {
            !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                && (!c.is_control() || matches!(c, '\n' | '\t'))
        })
        .take(OUTPUT_CHAR_LIMIT)
        .collect();
    let plain = plain.trim();
    if plain.is_empty() {
        return Err("MyMemory returned an empty translation. Try a different selection.");
    }
    Ok(plain.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_only_text_and_language_pair_for_the_fixed_https_endpoint() {
        let text = "A + B & café #fragment?key=n/a";
        let url = request_url(text, "EN", "IT").unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("api.mymemory.translated.net"));
        assert_eq!(url.path(), "/get");
        assert_eq!(url.fragment(), None);
        assert_eq!(
            url.query(),
            Some("q=A+%2B+B+%26+caf%C3%A9+%23fragment%3Fkey%3Dn%2Fa&langpair=en%7Cit"),
        );
    }

    #[test]
    fn validates_utf8_byte_length_and_language_pair() {
        assert!(request_url(&"é".repeat(250), "en", "it").is_ok());
        assert_eq!(request_url(&"é".repeat(251), "en", "it"), Err(TOO_LONG));
        assert!(request_url("hello", "en-US", "it").is_err());
        assert!(request_url("hello", "én", "it").is_err());
        assert!(request_url("hello", "en", "eN").is_err());
        assert!(request_url(" \n", "en", "it").is_err());
    }

    #[test]
    fn rejects_service_errors_and_missing_translation() {
        assert_eq!(
            parse_response(
                br#"{"responseStatus":429,"responseData":{"translatedText":"quota warning"}}"#
            ),
            Err(RATE_LIMIT)
        );
        assert_eq!(
            parse_response(br#"{"responseStatus":"403","quotaFinished":true}"#),
            Err(RATE_LIMIT)
        );
        assert_eq!(
            parse_response(br#"{"responseStatus":200}"#),
            Err(BAD_RESPONSE)
        );
        assert_eq!(
            parse_response(b"<html>service issue</html>"),
            Err(BAD_RESPONSE)
        );
    }

    #[test]
    fn removes_display_controls_and_caps_output_at_unicode_boundaries() {
        let body = serde_json::json!({
            "responseStatus": "200",
            "responseData": { "translatedText": format!("Ciao\0\u{202e}\n{}", "🐈".repeat(OUTPUT_CHAR_LIMIT)) },
        });
        let result = parse_response(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert!(result.starts_with("Ciao\n🐈"));
        assert_eq!(result.chars().count(), OUTPUT_CHAR_LIMIT);
    }
}
