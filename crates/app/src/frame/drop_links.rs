//! Receive one HTTPS link on the native tab strip and ask before opening it.
use super::{host, in_tab_strip, queue, wide, Host, Msg};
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
    static PENDING: RefCell<Option<(HWND, Url)>> = const { RefCell::new(None) };
    static CONFIRMING: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct Registration(HWND);

impl Registration {
    pub(super) unsafe fn new(hwnd: HWND) -> Option<Self> {
        let target: IDropTarget = LinkTarget {
            hwnd,
            format: RegisterClipboardFormatW(w!("UniformResourceLocatorW")) as u16,
            offered: Cell::new(false),
        }
        .into();
        RegisterDragDrop(OleHwnd(hwnd), &target).ok()?;
        Some(Self(hwnd))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        discard(self.0);
        unsafe {
            let _ = RevokeDragDrop(OleHwnd(self.0));
        }
    }
}

fn take(hwnd: HWND) -> Option<Url> {
    PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending.as_ref().is_some_and(|(target, _)| *target == hwnd) {
            return pending.take().map(|(_, url)| url);
        }
        None
    })
}

fn discard(hwnd: HWND) {
    let _ = take(hwnd);
}

pub(super) unsafe fn confirm(hwnd: HWND, state: &Rc<Host>, wid: u64) {
    let Some(url) = take(hwnd) else {
        return;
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
    if accepted && host(hwnd).is_some_and(|current| Rc::ptr_eq(&current, state)) {
        queue(Msg::DroppedLink(wid, url.to_string()));
    }
}

#[implement(IDropTarget)]
struct LinkTarget {
    hwnd: HWND,
    format: u16,
    offered: Cell<bool>,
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

    unsafe fn offered_format(&self, data: &IDataObject) -> Option<FORMATETC> {
        if data.QueryGetData(&self.format(CF_HDROP)) == S_OK {
            return None;
        }
        [self.format, CF_UNICODETEXT]
            .into_iter()
            .filter(|&format| format != 0)
            .map(|format| self.format(format))
            .find(|format| data.QueryGetData(format) == S_OK)
    }

    unsafe fn effect(&self, point: &POINTL, allowed: DROPEFFECT) -> DROPEFFECT {
        let mut p = POINT {
            x: point.x,
            y: point.y,
        };
        if CONFIRMING.with(Cell::get)
            || PENDING.with(|pending| pending.borrow().is_some())
            || ScreenToClient(self.hwnd, &mut p) == 0
        {
            return DROPEFFECT_NONE;
        }
        let in_strip = host(self.hwnd).is_some_and(|target| {
            target.view.borrow().as_ref().is_some_and(|view| {
                !view.geometry.3
                    && p.x < view.geometry.0
                    && p.y < view.geometry.1
                    && in_tab_strip(&view.layout, p)
                    && !super::caption::button(view.layout.frame_hit(p.x, p.y))
            })
        });
        if !in_strip {
            return DROPEFFECT_NONE;
        }
        if allowed.0 & DROPEFFECT_LINK.0 != 0 {
            DROPEFFECT_LINK
        } else {
            DROPEFFECT(allowed.0 & DROPEFFECT_COPY.0)
        }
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
                .is_some_and(|data| unsafe { self.offered_format(data).is_some() }),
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
            *effect = if self.offered.get() {
                unsafe { self.effect(point, *effect) }
            } else {
                DROPEFFECT_NONE
            };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.offered.set(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.offered.set(false);
        let Some(effect) = (unsafe { effect.as_mut() }) else {
            return Ok(());
        };
        let allowed = std::mem::replace(effect, DROPEFFECT_NONE);
        let operation = unsafe { self.effect(point, allowed) };
        if operation == DROPEFFECT_NONE {
            return Ok(());
        }
        let Some(data) = data.as_ref() else {
            return Ok(());
        };
        let Some(format) = (unsafe { self.offered_format(data) }) else {
            return Ok(());
        };
        let Ok(mut medium) = (unsafe { data.GetData(&format) }) else {
            return Ok(());
        };
        let url = unsafe {
            let url = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                read_url(medium.u.hGlobal.0)
            } else {
                None
            };
            ReleaseStgMedium(&mut medium);
            url
        };
        if let Some(url) = url.filter(|_| unsafe { self.effect(point, allowed) != DROPEFFECT_NONE })
        {
            PENDING.with(|pending| *pending.borrow_mut() = Some((self.hwnd, url)));
            if unsafe { PostMessageW(self.hwnd, CONFIRM, 0, 0) } != 0 {
                *effect = operation;
            } else {
                discard(self.hwnd);
            }
        }
        Ok(())
    }
}

unsafe fn read_url(handle: HGLOBAL) -> Option<Url> {
    let size = GlobalSize(handle);
    if !(2..=(MAX_UNITS + 1) * 2).contains(&size) || !size.is_multiple_of(2) {
        return None;
    }
    let buffer = GlobalLock(handle).cast::<u16>();
    if buffer.is_null() {
        return None;
    }
    if !buffer.is_aligned() {
        GlobalUnlock(handle);
        return None;
    }
    // The locked HGLOBAL stays valid through this bounded copy.
    let units = std::slice::from_raw_parts(buffer, size / 2);
    let string = units
        .iter()
        .position(|&c| c == 0)
        .and_then(|end| String::from_utf16(&units[..end]).ok());
    GlobalUnlock(handle);
    let string = string?;
    let text = string.trim();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{mem::size_of_val, ptr};
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::Memory::{GlobalAlloc, GMEM_MOVEABLE},
    };

    fn read_payload(units: &[u16]) -> Option<Url> {
        // Use the same OLE memory representation without registering a drop target
        // or reading or writing the clipboard.
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, size_of_val(units));
            assert!(!handle.is_null(), "GlobalAlloc failed");
            let memory = GlobalLock(handle).cast::<u16>();
            if memory.is_null() {
                GlobalFree(handle);
                panic!("GlobalLock failed");
            }
            // Fill any allocation padding with a nonzero byte so an unterminated
            // payload cannot accidentally pass because of allocator padding.
            ptr::write_bytes(memory.cast::<u8>(), b'A', GlobalSize(handle));
            ptr::copy_nonoverlapping(units.as_ptr(), memory, units.len());
            GlobalUnlock(handle);
            let result = read_url(handle);
            assert!(GlobalFree(handle).is_null(), "GlobalFree failed");
            result
        }
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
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
}
