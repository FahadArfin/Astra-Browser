use super::*;
use crate::frame::{self, Action, Frame, Settings};
use windows::Win32::System::Ole::DROPEFFECT_MOVE;
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::ClientToScreen,
    System::Ole::{OleInitialize, OleUninitialize},
    UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, SW_HIDE},
};

struct Apartment;

impl Apartment {
    fn new() -> Self {
        assert!(unsafe { OleInitialize(ptr::null_mut()) } >= 0);
        Self
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

fn screen_center(frame: &Frame, rect: RECT) -> POINTL {
    let mut point = POINT {
        x: (rect.left + rect.right) / 2,
        y: (rect.top + rect.bottom) / 2,
    };
    assert_ne!(unsafe { ClientToScreen(frame.hwnd, &mut point) }, 0);
    POINTL {
        x: point.x,
        y: point.y,
    }
}

fn action_center(frame: &Frame, action: Action) -> POINTL {
    let view = frame.host.view.borrow();
    let layout = &view.as_ref().unwrap().layout;
    let (rect, _) = layout.hits.iter().find(|(_, hit)| *hit == action).unwrap();
    screen_center(frame, *rect)
}

fn hidden_frame(vertical: bool, private: bool) -> (Frame, POINTL, POINTL) {
    let mut session = model::Session::default();
    let wid = session.new_window(String::new());
    let tab = session.new_tab(wid, String::new(), false);
    let settings = Settings {
        vertical,
        ..Default::default()
    };
    let frame = Frame::create(
        &session.windows[0],
        &settings,
        private,
        Some((980, 710)),
        0,
        SW_HIDE,
        false,
    )
    .unwrap();
    let strip = action_center(&frame, Action::Select(tab));
    let content = {
        let view = frame.host.view.borrow();
        screen_center(&frame, view.as_ref().unwrap().layout.content)
    };
    (frame, strip, content)
}

fn registered(frame: &Frame) -> &IDropTarget {
    &frame
        .link_drop
        .as_ref()
        .expect("RegisterDragDrop must succeed for the hidden Astra window")
        .target
}

fn take_confirmation_message(hwnd: HWND) -> bool {
    let mut message = MSG::default();
    if unsafe { PeekMessageW(&mut message, hwnd, CONFIRM, CONFIRM, PM_REMOVE) } == 0 {
        return false;
    }
    assert_eq!(message.hwnd, hwnd);
    assert_eq!(message.message, CONFIRM);
    true
}

#[test]
fn registered_drop_target_posts_only_one_confirmation_until_the_owner_closes() {
    let _apartment = Apartment::new();
    frame::register().unwrap();
    let (source, source_strip, source_content) = hidden_frame(false, false);
    let (other, other_strip, _) = hidden_frame(true, false);
    let source_target = registered(&source);
    let other_target = registered(&other);
    let requests = Rc::new(RefCell::new(Vec::new()));
    // OLE assigns registered format numbers per window station.
    let url_format = unsafe { RegisterClipboardFormatW(w!("UniformResourceLocatorW")) } as u16;
    assert_ne!(url_format, 0);
    let data: IDataObject = DropFixture {
        formats: vec![(url_format, Some("https://BÜCHER.example:444/path?q=1"))],
        requests: requests.clone(),
    }
    .into();
    let keys = MODIFIERKEYS_FLAGS(0);
    let allowed = DROPEFFECT_LINK | DROPEFFECT_COPY | DROPEFFECT_MOVE;

    unsafe {
        let mut effect = allowed;
        source_target
            .DragOver(keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);

        effect = allowed;
        source_target
            .DragEnter(&data, keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_LINK);

        effect = allowed;
        source_target
            .DragOver(keys, source_content, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);

        effect = DROPEFFECT_COPY;
        source_target
            .DragOver(keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_COPY);
        source_target.DragLeave().unwrap();

        effect = allowed;
        source_target
            .DragOver(keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        assert!(requests.borrow().is_empty());

        effect = allowed;
        source_target
            .DragEnter(&data, keys, source_strip, &mut effect)
            .unwrap();
        effect = allowed;
        source_target
            .Drop(&data, keys, source_content, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);

        effect = DROPEFFECT_MOVE;
        source_target
            .DragEnter(&data, keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        effect = DROPEFFECT_MOVE;
        source_target
            .Drop(&data, keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        assert!(requests.borrow().is_empty());
        assert!(!take_confirmation_message(source.hwnd));

        effect = allowed;
        source_target
            .DragEnter(&data, keys, source_strip, &mut effect)
            .unwrap();
        effect = allowed;
        source_target
            .Drop(&data, keys, source_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_LINK);
        assert_eq!(requests.borrow().as_slice(), [url_format]);
        assert!(take_confirmation_message(source.hwnd));
        assert!(!take_confirmation_message(source.hwnd));

        effect = allowed;
        other_target
            .DragEnter(&data, keys, other_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        effect = allowed;
        other_target
            .Drop(&data, keys, other_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        assert!(!take_confirmation_message(other.hwnd));
        assert!(take(other.hwnd).is_none());
        assert_eq!(requests.borrow().as_slice(), [url_format]);

        drop(source);
        assert!(PENDING.with(|pending| pending.borrow().is_none()));

        effect = DROPEFFECT_COPY;
        other_target
            .DragEnter(&data, keys, other_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_COPY);
        other_target
            .Drop(&data, keys, other_strip, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_COPY);
        assert_eq!(requests.borrow().as_slice(), [url_format, url_format]);
        assert!(take_confirmation_message(other.hwnd));
        let (destination, pending) = take(other.hwnd).unwrap();
        assert_eq!(destination, Destination::TabStrip);
        assert_eq!(
            pending.as_str(),
            "https://xn--bcher-kva.example:444/path?q=1"
        );
        assert!(!take_confirmation_message(other.hwnd));
    }
}

#[test]
fn registered_drop_target_routes_bookmarks_and_rejects_private_and_signin_links() {
    let _apartment = Apartment::new();
    frame::register().unwrap();
    let (regular, strip, _) = hidden_frame(false, false);
    let (private, _, _) = hidden_frame(true, true);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let fixture = |url| -> IDataObject {
        DropFixture {
            formats: vec![(CF_UNICODETEXT, Some(url))],
            requests: requests.clone(),
        }
        .into()
    };
    let url = "https://example.test/article?q=one";
    let data = fixture(url);
    let sign_in = fixture("https://example.test/article?access_token=fixture");
    let keys = MODIFIERKEYS_FLAGS(0);

    unsafe {
        for action in [Action::Bookmarks, Action::Bookmark] {
            let target = registered(&regular);
            let bookmark = action_center(&regular, action);
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(&data, keys, strip, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            target.DragOver(keys, bookmark, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            target.Drop(&data, keys, bookmark, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            assert!(take_confirmation_message(regular.hwnd));
            let (destination, pending) = take(regular.hwnd).unwrap();
            assert_eq!(destination, Destination::Bookmark);
            assert_eq!(pending.as_str(), url);
        }

        let target = registered(&regular);
        let bookmark = action_center(&regular, Action::Bookmarks);
        let mut effect = DROPEFFECT_COPY;
        target
            .DragEnter(&sign_in, keys, bookmark, &mut effect)
            .unwrap();
        target.Drop(&sign_in, keys, bookmark, &mut effect).unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        assert!(!take_confirmation_message(regular.hwnd));
        assert_eq!(requests.borrow().as_slice(), [CF_UNICODETEXT; 3]);

        let target = registered(&private);
        let bookmark = action_center(&private, Action::Bookmark);
        effect = DROPEFFECT_COPY;
        target
            .DragEnter(&data, keys, bookmark, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        effect = DROPEFFECT_COPY;
        target.Drop(&data, keys, bookmark, &mut effect).unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        assert!(!take_confirmation_message(private.hwnd));
        assert_eq!(requests.borrow().as_slice(), [CF_UNICODETEXT; 3]);
    }
}
