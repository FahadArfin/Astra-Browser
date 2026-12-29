use super::{
    finish, flyout,
    modal::{control_text, item, place, wrapped_height, Layout, SS_NOPREFIX, STATIC},
    Template,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::*,
};

const MESSAGE: u16 = 101;
pub enum DownloadAction {
    Closed,
    Folder,
    Search,
    More,
}

pub fn download_panel(owner: HWND, message: &str, private: bool) -> Option<DownloadAction> {
    let anchor = flyout::take_anchor(owner)?;
    show(owner, anchor, message, private)
}

fn show(
    owner: HWND,
    anchor: flyout::Anchor,
    message: &str,
    private: bool,
) -> Option<DownloadAction> {
    let mut template = Template::with_point_size("Downloads", 200, 40, 10);
    template.add(STATIC, MESSAGE, SS_NOPREFIX, 0, [10, 6, 180, 28], message);
    if !private {
        for (id, name) in [
            (flyout::FOLDER, "Open Downloads folder"),
            (flyout::SEARCH, "Search Downloads folder"),
            (flyout::MORE, "More download options"),
        ] {
            template.add(
                0x80,
                id,
                WS_TABSTOP | BS_PUSHBUTTON as u32,
                0,
                [0, 0, 16, 16],
                name,
            );
        }
    }
    // No borrowed callback data. The owner and controls live on this UI thread.
    let result = unsafe { flyout::show(template, owner, anchor, Some(callback), 0) };
    match result {
        -1 => None,
        n if n == flyout::FOLDER as isize => Some(DownloadAction::Folder),
        n if n == flyout::SEARCH as isize => Some(DownloadAction::Search),
        n if n == flyout::MORE as isize => Some(DownloadAction::More),
        _ => Some(DownloadAction::Closed),
    }
}

unsafe extern "system" fn callback(hwnd: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG | super::modal::REFRESH_DPI_LAYOUT => {
            let m = Layout::new(hwnd);
            let width = m.width(280, 360, m.px(360));
            let body = item(hwnd, MESSAGE);
            let inner = width - m.px(40);
            let h = wrapped_height(body, &control_text(body), inner).max(m.px(40));
            let top = m.content_top();
            place(body, m.px(20), top + m.px(13), inner, h);
            m.resize(width, top + h + m.px(35));
            1
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            PostMessageW(hwnd, super::modal::REFRESH_DPI_LAYOUT, 0, 0);
            0
        }
        WM_COMMAND if matches!(wp as u16, flyout::FOLDER | flyout::SEARCH | flyout::MORE) => {
            finish(hwnd, wp as u16 as isize);
            1
        }
        _ => 0,
    }
}
