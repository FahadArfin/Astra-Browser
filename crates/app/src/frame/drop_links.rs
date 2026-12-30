//! Route native payloads dropped on the tab strip or bookmark controls.
mod image_url;

use super::{host, in_tab_strip, queue, wide, Action, Host, Msg};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use url::Url;
use windows::{
    core::{implement, Ref},
    Win32::{
        Foundation::{HWND as OleHwnd, POINTL, S_OK},
        System::{
            Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
            Ole::{
                IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
                DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
        },
    },
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HGLOBAL, HWND, POINT},
        Globalization::{MultiByteToWideChar, CP_ACP, MB_ERR_INVALID_CHARS},
        Graphics::Gdi::ScreenToClient,
        System::{
            DataExchange::RegisterClipboardFormatW,
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_HDROP, CF_UNICODETEXT},
        },
        UI::WindowsAndMessaging::{
            MessageBoxW, PostMessageW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, WM_APP,
        },
    },
};

pub(super) const CONFIRM: u32 = WM_APP + 73;
const MAX_UNITS: usize = 4096;

thread_local! {
    static PENDING: RefCell<Option<(HWND, PendingDrop)>> = const { RefCell::new(None) };
    static CONFIRMING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    TabStrip,
    Bookmark,
}

#[derive(Debug, PartialEq, Eq)]
enum PendingDrop {
    Link(Destination, Url),
    Search(String),
}

#[derive(Clone, Copy, Default)]
struct OfferedFormats {
    link_or_text: Option<u16>,
    html: bool,
}

impl OfferedFormats {
    fn supports(self, destination: Destination) -> bool {
        self.link_or_text.is_some() || (self.html && destination == Destination::TabStrip)
    }
}

pub(super) struct Registration {
    hwnd: HWND,
    #[cfg(test)]
    target: IDropTarget,
}

impl Registration {
    pub(super) unsafe fn new(hwnd: HWND) -> Option<Self> {
        let target: IDropTarget = LinkTarget {
            hwnd,
            format: RegisterClipboardFormatW(w!("UniformResourceLocatorW")) as u16,
            ansi_format: RegisterClipboardFormatW(w!("UniformResourceLocator")) as u16,
            html_format: RegisterClipboardFormatW(w!("HTML Format")) as u16,
            offered: Cell::new(OfferedFormats::default()),
        }
        .into();
        RegisterDragDrop(OleHwnd(hwnd), &target).ok()?;
        Some(Self {
            hwnd,
            #[cfg(test)]
            target,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        discard(self.hwnd);
        unsafe {
            let _ = RevokeDragDrop(OleHwnd(self.hwnd));
        }
    }
}

fn take(hwnd: HWND) -> Option<PendingDrop> {
    PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending.as_ref().is_some_and(|(target, _)| *target == hwnd) {
            return pending.take().map(|(_, payload)| payload);
        }
        None
    })
}

fn discard(hwnd: HWND) {
    let _ = take(hwnd);
}

pub(super) unsafe fn confirm(hwnd: HWND, state: &Rc<Host>, wid: u64) {
    let same_frame = || host(hwnd).is_some_and(|current| Rc::ptr_eq(&current, state));
    let url = match take(hwnd) {
        Some(PendingDrop::Link(Destination::TabStrip, url)) => url,
        Some(PendingDrop::Link(Destination::Bookmark, url)) => {
            if !state.private && same_frame() {
                queue(Msg::BookmarkDroppedLink(wid, url.into()));
            }
            return;
        }
        Some(PendingDrop::Search(text)) => {
            if same_frame() {
                queue(Msg::SearchDroppedText(wid, text));
            }
            return;
        }
        None => return,
    };
    CONFIRMING.with(|active| active.set(true));
    let origin = url.origin().ascii_serialization();
    let prompt = wide(&format!("Open this dropped link in a new tab?\n\n{origin}"));
    let accepted = MessageBoxW(
        hwnd,
        prompt.as_ptr(),
        w!("Open dropped link"),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    ) == IDYES;
    CONFIRMING.with(|active| active.set(false));
    if accepted && same_frame() {
        queue(Msg::DroppedLink(wid, url.to_string()));
    }
}

#[implement(IDropTarget)]
struct LinkTarget {
    hwnd: HWND,
    format: u16,
    ansi_format: u16,
    html_format: u16,
    offered: Cell<OfferedFormats>,
}

impl LinkTarget {
    fn format(&self, format: u16) -> FORMATETC {
        FORMATETC {
            cfFormat: format,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        }
    }

    unsafe fn offered_formats(&self, data: &IDataObject) -> OfferedFormats {
        if data.QueryGetData(&self.format(CF_HDROP)) == S_OK {
            return OfferedFormats::default();
        }
        let link_or_text = [self.format, self.ansi_format, CF_UNICODETEXT]
            .into_iter()
            .find(|&format| format != 0 && data.QueryGetData(&self.format(format)) == S_OK);
        let html =
            self.html_format != 0 && data.QueryGetData(&self.format(self.html_format)) == S_OK;
        OfferedFormats { link_or_text, html }
    }

    unsafe fn read_data(
        &self,
        data: &IDataObject,
        format: u16,
        read: impl FnOnce(HGLOBAL) -> Option<String>,
    ) -> Option<String> {
        let mut medium = data.GetData(&self.format(format)).ok()?;
        let result = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            read(medium.u.hGlobal.0)
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        result
    }

    unsafe fn data_payload(
        &self,
        data: &IDataObject,
        destination: Destination,
    ) -> Option<PendingDrop> {
        let offered = self.offered_formats(data);
        let image_src = (destination == Destination::TabStrip && offered.html)
            .then(|| {
                self.read_data(data, self.html_format, |handle| {
                    image_url::read_image_src(handle)
                })
            })
            .flatten();
        if let Some(src) = image_src {
            return https_url(&src)
                .filter(|url| url.host().is_some_and(model::navigation::is_public_host))
                .map(|url| PendingDrop::Link(destination, url));
        }

        let format = offered.link_or_text?;
        let text = self.read_data(data, format, |handle| {
            read_text(handle, format == self.ansi_format)
        })?;
        if let Some(url) = https_url(&text) {
            if destination == Destination::Bookmark
                && model::navigation::storable_url(url.as_str()).is_none()
            {
                return None;
            }
            return Some(PendingDrop::Link(destination, url));
        }

        if destination == Destination::TabStrip && format == CF_UNICODETEXT {
            return search_text(&text).map(|text| PendingDrop::Search(text.to_owned()));
        }
        None
    }

    unsafe fn effect(
        &self,
        point: &POINTL,
        allowed: DROPEFFECT,
    ) -> Option<(Destination, DROPEFFECT)> {
        let mut p = POINT {
            x: point.x,
            y: point.y,
        };
        if CONFIRMING.with(Cell::get)
            || PENDING.with(|pending| pending.borrow().is_some())
            || ScreenToClient(self.hwnd, &mut p) == 0
        {
            return None;
        }
        let target = host(self.hwnd)?;
        let view = target.view.borrow();
        let view = view.as_ref()?;
        if view.geometry.3
            || p.x >= view.geometry.0
            || p.y >= view.geometry.1
            || super::caption::button(view.layout.frame_hit(p.x, p.y))
        {
            return None;
        }
        let destination = if matches!(
            view.layout.hit(p.x, p.y),
            Some(Action::Bookmark | Action::Bookmarks)
        ) {
            if target.private {
                return None;
            }
            Destination::Bookmark
        } else if in_tab_strip(&view.layout, p) {
            Destination::TabStrip
        } else {
            return None;
        };
        let effect = if allowed.0 & DROPEFFECT_LINK.0 != 0 {
            DROPEFFECT_LINK
        } else {
            DROPEFFECT(allowed.0 & DROPEFFECT_COPY.0)
        };
        (effect != DROPEFFECT_NONE).then_some((destination, effect))
    }
}

impl IDropTarget_Impl for LinkTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.offered.set(
            data.as_ref()
                .map_or_else(OfferedFormats::default, |data| unsafe {
                    self.offered_formats(data)
                }),
        );
        self.DragOver(MODIFIERKEYS_FLAGS(0), point, effect)
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // OLE supplies a writable in/out effect for the duration of this call.
        if let Some(effect) = unsafe { effect.as_mut() } {
            let offered = self.offered.get();
            *effect = if offered.supports(Destination::TabStrip) {
                unsafe { self.effect(point, *effect) }
                    .filter(|(destination, _)| offered.supports(*destination))
                    .map_or(DROPEFFECT_NONE, |(_, effect)| effect)
            } else {
                DROPEFFECT_NONE
            };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.offered.set(OfferedFormats::default());
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.offered.set(OfferedFormats::default());
        let Some(effect) = (unsafe { effect.as_mut() }) else {
            return Ok(());
        };
        let allowed = std::mem::replace(effect, DROPEFFECT_NONE);
        let Some((destination, operation)) = (unsafe { self.effect(point, allowed) }) else {
            return Ok(());
        };
        let Some(data) = data.as_ref() else {
            return Ok(());
        };
        let Some(payload) = (unsafe { self.data_payload(data, destination) }) else {
            return Ok(());
        };
        if unsafe { self.effect(point, allowed) } != Some((destination, operation)) {
            return Ok(());
        }
        PENDING.with(|pending| *pending.borrow_mut() = Some((self.hwnd, payload)));
        if unsafe { PostMessageW(self.hwnd, CONFIRM, 0, 0) } != 0 {
            *effect = operation;
        } else {
            discard(self.hwnd);
        }
        Ok(())
    }
}

unsafe fn read_text(handle: HGLOBAL, ansi: bool) -> Option<String> {
    let size = GlobalSize(handle);
    let valid_size = if ansi {
        (1..=MAX_UNITS + 1).contains(&size)
    } else {
        (2..=(MAX_UNITS + 1) * 2).contains(&size) && size.is_multiple_of(2)
    };
    if !valid_size {
        return None;
    }
    let buffer = GlobalLock(handle).cast::<u16>();
    if buffer.is_null() {
        return None;
    }
    // The locked HGLOBAL stays valid through this bounded copy.
    let string = if ansi {
        decode_ansi(std::slice::from_raw_parts(buffer.cast(), size))
    } else if buffer.is_aligned() {
        let units = std::slice::from_raw_parts(buffer, size / 2);
        units
            .iter()
            .position(|&c| c == 0)
            .and_then(|end| String::from_utf16(&units[..end]).ok())
    } else {
        None
    };
    GlobalUnlock(handle);
    string
}

fn https_url(text: &str) -> Option<Url> {
    let text = text.trim();
    if !text.get(..8).is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        || text.chars().any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\'
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= MAX_UNITS * 2)
        .then_some(url)
}

fn search_text(text: &str) -> Option<&str> {
    let text = text.trim();
    let address_or_path = text.starts_with("\\\\")
        || text.split_once(':').is_some_and(|(scheme, rest)| {
            let scheme = scheme.to_ascii_lowercase();
            matches!(scheme.as_str(), "http" | "https" | "file")
                || (!rest.starts_with(char::is_whitespace)
                    && matches!(scheme.as_str(), "javascript" | "data" | "blob"))
                || (rest.starts_with("//") && !scheme.contains(char::is_whitespace))
                || (scheme.len() == 1 && rest.starts_with(['/', '\\']))
        });
    (!text.is_empty() && !address_or_path && !model::navigation::credentials::sensitive_title(text))
        .then_some(text)
}

fn decode_ansi(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&byte| byte == 0)?;
    let mut units = vec![0; end];
    let len = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            end as i32,
            units.as_mut_ptr(),
            end as i32,
        )
    };
    if len <= 0 {
        return None;
    }
    String::from_utf16(&units[..len as usize]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{mem::size_of_val, ptr};

    mod registered_target;
    use windows::{
        core::{BOOL, HRESULT},
        Win32::{
            Foundation::{DV_E_FORMATETC, E_NOTIMPL, HGLOBAL as OleHglobal},
            System::Com::{
                IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM,
                STGMEDIUM_0,
            },
        },
    };
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::Memory::{GlobalAlloc, GMEM_MOVEABLE},
    };

    fn allocate_payload<T: Copy>(units: &[T]) -> HGLOBAL {
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, size_of_val(units));
            assert!(!handle.is_null(), "GlobalAlloc failed");
            let memory = GlobalLock(handle).cast::<T>();
            if memory.is_null() {
                GlobalFree(handle);
                panic!("GlobalLock failed");
            }
            // Fill any allocation padding with a nonzero byte so an unterminated
            // payload cannot accidentally pass because of allocator padding.
            ptr::write_bytes(memory.cast::<u8>(), b'A', GlobalSize(handle));
            ptr::copy_nonoverlapping(units.as_ptr(), memory, units.len());
            GlobalUnlock(handle);
            handle
        }
    }

    fn read_encoded_payload<T: Copy>(units: &[T], ansi: bool) -> Option<Url> {
        // Use the same OLE memory representation without registering a drop target
        // or reading or writing the clipboard.
        unsafe {
            let handle = allocate_payload(units);
            let result = read_text(handle, ansi).and_then(|text| https_url(&text));
            assert!(GlobalFree(handle).is_null(), "GlobalFree failed");
            result
        }
    }

    fn read_payload(units: &[u16]) -> Option<Url> {
        read_encoded_payload(units, false)
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    // Private fixture formats cannot collide with registered shell formats.
    const WIDE_URL: u16 = 0x0200;
    const ANSI_URL: u16 = 0x0201;
    const HTML_IMAGE: u16 = 0x0202;

    #[implement(IDataObject)]
    struct DropFixture {
        formats: Vec<(u16, Option<&'static str>)>,
        requests: Rc<RefCell<Vec<u16>>>,
    }

    impl IDataObject_Impl for DropFixture_Impl {
        fn GetData(&self, format: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            let format = unsafe { format.as_ref() }.ok_or(DV_E_FORMATETC)?;
            self.requests.borrow_mut().push(format.cfFormat);
            let text = self
                .formats
                .iter()
                .find(|entry| entry.0 == format.cfFormat)
                .and_then(|entry| entry.1)
                .ok_or(DV_E_FORMATETC)?;
            let handle = if format.cfFormat == ANSI_URL {
                let bytes: Vec<_> = text.bytes().chain([0]).collect();
                allocate_payload(&bytes)
            } else if format.cfFormat == HTML_IMAGE {
                let prefix = "<html><!--StartFragment-->";
                let header =
                    "Version:0.9\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
                let start = header.len() + prefix.len();
                let end = start + text.len();
                let html = format!(
                    "Version:0.9\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\n{prefix}{text}<!--EndFragment--></html>\0"
                );
                allocate_payload(html.as_bytes())
            } else {
                allocate_payload(&utf16(text))
            };
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 {
                    hGlobal: OleHglobal(handle),
                },
                ..Default::default()
            })
        }

        fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
            if unsafe { format.as_ref() }.is_some_and(|format| {
                format.ptd.is_null()
                    && format.dwAspect == DVASPECT_CONTENT.0
                    && format.lindex == -1
                    && format.tymed == TYMED_HGLOBAL.0 as u32
                    && self.formats.iter().any(|entry| entry.0 == format.cfFormat)
            }) {
                S_OK
            } else {
                DV_E_FORMATETC
            }
        }

        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(
            &self,
            _: *const FORMATETC,
            _: *const STGMEDIUM,
            _: BOOL,
        ) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }

        fn DAdvise(
            &self,
            _: *const FORMATETC,
            _: u32,
            _: Ref<'_, IAdviseSink>,
        ) -> windows::core::Result<u32> {
            Err(E_NOTIMPL.into())
        }

        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }

    fn drop_fixture(
        formats: Vec<(u16, Option<&'static str>)>,
        destination: Destination,
    ) -> (Option<PendingDrop>, Vec<u16>) {
        let requests = Rc::new(RefCell::new(Vec::new()));
        let data: IDataObject = DropFixture {
            formats,
            requests: requests.clone(),
        }
        .into();
        let target = LinkTarget {
            hwnd: ptr::null_mut(),
            format: WIDE_URL,
            ansi_format: ANSI_URL,
            html_format: HTML_IMAGE,
            offered: Cell::new(OfferedFormats::default()),
        };
        let payload = unsafe { target.data_payload(&data, destination) };
        drop(data);
        let requested = requests.take();
        (payload, requested)
    }

    fn tab_link(url: &str) -> Option<PendingDrop> {
        Some(PendingDrop::Link(
            Destination::TabStrip,
            Url::parse(url).unwrap(),
        ))
    }

    #[test]
    fn ole_link_drop_prefers_native_url_formats_before_unicode_text() {
        let native = "https://preferred.example/path";
        let ansi = "https://ansi.example/path";
        let text = "https://fallback.example/path";
        let (payload, requests) = drop_fixture(
            vec![
                (CF_UNICODETEXT, Some(text)),
                (ANSI_URL, Some(ansi)),
                (WIDE_URL, Some(native)),
            ],
            Destination::TabStrip,
        );
        assert_eq!(payload, tab_link(native));
        assert_eq!(requests, [WIDE_URL]);
        let (payload, requests) = drop_fixture(
            vec![(CF_UNICODETEXT, Some(text)), (ANSI_URL, Some(ansi))],
            Destination::TabStrip,
        );
        assert_eq!(payload, tab_link(ansi));
        assert_eq!(requests, [ANSI_URL]);
        let (payload, requests) =
            drop_fixture(vec![(CF_UNICODETEXT, Some(text))], Destination::TabStrip);
        assert_eq!(payload, tab_link(text));
        assert_eq!(requests, [CF_UNICODETEXT]);
    }

    #[test]
    fn ole_link_drop_rejects_file_offer_before_requesting_any_payload() {
        let (payload, requests) = drop_fixture(
            vec![
                (WIDE_URL, Some("https://preferred.example/path")),
                (ANSI_URL, Some("https://ansi.example/path")),
                (CF_UNICODETEXT, Some("searchable words")),
                (CF_HDROP, None),
            ],
            Destination::TabStrip,
        );
        assert!(payload.is_none());
        assert!(requests.is_empty());
    }

    #[test]
    fn ole_link_drop_rejects_unreadable_or_invalid_preferred_payload() {
        for format in [WIDE_URL, ANSI_URL] {
            for invalid in [None, Some("file:///C:/fake.txt")] {
                let (payload, requests) = drop_fixture(
                    vec![
                        (format, invalid),
                        (CF_UNICODETEXT, Some("searchable words")),
                    ],
                    Destination::TabStrip,
                );
                assert!(payload.is_none());
                assert_eq!(requests, [format]);
            }
        }
    }

    #[test]
    fn ole_text_drop_searches_selected_text_only_on_the_tab_strip() {
        let text = "  Data: café & tea\r\nsecond line  ";
        let formats = vec![(CF_UNICODETEXT, Some(text))];
        let (payload, requests) = drop_fixture(formats.clone(), Destination::TabStrip);
        assert_eq!(payload, Some(PendingDrop::Search(text.trim().into())));
        assert_eq!(requests, [CF_UNICODETEXT]);
        assert!(drop_fixture(formats, Destination::Bookmark).0.is_none());

        for text in [
            " \r\n ",
            "file:///C:/drop.txt",
            "C:\\local.txt",
            "http://example.test/",
            "access_token=fixture",
        ] {
            assert!(
                drop_fixture(vec![(CF_UNICODETEXT, Some(text))], Destination::TabStrip)
                    .0
                    .is_none(),
                "accepted {text:?}"
            );
        }
    }

    #[test]
    fn ole_image_drop_prefers_the_public_image_on_the_tab_strip() {
        let anchor = "https://example.org/article";
        let source = "https://example.org/image.png?x=1&y=2";
        let image = r#"<img src="https://example.org/image.png?x=1&amp;y=2">"#;
        let formats = vec![(WIDE_URL, Some(anchor)), (HTML_IMAGE, Some(image))];
        let (payload, requests) = drop_fixture(formats.clone(), Destination::TabStrip);
        assert_eq!(payload, tab_link(source));
        assert_eq!(requests, [HTML_IMAGE]);

        let (payload, requests) = drop_fixture(formats, Destination::Bookmark);
        assert_eq!(
            payload,
            Some(PendingDrop::Link(
                Destination::Bookmark,
                Url::parse(anchor).unwrap()
            ))
        );
        assert_eq!(requests, [WIDE_URL]);

        for image in [
            r#"<img src="https://127.0.0.1/image.png">"#,
            r#"<img src="file:///C:/image.png">"#,
        ] {
            let (payload, requests) = drop_fixture(
                vec![(WIDE_URL, Some(anchor)), (HTML_IMAGE, Some(image))],
                Destination::TabStrip,
            );
            assert!(payload.is_none());
            assert_eq!(requests, [HTML_IMAGE]);
        }

        let (payload, requests) = drop_fixture(
            vec![
                (WIDE_URL, Some(anchor)),
                (HTML_IMAGE, Some(image)),
                (CF_HDROP, None),
            ],
            Destination::TabStrip,
        );
        assert!(payload.is_none());
        assert!(requests.is_empty());
    }

    #[test]
    fn ole_link_payload_canonicalizes_the_prompt_origin() {
        let url = read_payload(&utf16("  HTTPS://BÜCHER.example:444/path?q=one#two  ")).unwrap();
        assert_eq!(
            url.as_str(),
            "https://xn--bcher-kva.example:444/path?q=one#two"
        );
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://xn--bcher-kva.example:444"
        );
    }

    #[test]
    fn ole_link_payload_rejects_invalid_text() {
        for invalid in [
            "http://example.test/",
            "file:///C:/drop.txt",
            "https://example.test/\r\nhttps://another.test/",
            "https://example.test\\another.test/",
            "https://example.test/\u{202e}text",
            "https://name:pass@example.test/",
            "https://",
        ] {
            assert!(
                read_payload(&utf16(invalid)).is_none(),
                "accepted {invalid:?}"
            );
        }
        let mut malformed = utf16("https://example.test/");
        malformed.insert(malformed.len() - 1, 0xd800);
        assert!(read_payload(&malformed).is_none());
        let unterminated: Vec<_> = "https://example.test/".encode_utf16().collect();
        assert!(read_payload(&unterminated).is_none());
        assert!(read_payload(&vec![b'A' as u16; MAX_UNITS + 2]).is_none());
    }

    #[test]
    fn ole_link_ansi_payload_requires_termination_and_stays_bounded() {
        assert!(read_encoded_payload(b"https://example.test/", true).is_none());
        assert!(read_encoded_payload(b"\0", true).is_none());
        let mut oversized = b"https://example.test/".to_vec();
        oversized.resize(MAX_UNITS + 1, b'a');
        oversized.push(0);
        assert!(read_encoded_payload(&oversized, true).is_none());
    }
}
