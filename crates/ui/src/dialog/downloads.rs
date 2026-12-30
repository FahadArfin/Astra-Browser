use super::{
    download_drag, finish, flyout,
    modal::{control_text, item, place, wrapped_height, Layout, CONTEXT, SS_NOPREFIX, STATIC},
    Template,
};
use std::path::PathBuf;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOTIFY},
    UI::WindowsAndMessaging::*,
};

const MESSAGE: u16 = 101;
const REVIEW: u16 = 102;
const FILE_NAME: u16 = 110;
const COPY_PATH: u16 = 120;
const REVEAL: u16 = 130;
const MAX_FILES: usize = 5;

pub enum DownloadAction {
    Closed,
    Folder,
    Search,
    More,
    Review,
    CopyPath(usize),
    Reveal(usize),
}

struct Panel<'a> {
    files: &'a [PathBuf],
}

#[allow(clippy::not_unsafe_ptr_arg_deref)] // HWND is an opaque window handle queried by USER32.
pub fn download_panel(
    owner: HWND,
    message: &str,
    private: bool,
    files: &[PathBuf],
) -> Option<DownloadAction> {
    let files = if private {
        &[]
    } else {
        &files[..files.len().min(MAX_FILES)]
    };
    let anchor = flyout::take_anchor(owner).or_else(|| {
        if files.is_empty() {
            return None;
        }
        let mut bounds = RECT::default();
        if unsafe { GetWindowRect(owner, &mut bounds) } == 0 {
            return None;
        }
        bounds.left = (bounds.right - 1).max(bounds.left);
        bounds.bottom = bounds.top + 1;
        Some(flyout::standard(owner, bounds))
    })?;
    show(owner, anchor, message, private, files)
}

fn show(
    owner: HWND,
    anchor: flyout::Anchor,
    message: &str,
    private: bool,
    files: &[PathBuf],
) -> Option<DownloadAction> {
    let mut template = Template::with_point_size("Downloads", 200, 40, 10);
    if files.is_empty() {
        template.add(STATIC, MESSAGE, SS_NOPREFIX, 0, [10, 6, 180, 28], message);
    } else {
        for (index, path) in files.iter().enumerate() {
            let index = index as u16;
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            template.add(
                STATIC,
                FILE_NAME + index,
                SS_NOPREFIX | SS_NOTIFY | SS_CENTERIMAGE | SS_ENDELLIPSIS,
                0,
                [0, 0, 16, 16],
                &name,
            );
            add_button(&mut template, COPY_PATH + index, "Copy path");
            add_button(&mut template, REVEAL + index, "Show in folder");
        }
        add_button(&mut template, REVIEW, "Transfers and history");
    }
    if !private {
        for (id, name) in [
            (flyout::FOLDER, "Open Downloads folder"),
            (flyout::SEARCH, "Search Downloads folder"),
            (flyout::MORE, "More download options"),
        ] {
            add_button(&mut template, id, name);
        }
    }
    let state = Panel { files };
    // Both the state and file slice live through the dialog's destruction.
    let result = unsafe {
        flyout::show(
            template,
            owner,
            anchor,
            Some(callback),
            (&raw const state) as LPARAM,
        )
    };
    match result {
        -1 => None,
        n if n == flyout::FOLDER as isize => Some(DownloadAction::Folder),
        n if n == flyout::SEARCH as isize => Some(DownloadAction::Search),
        n if n == flyout::MORE as isize => Some(DownloadAction::More),
        n if n == REVIEW as isize => Some(DownloadAction::Review),
        n if (COPY_PATH as isize..COPY_PATH as isize + files.len() as isize).contains(&n) => {
            Some(DownloadAction::CopyPath((n - COPY_PATH as isize) as usize))
        }
        n if (REVEAL as isize..REVEAL as isize + files.len() as isize).contains(&n) => {
            Some(DownloadAction::Reveal((n - REVEAL as isize) as usize))
        }
        _ => Some(DownloadAction::Closed),
    }
}

fn add_button(template: &mut Template, id: u16, name: &str) {
    template.add(
        0x80,
        id,
        WS_TABSTOP | BS_PUSHBUTTON as u32,
        0,
        [0, 0, 16, 16],
        name,
    );
}

unsafe extern "system" fn callback(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(hwnd, CONTEXT, lp);
            let state = &*(lp as *const Panel<'_>);
            for (index, path) in state.files.iter().enumerate() {
                download_drag::register(item(hwnd, FILE_NAME + index as u16), path);
            }
            layout(hwnd, state.files.len());
            1
        }
        super::modal::REFRESH_DPI_LAYOUT => {
            if let Some(state) = (GetWindowLongPtrW(hwnd, CONTEXT) as *const Panel<'_>).as_ref() {
                layout(hwnd, state.files.len());
            }
            1
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            PostMessageW(hwnd, super::modal::REFRESH_DPI_LAYOUT, 0, 0);
            0
        }
        WM_COMMAND => {
            let id = wp as u16;
            let file_count = (GetWindowLongPtrW(hwnd, CONTEXT) as *const Panel<'_>)
                .as_ref()
                .map_or(0, |state| state.files.len() as u16);
            if matches!(id, flyout::FOLDER | flyout::SEARCH | flyout::MORE | REVIEW)
                || (COPY_PATH..COPY_PATH + file_count).contains(&id)
                || (REVEAL..REVEAL + file_count).contains(&id)
            {
                finish(hwnd, id as isize);
                return 1;
            }
            0
        }
        _ => 0,
    }
}

unsafe fn layout(hwnd: HWND, file_count: usize) {
    let m = Layout::new(hwnd);
    let top = m.content_top();
    if file_count == 0 {
        let width = m.width(280, 360, m.px(360));
        let body = item(hwnd, MESSAGE);
        let inner = width - m.px(40);
        let height = wrapped_height(body, &control_text(body), inner).max(m.px(40));
        place(body, m.px(20), top + m.px(13), inner, height);
        m.resize(width, top + height + m.px(35));
        return;
    }

    let width = m.width(360, 470, m.px(440));
    let pad = m.px(16);
    let gap = m.px(6);
    let button_height = m.px(30);
    let copy_width = m.px(82);
    let reveal_width = m.px(112);
    let reveal_x = width - pad - reveal_width;
    let copy_x = reveal_x - gap - copy_width;
    let stacked = copy_x - pad < m.px(120);
    let label_height = if stacked { m.px(24) } else { button_height };
    let row_height = if stacked {
        label_height + button_height + gap
    } else {
        button_height + gap
    };
    let mut y = top + m.px(12);
    let footer_height = button_height + pad + gap;
    let capacity = ((m.max_height() - y - footer_height) / row_height).max(1) as usize;
    for index in 0..file_count {
        let name = item(hwnd, FILE_NAME + index as u16);
        let copy = item(hwnd, COPY_PATH + index as u16);
        let reveal = item(hwnd, REVEAL + index as u16);
        let visible = index < capacity;
        for control in [name, copy, reveal] {
            ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE });
        }
        if !visible {
            continue;
        }
        let name_width = if stacked {
            width - 2 * pad
        } else {
            copy_x - pad - gap
        };
        let action_y = if stacked { y + label_height } else { y };
        place(name, pad, y, name_width, label_height);
        place(copy, copy_x, action_y, copy_width, button_height);
        place(reveal, reveal_x, action_y, reveal_width, button_height);
        y += row_height;
    }
    place(
        item(hwnd, REVIEW),
        pad,
        y + gap,
        width - 2 * pad,
        button_height,
    );
    m.resize(width, y + footer_height);
}
