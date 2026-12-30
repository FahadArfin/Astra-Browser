use std::{cell::OnceCell, mem::size_of};

use ui::dialog::{self, Template};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::SystemServices::SS_RIGHT,
        UI::{
            Controls::{
                CheckRadioButton, IsDlgButtonChecked, BST_CHECKED, CDRF_SKIPDEFAULT,
                EM_SETLIMITTEXT, EM_SETSEL, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
            },
            Input::KeyboardAndMouse::SetFocus,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const BUTTON: u16 = 0x0080;
const EDIT: u16 = 0x0081;
const STATIC: u16 = 0x0082;
const NAME: i32 = 101;
const SELECTED_COLOR: i32 = 102;
const NAME_ERROR: i32 = 103;
const FIRST_SWATCH: usize = 110;
const NEW_TAB: i32 = 120;
const MOVE_WINDOW: i32 = 121;
const UNGROUP: i32 = 122;
const CLOSE_TABS: i32 = 123;
const SAVE_GROUP: i32 = 124;
const SAVE_AND_CLOSE: i32 = 125;
const CONTEXT: i32 = (2 * size_of::<isize>()) as i32;
const NAME_LIMIT: usize = 512;

#[derive(Clone, Copy)]
struct Swatch<'a> {
    label: &'static str,
    color: &'a str,
}

const PALETTE: [Swatch<'static>; 9] = [
    Swatch {
        label: "Blue",
        color: "#5998F6",
    },
    Swatch {
        label: "Purple",
        color: "#8B54C1",
    },
    Swatch {
        label: "Pink",
        color: "#C04F76",
    },
    Swatch {
        label: "Red",
        color: "#CE4553",
    },
    Swatch {
        label: "Orange",
        color: "#BC6A25",
    },
    Swatch {
        label: "Yellow",
        color: "#B18B17",
    },
    Swatch {
        label: "Green",
        color: "#477B35",
    },
    Swatch {
        label: "Teal",
        color: "#168577",
    },
    Swatch {
        label: "Gray",
        color: "#6D727D",
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Save,
    NewTab,
    MoveWindow,
    Ungroup,
    CloseTabs,
    SaveGroup,
    SaveAndClose,
}

pub(super) struct Selection {
    pub name: String,
    pub color: String,
    pub action: Action,
}

struct Editor<'a> {
    name: &'a str,
    original_color: &'a str,
    swatches: Vec<Swatch<'a>>,
    initial: usize,
    create: bool,
    saved: Option<bool>,
    result: OnceCell<Selection>,
}

pub(super) fn show(
    hwnd: HWND,
    name: &str,
    color: &str,
    create: bool,
    saved: Option<bool>,
) -> Option<Selection> {
    let mut swatches = PALETTE.to_vec();
    let initial = match swatches
        .iter()
        .position(|swatch| swatch.color.eq_ignore_ascii_case(color))
    {
        Some(index) => index,
        None if create && color.is_empty() => 0,
        None => {
            let index = swatches.len();
            swatches.push(Swatch {
                label: "Current color",
                color,
            });
            index
        }
    };
    let state = Editor {
        name,
        original_color: color,
        swatches,
        initial,
        create,
        saved,
        result: OnceCell::new(),
    };
    // Both procedures borrow state only while the modal dialog is alive.
    unsafe {
        template(&state).show_flyout_if_anchored(
            hwnd,
            Some(dialog_proc),
            (&raw const state) as LPARAM,
        );
    }
    state.result.into_inner()
}

fn template(state: &Editor<'_>) -> Template {
    let title = if state.create {
        "New tab group"
    } else {
        "Edit tab group"
    };
    let height = if state.create {
        82
    } else if state.saved.is_some() {
        164
    } else {
        126
    };
    let mut template = Template::with_point_size(title, 162, height, 10);
    template.tab_dropdown(!state.create);
    template.add(
        EDIT,
        NAME as u16,
        WS_TABSTOP | ES_AUTOHSCROLL as u32,
        WS_EX_CLIENTEDGE,
        [7, 7, 148, 17],
        state.name,
    );
    if state.create {
        template.add(STATIC, NAME_ERROR as u16, SS_RIGHT, 0, [7, 45, 148, 11], "");
    }
    template.add(
        STATIC,
        SELECTED_COLOR as u16,
        SS_RIGHT,
        0,
        [0, 0, 0, 0],
        state.swatches[state.initial].label,
    );
    let left = (162 - 15 * state.swatches.len() as u16) / 2;
    for (index, swatch) in state.swatches.iter().enumerate() {
        let mut style = BS_AUTORADIOBUTTON as u32;
        if index == 0 {
            style |= WS_GROUP;
        }
        if index == state.initial {
            style |= WS_TABSTOP;
        }
        template.add(
            BUTTON,
            (FIRST_SWATCH + index) as u16,
            style,
            0,
            [left + 15 * index as u16, 26, 15, 17],
            swatch.label,
        );
    }
    if !state.create {
        let save_label = state.saved.map(|saved| {
            if saved {
                "Update &saved group"
            } else {
                "&Save group"
            }
        });
        let save_and_close_label = state.saved.map(|saved| {
            if saved {
                "Update and c&lose group"
            } else {
                "Sa&ve and close group"
            }
        });
        for (index, (id, label)) in [
            (NEW_TAB, Some("New &tab in group")),
            (MOVE_WINDOW, Some("&Move group to new window")),
            (SAVE_GROUP, save_label),
            (SAVE_AND_CLOSE, save_and_close_label),
            (UNGROUP, Some("&Ungroup")),
            (CLOSE_TABS, Some("Close &grouped tabs")),
        ]
        .into_iter()
        .filter_map(|(id, label)| label.map(|label| (id, label)))
        .enumerate()
        {
            let group_start = if index == 0 { WS_GROUP } else { 0 };
            template.add(
                BUTTON,
                id as u16,
                WS_TABSTOP | group_start | (BS_PUSHBUTTON | BS_LEFT | BS_FLAT) as u32,
                0,
                [5, 46 + 19 * index as u16, 152, 18],
                label,
            );
        }
    }
    if state.create {
        template.add(
            BUTTON,
            IDCANCEL as u16,
            WS_GROUP | WS_TABSTOP | BS_PUSHBUTTON as u32,
            0,
            [45, 57, 52, 18],
            "Cancel",
        );
        template.add(
            BUTTON,
            IDOK as u16,
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            0,
            [103, 57, 52, 18],
            "&Create",
        );
    }
    template
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            let state = &*(lp as *const Editor<'_>);
            SetWindowLongPtrW(hwnd, CONTEXT, lp);
            let edit = GetDlgItem(hwnd, NAME);
            SendMessageW(edit, EM_SETLIMITTEXT, NAME_LIMIT * 2, 0);
            let pad = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) as isize / 12;
            SendMessageW(
                edit,
                windows_sys::Win32::UI::Controls::EM_SETMARGINS,
                3,
                pad | (pad << 16),
            );
            check_swatch(hwnd, state, state.initial);
            ui::controls::install(hwnd);
            ui::controls::set_muted(GetDlgItem(hwnd, SELECTED_COLOR));
            SetWindowSubclass(hwnd, Some(swatch_draw_proc), 0, lp as usize);
            SetFocus(edit);
            SendMessageW(edit, EM_SETSEL, 0, -1);
            0
        }
        WM_COMMAND => {
            let id = i32::from(wp as u16);
            let notification = (wp >> 16) as u32;
            if id == NAME && notification == EN_CHANGE {
                if !GetDlgItem(hwnd, NAME_ERROR).is_null() {
                    SetDlgItemTextW(hwnd, NAME_ERROR, w!(""));
                }
                return 1;
            }
            if notification != BN_CLICKED {
                return 0;
            }
            if id == IDCANCEL {
                dialog::finish(hwnd, 0);
                return 1;
            }
            let state = GetWindowLongPtrW(hwnd, CONTEXT) as *const Editor<'_>;
            let Some(state) = state.as_ref() else {
                return 0;
            };
            if let Some(index) = (id as usize)
                .checked_sub(FIRST_SWATCH)
                .filter(|&i| i < state.swatches.len())
            {
                check_swatch(hwnd, state, index);
                return 1;
            }
            let action = match id {
                IDOK => Action::Save,
                NEW_TAB if !state.create => Action::NewTab,
                MOVE_WINDOW if !state.create => Action::MoveWindow,
                UNGROUP if !state.create => Action::Ungroup,
                CLOSE_TABS if !state.create => Action::CloseTabs,
                SAVE_GROUP if state.saved.is_some() => Action::SaveGroup,
                SAVE_AND_CLOSE if state.saved.is_some() => Action::SaveAndClose,
                _ => return 0,
            };
            finish(hwnd, state, action);
            1
        }
        WM_CLOSE => {
            dialog::finish(hwnd, 0);
            1
        }
        _ => 0,
    }
}

unsafe fn check_swatch(hwnd: HWND, state: &Editor<'_>, index: usize) {
    CheckRadioButton(
        hwnd,
        FIRST_SWATCH as i32,
        (FIRST_SWATCH + state.swatches.len() - 1) as i32,
        (FIRST_SWATCH + index) as i32,
    );
    let label: Vec<_> = state.swatches[index]
        .label
        .encode_utf16()
        .chain([0])
        .collect();
    SetDlgItemTextW(hwnd, SELECTED_COLOR, label.as_ptr());
}

unsafe fn finish(hwnd: HWND, state: &Editor<'_>, action: Action) {
    let edit = GetDlgItem(hwnd, NAME);
    let capacity = GetWindowTextLengthW(edit).saturating_add(1);
    let mut text = vec![0; capacity as usize];
    let length = GetWindowTextW(edit, text.as_mut_ptr(), capacity);
    let title = String::from_utf16_lossy(&text[..length as usize]);
    let cleaned: String = title.chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(NAME_LIMIT)
        .collect();
    let name = cleaned.trim();
    if state.create && name.is_empty() {
        SetDlgItemTextW(hwnd, NAME_ERROR, w!("Enter a group name."));
        SendMessageW(hwnd, WM_NEXTDLGCTL, edit as WPARAM, 1);
        return;
    }
    let name = if !state.create && title == state.name {
        state.name
    } else {
        name
    };
    let picked = state
        .swatches
        .iter()
        .enumerate()
        .find(|&(index, _)| IsDlgButtonChecked(hwnd, (FIRST_SWATCH + index) as i32) == BST_CHECKED)
        .map_or(state.swatches[state.initial].color, |(_, swatch)| {
            swatch.color
        });
    let color = if picked.eq_ignore_ascii_case(state.original_color) {
        state.original_color
    } else {
        picked
    };
    let _ = state.result.set(Selection {
        name: name.to_owned(),
        color: color.to_owned(),
        action,
    });
    dialog::finish(hwnd, 1);
}

unsafe extern "system" fn swatch_draw_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    context: usize,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(swatch_draw_proc), id);
        }
        WM_NOTIFY if lp != 0 => {
            let header = &*(lp as *const NMHDR);
            if header.code == NM_CUSTOMDRAW {
                let state = &*(context as *const Editor<'_>);
                let swatch = header
                    .idFrom
                    .checked_sub(FIRST_SWATCH)
                    .and_then(|index| state.swatches.get(index));
                if swatch.is_some_and(|swatch| {
                    let color = swatch
                        .color
                        .strip_prefix('#')
                        .filter(|hex| hex.len() == 6)
                        .and_then(|hex| u32::from_str_radix(hex, 16).ok());
                    crate::color_swatch::draw(&*(lp as *const NMCUSTOMDRAW), color)
                }) {
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
