//! Summarizes resource responses from the selected WebView2 while the inspector is open.
use super::wide;
use std::{
    cell::Cell,
    mem::size_of,
    ptr::null_mut,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_2},
    WebResourceResponseReceivedEventHandler,
};
use windows::core::Interface;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Controls::{
            TaskDialogIndirect, TASKDIALOGCONFIG, TDCBF_CLOSE_BUTTON, TDE_CONTENT,
            TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_POSITION_RELATIVE_TO_WINDOW,
            TDM_SET_ELEMENT_TEXT, TDN_TIMER,
        },
        WindowsAndMessaging::SendMessageW,
    },
};

const INTERVAL: Duration = Duration::from_secs(2);
const TITLE: &str = "Tab network activity";

#[derive(Clone, Copy, Default, PartialEq)]
struct ResponseCounts {
    total: u64,
    successful: u64,
    redirection: u64,
    client_error: u64,
    server_error: u64,
    other: u64,
}

impl ResponseCounts {
    fn record(&mut self, status: Option<i32>) {
        self.total = self.total.saturating_add(1);
        let outcome = match status {
            Some(200..=299) => &mut self.successful,
            Some(300..=399) => &mut self.redirection,
            Some(400..=499) => &mut self.client_error,
            Some(500..=599) => &mut self.server_error,
            _ => &mut self.other,
        };
        *outcome = outcome.saturating_add(1);
    }
}

struct Observation {
    view: ICoreWebView2_2,
    token: i64,
    counts: Rc<Cell<ResponseCounts>>,
}

impl Observation {
    fn start(view: &ICoreWebView2) -> windows::core::Result<Self> {
        let view = view.cast::<ICoreWebView2_2>()?;
        let counts = Rc::new(Cell::new(ResponseCounts::default()));
        let callback_counts = Rc::downgrade(&counts);
        let callback = WebResourceResponseReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(counts) = callback_counts.upgrade() {
                let status = args.and_then(|args| {
                    // Read only the numeric status and retain only aggregate counts.
                    let response = unsafe { args.Response() }.ok()?;
                    let mut code = 0;
                    unsafe { response.StatusCode(&mut code) }.ok()?;
                    Some(code)
                });
                let mut updated = counts.get();
                updated.record(status);
                counts.set(updated);
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { view.add_WebResourceResponseReceived(&callback, &mut token)? };
        Ok(Self {
            view,
            token,
            counts,
        })
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        let _ = unsafe { self.view.remove_WebResourceResponseReceived(self.token) };
    }
}

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    responses: u64,
}

impl Sample {
    fn rate_since(self, previous: Self) -> Option<f64> {
        let elapsed = self.at.checked_duration_since(previous.at)?;
        if elapsed < INTERVAL {
            return None;
        }
        Some(self.responses.checked_sub(previous.responses)? as f64 / elapsed.as_secs_f64())
    }
}

struct Meter<'a> {
    counts: &'a Cell<ResponseCounts>,
    previous: Cell<Sample>,
    displayed: Cell<Option<(ResponseCounts, f64)>>,
}

impl Meter<'_> {
    fn update(&self, at: Instant) -> Option<String> {
        let counts = self.counts.get();
        let sample = Sample {
            at,
            responses: counts.total,
        };
        let rate = sample.rate_since(self.previous.get())?;
        self.previous.set(sample);
        let rounded = (rate * 10.0).round() / 10.0;
        let displayed = (counts, rounded);
        let old = self.displayed.replace(Some(displayed));
        (old != Some(displayed)).then(|| content(counts, Some(rounded)))
    }
}

fn content(counts: ResponseCounts, rate: Option<f64>) -> String {
    let ResponseCounts {
        total,
        successful,
        redirection,
        client_error,
        server_error,
        other,
    } = counts;
    let latest = rate.map_or_else(
        || "Waiting for the first sample…".to_owned(),
        |rate| format!("{rate:.1} responses/s"),
    );
    format!(
        "Responses since opening: {total}\nLatest sample: {latest}\n\n\
         HTTP response status totals\n\
         2xx: {successful} · 3xx: {redirection} · 4xx: {client_error} · 5xx: {server_error}\n\
         Other or unavailable: {other}\n\n\
         Counts WebView2 resource response events for the selected tab. Responses may come from cache. Each observed response contributes one event regardless of its size."
    )
}

pub(super) fn show(owner: HWND, view: &ICoreWebView2) {
    let Ok(observation) = Observation::start(view) else {
        ui::dialog::info(
            owner,
            TITLE,
            "WebView2 response events are unavailable for this tab.",
        );
        return;
    };
    let counts = observation.counts.get();
    let meter = Meter {
        counts: &observation.counts,
        previous: Cell::new(Sample {
            at: Instant::now(),
            responses: counts.total,
        }),
        displayed: Cell::new(None),
    };
    let title = wide(TITLE);
    let initial = wide(&content(counts, None));
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION
            | TDF_CALLBACK_TIMER
            | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: title.as_ptr(),
        pszMainInstruction: title.as_ptr(),
        pszContent: initial.as_ptr(),
        pfCallback: Some(on_timer),
        lpCallbackData: (&raw const meter) as isize,
        ..Default::default()
    };
    // The modal call returns before the callback data and its observation are dropped.
    let status = unsafe { TaskDialogIndirect(&config, null_mut(), null_mut(), null_mut()) };
    drop(observation);
    if status < 0 {
        ui::dialog::info(
            owner,
            TITLE,
            "Astra could not open the tab network inspector.",
        );
    }
}

unsafe extern "system" fn on_timer(
    dialog: HWND,
    message: u32,
    _: usize,
    _: isize,
    data: isize,
) -> i32 {
    if message == TDN_TIMER as u32 {
        let meter = unsafe { &*(data as *const Meter<'_>) };
        if let Some(text) = meter.update(Instant::now()) {
            let text = wide(&text);
            unsafe {
                SendMessageW(
                    dialog,
                    TDM_SET_ELEMENT_TEXT as u32,
                    TDE_CONTENT as usize,
                    text.as_ptr() as isize,
                );
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_reports_waiting_activity_and_idle_at_the_observed_interval() {
        let at = Instant::now();
        let counts = Cell::new(ResponseCounts::default());
        let meter = Meter {
            counts: &counts,
            previous: Cell::new(Sample { at, responses: 0 }),
            displayed: Cell::new(None),
        };
        assert!(content(counts.get(), None).contains("Waiting for the first sample"));
        let mut observed = counts.get();
        for status in [200, 204, 299, 300, 399, 400, 500, 599, 600] {
            observed.record(Some(status));
        }
        counts.set(observed);
        assert_eq!(meter.update(at + Duration::from_secs(1)), None);
        let activity = meter.update(at + Duration::from_secs(3)).unwrap();
        assert!(activity.contains("Responses since opening: 9"));
        assert!(activity.contains("Latest sample: 3.0 responses/s"));
        assert!(activity.contains("2xx: 3 · 3xx: 2 · 4xx: 1 · 5xx: 2\nOther or unavailable: 1"));
        let idle = meter.update(at + Duration::from_secs(5)).unwrap();
        assert!(idle.contains("Responses since opening: 9"));
        assert!(idle.contains("Latest sample: 0.0 responses/s"));
        assert!(idle.contains("2xx: 3 · 3xx: 2 · 4xx: 1 · 5xx: 2\nOther or unavailable: 1"));
        assert_eq!(meter.update(at + Duration::from_secs(7)), None);
    }

    #[test]
    fn counts_responses_without_a_classified_status() {
        let mut counts = ResponseCounts::default();
        for status in [None, Some(0), Some(103), Some(199), Some(600)] {
            counts.record(status);
        }
        assert_eq!(counts.total, 5);
        assert_eq!(counts.other, 5);
        assert_eq!(counts.successful, 0);
        assert_eq!(counts.redirection, 0);
        assert_eq!(counts.client_error, 0);
        assert_eq!(counts.server_error, 0);
    }
}
