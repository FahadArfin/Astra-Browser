use super::{address, TITLE};
use crate::translation::wide;
use engine::DocumentStamp;
use std::{
    cell::RefCell,
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
use ui::dialog::Template;
use url::Url;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

const STATUS: i32 = 100;
const STATE: i32 = 2 * size_of::<isize>() as i32;
const TIMER: usize = 1;
const TIMEOUT: Duration = Duration::from_secs(8);
static CHECKING: AtomicBool = AtomicBool::new(false);

struct ResolverTicket;

impl Drop for ResolverTicket {
    fn drop(&mut self) {
        CHECKING.store(false, Ordering::Release);
    }
}

struct Review<'a> {
    host: &'a str,
    document: &'a DocumentStamp,
    pending: RefCell<Option<(Instant, Receiver<bool>)>>,
}

pub(super) fn review(owner: HWND, url: &Url, name: &str, document: &DocumentStamp) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let mut template = Template::with_point_size(TITLE, 350, 156, 10);
    template.add(
        0x82,
        201,
        0x80,
        0,
        [12, 10, 326, 26],
        &format!("Translate in new tab sends this address to Google Translate, which fetches the public page and translates it into {name}."),
    );
    template.add(
        0x81,
        202,
        WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        WS_EX_CLIENTEDGE,
        [12, 40, 326, 42],
        url.as_str(),
    );
    template.add(
        0x82,
        STATUS as u16,
        0x80,
        0,
        [12, 89, 326, 28],
        "Continue only if the page is public. Availability varies by website and region.",
    );
    template.add(
        0x80,
        IDOK as u16,
        WS_TABSTOP,
        0,
        [145, 125, 116, 19],
        "&Translate in new tab",
    );
    template.add(
        0x80,
        IDCANCEL as u16,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        0,
        [270, 125, 68, 19],
        "Cancel",
    );
    let review = Review {
        host,
        document,
        pending: RefCell::new(None),
    };
    unsafe {
        template.show_custom(owner, Some(proc), (&review as *const Review<'_>) as LPARAM)
            == IDOK as isize
    }
}

unsafe fn set_status(hwnd: HWND, message: &str) {
    SetDlgItemTextW(hwnd, STATUS, wide(message).as_ptr());
}

unsafe fn start_resolution(hwnd: HWND, review: &Review<'_>) {
    if !review.document.is_current() {
        EndDialog(hwnd, IDCANCEL as isize);
        return;
    }
    if CHECKING.swap(true, Ordering::AcqRel) {
        set_status(
            hwnd,
            "An address check is still running. Try again in a moment.",
        );
        return;
    }
    let ticket = ResolverTicket;
    if SetTimer(hwnd, TIMER, 120, None) == 0 {
        set_status(hwnd, "Could not start the address check.");
        return;
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let host = review.host.to_owned();
    if std::thread::Builder::new()
        .name("translate-address".into())
        .spawn(move || {
            let public = address::resolves_publicly(&host);
            drop(ticket);
            let _ = sender.send(public);
        })
        .is_err()
    {
        KillTimer(hwnd, TIMER);
        set_status(hwnd, "Could not start the address check.");
        return;
    }
    review.pending.replace(Some((Instant::now(), receiver)));
    EnableWindow(GetDlgItem(hwnd, IDOK), 0);
    set_status(hwnd, "Checking that the address resolves publicly…");
}

unsafe fn check_result(hwnd: HWND, review: &Review<'_>) {
    if !review.document.is_current() {
        EndDialog(hwnd, IDCANCEL as isize);
        return;
    }
    let mut pending = review.pending.borrow_mut();
    let Some((started, receiver)) = pending.as_ref() else {
        return;
    };
    let message = match receiver.try_recv() {
        Ok(true) => {
            EndDialog(hwnd, IDOK as isize);
            return;
        }
        Ok(false) => "Astra could not verify a public address for this page.",
        Err(TryRecvError::Empty) if started.elapsed() < TIMEOUT => return,
        Err(TryRecvError::Empty) => "The public address check timed out.",
        Err(TryRecvError::Disconnected) => "The public address check stopped unexpectedly.",
    };
    pending.take();
    KillTimer(hwnd, TIMER);
    EnableWindow(GetDlgItem(hwnd, IDOK), 1);
    set_status(hwnd, message);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, STATE, lp);
        ui::controls::install(hwnd);
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(GetDlgItem(hwnd, IDCANCEL));
        return 0;
    }
    let Some(review) = (GetWindowLongPtrW(hwnd, STATE) as *const Review<'_>).as_ref() else {
        return 0;
    };
    match msg {
        WM_COMMAND if wp as u16 as i32 == IDOK => {
            if review.pending.borrow().is_none() {
                start_resolution(hwnd, review);
            }
        }
        WM_COMMAND if wp as u16 as i32 == IDCANCEL => {
            EndDialog(hwnd, IDCANCEL as isize);
        }
        WM_TIMER if wp == TIMER => check_result(hwnd, review),
        WM_CLOSE => {
            EndDialog(hwnd, IDCANCEL as isize);
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, TIMER);
            SetWindowLongPtrW(hwnd, STATE, 0);
            return 0;
        }
        _ => return 0,
    }
    1
}
