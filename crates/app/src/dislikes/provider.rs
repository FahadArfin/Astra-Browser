use super::{Counts, EstimateOutcome, Failure, Reply, VideoId, START_FAILED};
use serde::Deserialize;
use std::{
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut, NonNull},
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{GetLastError, FILETIME, SYSTEMTIME},
        Networking::WinHttp::*,
        System::{SystemInformation::GetSystemTimeAsFileTime, Time::SystemTimeToFileTime},
    },
};

const SMALL_BODY: usize = 512;
const MAX_BODY: usize = 8 * 1024;
const REQUEST_BUDGET: Duration = Duration::from_secs(15);
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(60);
const SERVICE_BACKOFF: Duration = Duration::from_secs(15);
const BAD_RESPONSE: &str = "Return YouTube Dislike sent an invalid response.";
const TIMED_OUT: &str = "The dislike lookup timed out. Try again later.";

struct Handle(NonNull<c_void>);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        NonNull::new(raw).map(Self).ok_or_else(network_error)
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn set_option(&self, option: u32, value: u32) -> Result<(), &'static str> {
        let value_ptr = (&value as *const u32).cast();
        if unsafe { WinHttpSetOption(self.raw(), option, value_ptr, size_of::<u32>() as u32) } == 0
        {
            return Err(START_FAILED);
        }
        Ok(())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

fn network_error() -> &'static str {
    match unsafe { GetLastError() } {
        ERROR_WINHTTP_TIMEOUT => TIMED_OUT,
        ERROR_WINHTTP_SECURE_FAILURE => {
            "Could not verify the secure connection to Return YouTube Dislike."
        }
        _ => "Could not reach Return YouTube Dislike. Check your connection and try again.",
    }
}

pub(super) fn fetch(video: VideoId) -> Reply {
    let video = video.as_str();
    let started = Instant::now();
    let target: Vec<u16> = format!("/votes?videoId={video}")
        .encode_utf16()
        .chain([0])
        .collect();
    let types = [w!("application/json"), null()];
    let session = Handle::new(unsafe {
        WinHttpOpen(
            w!("Astra"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    if unsafe { WinHttpSetTimeouts(session.raw(), 3_000, 4_000, 4_000, 5_000) } == 0 {
        return Err(network_error().into());
    }
    session.set_option(WINHTTP_OPTION_CONNECT_RETRIES, 1)?;
    session.set_option(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16 * 1024)?;
    session.set_option(
        WINHTTP_OPTION_DISABLE_PROXY_AUTH_SCHEMES,
        WINHTTP_PROXY_DISABLE_SCHEME_BASIC
            | WINHTTP_PROXY_DISABLE_SCHEME_DIGEST
            | WINHTTP_PROXY_DISABLE_SCHEME_NTLM
            | WINHTTP_PROXY_DISABLE_SCHEME_KERBEROS
            | WINHTTP_PROXY_DISABLE_SCHEME_NEGOTIATE,
    )?;
    let connection = Handle::new(unsafe {
        WinHttpConnect(
            session.raw(),
            w!("returnyoutubedislikeapi.com"),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    let request = Handle::new(unsafe {
        WinHttpOpenRequest(
            connection.raw(),
            w!("GET"),
            target.as_ptr(),
            null(),
            null(),
            types.as_ptr(),
            WINHTTP_FLAG_SECURE,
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
    if started.elapsed() >= REQUEST_BUDGET {
        return Err(TIMED_OUT.into());
    }
    if unsafe { WinHttpSendRequest(request.raw(), null(), 0, null(), 0, 0, 0) } == 0 {
        return Err(network_error().into());
    }
    if started.elapsed() >= REQUEST_BUDGET {
        return Err(TIMED_OUT.into());
    }
    if unsafe { WinHttpReceiveResponse(request.raw(), null_mut()) } == 0 {
        return Err(network_error().into());
    }
    if started.elapsed() >= REQUEST_BUDGET {
        return Err(TIMED_OUT.into());
    }
    match status_code(&request)? {
        200 => read_estimate(&request, video, started),
        204 | 404 | 410 => Ok(EstimateOutcome::NoEstimate),
        407 => {
            Err("The network proxy requires authentication to reach Return YouTube Dislike.".into())
        }
        429 => Err(Failure::RetryAfter(
            retry_delay(&request)
                .unwrap_or_default()
                .max(RATE_LIMIT_BACKOFF),
        )),
        503 => Err(Failure::RetryAfter(
            retry_delay(&request).unwrap_or(SERVICE_BACKOFF),
        )),
        500..=599 => Err(Failure::RetryAfter(SERVICE_BACKOFF)),
        _ => Err("Return YouTube Dislike could not complete the lookup. Try again later.".into()),
    }
}

fn status_code(request: &Handle) -> Result<u32, &'static str> {
    let mut code = 0u32;
    let mut size = size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut code as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    } == 0
    {
        return Err(BAD_RESPONSE);
    }
    Ok(code)
}

fn retry_delay(request: &Handle) -> Option<Duration> {
    let mut seconds = 0u32;
    let mut size = size_of::<u32>() as u32;
    let supplied = unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_RETRY_AFTER | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut seconds as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    } != 0;
    if supplied && seconds > 0 {
        return Some(Duration::from_secs(u64::from(seconds)));
    }

    let mut date = SYSTEMTIME::default();
    let mut size = size_of::<SYSTEMTIME>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_RETRY_AFTER | WINHTTP_QUERY_FLAG_SYSTEMTIME,
            null(),
            (&mut date as *mut SYSTEMTIME).cast(),
            &mut size,
            null_mut(),
        )
    } == 0
    {
        return None;
    }

    let mut deadline = FILETIME::default();
    if unsafe { SystemTimeToFileTime(&date, &mut deadline) } == 0 {
        return None;
    }
    let mut now = FILETIME::default();
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    filetime_delay(deadline, now)
}

fn filetime_delay(deadline: FILETIME, now: FILETIME) -> Option<Duration> {
    const TICKS_PER_SECOND: u64 = 10_000_000;
    let ticks =
        |date: FILETIME| (u64::from(date.dwHighDateTime) << 32) | u64::from(date.dwLowDateTime);
    let remaining = ticks(deadline).checked_sub(ticks(now))?;
    let delay = Duration::new(
        remaining / TICKS_PER_SECOND,
        ((remaining % TICKS_PER_SECOND) * 100) as u32,
    );
    (!delay.is_zero()).then_some(delay)
}

#[derive(Deserialize)]
struct Estimate<'a> {
    id: &'a str,
    dislikes: Option<u64>,
    likes: Option<u64>,
    deleted: bool,
}

fn read_estimate(request: &Handle, video: &str, started: Instant) -> Reply {
    let mut small = [0; SMALL_BODY + 1];
    let length = read_body(request, &mut small, 0, started)?;
    if length <= SMALL_BODY {
        return parse_estimate(&small[..length], video);
    }

    // The extra byte distinguishes a body at the limit from a truncated one.
    let mut body = vec![0; MAX_BODY + 1];
    body[..length].copy_from_slice(&small);
    let length = read_body(request, &mut body, length, started)?;
    if length > MAX_BODY {
        return Err(BAD_RESPONSE.into());
    }
    parse_estimate(&body[..length], video)
}

fn read_body(
    request: &Handle,
    body: &mut [u8],
    mut length: usize,
    started: Instant,
) -> Result<usize, &'static str> {
    while length < body.len() {
        if started.elapsed() >= REQUEST_BUDGET {
            return Err(TIMED_OUT);
        }
        let mut read = 0;
        if unsafe {
            WinHttpReadData(
                request.raw(),
                body[length..].as_mut_ptr().cast(),
                (body.len() - length) as u32,
                &mut read,
            )
        } == 0
        {
            return Err(network_error());
        }
        if started.elapsed() >= REQUEST_BUDGET {
            return Err(TIMED_OUT);
        }
        if read == 0 {
            break;
        }
        length += read as usize;
    }
    Ok(length)
}

fn parse_estimate(body: &[u8], video: &str) -> Reply {
    let estimate: Estimate<'_> = serde_json::from_slice(body).map_err(|_| BAD_RESPONSE)?;
    if estimate.id != video {
        return Err(BAD_RESPONSE.into());
    }
    if estimate.deleted {
        return Ok(EstimateOutcome::NoEstimate);
    }
    Ok(EstimateOutcome::Available(Counts {
        dislikes: estimate.dislikes.ok_or(BAD_RESPONSE)?,
        likes: estimate.likes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_dates_use_positive_intervals_across_filetime_words() {
        let deadline = FILETIME {
            dwHighDateTime: 9,
            dwLowDateTime: 4_999_999,
        };
        let now = FILETIME {
            dwHighDateTime: 8,
            dwLowDateTime: u32::MAX,
        };
        assert_eq!(
            filetime_delay(deadline, now),
            Some(Duration::from_millis(500))
        );
        assert_eq!(filetime_delay(deadline, deadline), None);
        assert_eq!(filetime_delay(now, deadline), None);
    }

    #[test]
    fn estimates_reject_mismatched_ids_and_handle_deleted_records() {
        let body = br#"{"id":"8aGhZQkoFbQ","deleted":true}"#;
        assert!(matches!(
            parse_estimate(body, "8aGhZQkoFbQ"),
            Ok(EstimateOutcome::NoEstimate)
        ));
        assert!(parse_estimate(body, "dQw4w9WgXcQ").is_err());
        let incomplete = br#"{"id":"8aGhZQkoFbQ","deleted":false}"#;
        assert!(parse_estimate(incomplete, "8aGhZQkoFbQ").is_err());
    }
}
