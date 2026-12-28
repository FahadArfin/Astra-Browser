//! Receive icons from the current WebView. Never request a page-provided URI
//! from the host or retain a browser reference in an event/completion handler.

use crate::{Event, SendEvent};
use std::{cell::Cell, rc::Rc};
use webview2_com::{
    FaviconChangedEventHandler, GetFaviconCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2_15, COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
    },
};
use windows::{
    core::{Interface, Result},
    Win32::{
        Foundation::S_FALSE,
        System::Com::{IStream, STREAM_SEEK_SET},
    },
};

const MAX_BYTES: usize = 256 * 1024;
const MAX_SIDE: u32 = 512;

pub(super) struct Watcher {
    web: ICoreWebView2_15,
    subscription: Cell<Option<i64>>,
    id: u64,
    send: SendEvent,
    requests: Requests,
    has_icon: Cell<bool>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // View drops its watcher before closing the controller. Release the
        // callback even when another owner still holds a WebView reference.
        if let Some(token) = self.subscription.take() {
            let _ = unsafe { self.web.remove_FaviconChanged(token) };
        }
    }
}

pub(super) fn watch(core: &ICoreWebView2, id: u64, send: SendEvent) -> Result<Rc<Watcher>> {
    let watcher = Rc::new(Watcher {
        web: core.cast()?,
        subscription: Cell::new(None),
        id,
        send,
        requests: Requests::default(),
        has_icon: Cell::new(false),
    });
    let weak = Rc::downgrade(&watcher);
    let handler = FaviconChangedEventHandler::create(Box::new(move |_, _| {
        if let Some(watcher) = weak.upgrade() {
            watcher.refresh();
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { watcher.web.add_FaviconChanged(&handler, &mut token)? };
    watcher.subscription.set(Some(token));
    Ok(watcher)
}

/// A page can change icons faster than the runtime supplies them. Keep one
/// outstanding request and coalesce all intervening changes into the latest.
#[derive(Default)]
struct Requests {
    serial: Cell<u64>,
    wanted: Cell<Option<u64>>,
    pending: Cell<Option<u64>>,
}

impl Requests {
    fn request(&self) -> Option<u64> {
        let next = self.serial.get().wrapping_add(1);
        self.serial.set(next);
        self.wanted.set(Some(next));
        self.begin()
    }

    fn begin(&self) -> Option<u64> {
        if self.pending.get().is_some() {
            return None;
        }
        let number = self.wanted.get()?;
        self.pending.set(Some(number));
        Some(number)
    }

    fn finish(&self, number: u64) -> bool {
        if self.pending.get() != Some(number) {
            return false;
        }
        self.pending.set(None);
        self.wanted.get() == Some(number)
    }
}

impl Watcher {
    pub(super) fn clear(&self) {
        self.requests.wanted.set(None);
        self.has_icon.set(false);
        (self.send)(Event::Icon(self.id, Vec::new()));
    }

    pub(super) fn refresh_if_missing(self: &Rc<Self>) {
        // Successive pages can use the same icon URL without FaviconChanged.
        if self.requests.wanted.get().is_none() {
            self.refresh();
        }
    }

    pub(super) fn refresh_evicted(self: &Rc<Self>) {
        // Reuse the current document's icon only if WebView2 supplied one
        // before. Let an outstanding request deliver the newest icon.
        if self.has_icon.get() && self.requests.pending.get().is_none() {
            self.refresh();
        }
    }

    fn refresh(self: &Rc<Self>) {
        if let Some(number) = self.requests.request() {
            self.fetch(number);
        }
    }

    fn fetch(self: &Rc<Self>, number: u64) {
        let weak = Rc::downgrade(self);
        let handler = GetFaviconCompletedHandler::create(Box::new(move |result, stream| {
            if let Some(watcher) = weak.upgrade() {
                watcher.complete(number, result.ok().and(stream));
            }
            Ok(())
        }));
        let started = unsafe {
            self.web
                .GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &handler)
        };
        if started.is_err() {
            self.complete(number, None);
        }
    }

    fn complete(self: &Rc<Self>, number: u64, stream: Option<IStream>) {
        if self.requests.pending.get() != Some(number) {
            return;
        }
        // Keep the request pending during COM reads. A reentrant navigation
        // can invalidate this icon or request another while reading it.
        let png = if self.requests.wanted.get() == Some(number) {
            stream.as_ref().and_then(read_png)
        } else {
            None
        };
        drop(stream);
        if self.requests.finish(number) {
            self.has_icon.set(png.is_some());
            let png = png.unwrap_or_default();
            (self.send)(Event::Icon(self.id, png));
        } else if let Some(next) = self.requests.begin() {
            self.fetch(next);
        }
    }
}

fn read_png(stream: &IStream) -> Option<Vec<u8>> {
    // Some IStream providers are sequential. Read from the initial position
    // if rewind is unavailable, without trusting a stream-reported allocation.
    let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut read = 0;
        // SAFETY: chunk is writable for exactly the requested length. COM
        // fills read synchronously. A short final read may return S_FALSE.
        let hr = unsafe {
            stream.Read(
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                Some(&mut read),
            )
        };
        let count = read as usize;
        if hr.is_err() || count > chunk.len() || bytes.len() + count > MAX_BYTES {
            return None;
        }
        let check_header = bytes.len() < 24 && bytes.len() + count >= 24;
        bytes.extend_from_slice(&chunk[..count]);
        if check_header {
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR") {
                return None;
            }
            for &side in bytes[16..24].as_chunks::<4>().0 {
                if !(1..=MAX_SIDE).contains(&u32::from_be_bytes(side)) {
                    return None;
                }
            }
        }
        if count == 0 || hr == S_FALSE {
            break;
        }
    }
    if bytes.len() < 45 || !bytes.ends_with(b"\x00\x00\x00\x00IEND\xaeB\x60\x82") {
        return None;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::SHCreateMemStream;

    const ONE_PIXEL: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4,
        0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15, 0, 1, 5,
        1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn read(bytes: &[u8]) -> Option<Vec<u8>> {
        let stream = unsafe { SHCreateMemStream(Some(bytes)) }.unwrap();
        read_png(&stream)
    }

    #[test]
    fn bounded_png_from_memory_stream() {
        assert_eq!(read(ONE_PIXEL).as_deref(), Some(ONE_PIXEL));
        assert!(read(&[]).is_none());
        assert!(read(&ONE_PIXEL[..35]).is_none());
        let mut bytes = ONE_PIXEL.to_vec();
        bytes[16..20].copy_from_slice(&(MAX_SIDE + 1).to_be_bytes());
        assert!(read(&bytes).is_none());
        let mut oversized = ONE_PIXEL.to_vec();
        oversized.resize(MAX_BYTES, 0);
        oversized.extend_from_slice(&ONE_PIXEL[ONE_PIXEL.len() - 12..]);
        assert!(read(&oversized).is_none());
    }

    #[test]
    fn dynamic_changes_coalesce_and_new_documents_invalidate_pending_icons() {
        let requests = Requests::default();
        let old = requests.request().unwrap();
        assert!(requests.request().is_none());
        assert!(requests.request().is_none());
        assert!(!requests.finish(old));
        let latest = requests.begin().unwrap();
        assert_eq!(latest, 3);
        assert!(requests.finish(latest));
        let stale = requests.request().unwrap();
        requests.wanted.set(None);
        assert!(!requests.finish(stale));
        assert!(requests.begin().is_none());
    }
}
