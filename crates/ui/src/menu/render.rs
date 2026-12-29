//! Render the app's popup menus while USER32 retains the menu loop and navigation.

use std::{cell::RefCell, collections::HashMap, mem::size_of, ptr, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::{GetDC, ReleaseDC, HDC},
    UI::{
        Accessibility::{MSAAMENUINFO, MSAA_MENU_SIG},
        Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODT_MENU},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

use super::{glyphs, Icon, Popup};
use crate::theme::Theme;

#[path = "style.rs"]
mod style;
use style::Style;

/// Track an application-created popup containing text commands and separators.
/// The anchor is in screen pixels and the return value is the native command ID.
///
/// # Safety
/// `hwnd` and `menu` must be valid handles belonging to the calling UI thread.
/// The caller must keep `menu` alive until the menu loop has returned.
pub unsafe fn track_popup(hwnd: HWND, menu: HMENU, anchor: POINT, align: u32) -> u32 {
    track(
        hwnd,
        menu,
        anchor,
        super::Placement::AtPoint(align),
        |_, _, label| glyphs::editing(label),
    )
}

pub(super) unsafe fn track(
    hwnd: HWND,
    menu: HMENU,
    anchor: POINT,
    placement: super::Placement,
    icon: impl Fn(u32, bool, &str) -> Option<Icon>,
) -> u32 {
    let align = match placement {
        super::Placement::AtPoint(flags) => flags,
        super::Placement::BelowToolbar => TPM_RIGHTALIGN,
    };
    let limit_height = |popup: HMENU| {
        if matches!(placement, super::Placement::BelowToolbar) {
            style::fit_below_toolbar(hwnd, popup, anchor);
        }
    };
    let rtl = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYOUTRTL != 0;
    let alignment = if rtl { align | TPM_LAYOUTRTL } else { align };
    let flags = alignment | TPM_RIGHTBUTTON | TPM_RETURNCMD;
    let theme = Theme::for_window(hwnd);
    if !theme.high {
        if let Some((styled, session)) = build(hwnd, menu, anchor, theme, rtl, &icon) {
            if let Some(_subclass) = Subclass::install(hwnd, session.clone()) {
                // Keep item data, fonts and the background brush until the menu
                // loop and every native menu handle have been destroyed.
                limit_height(styled.0);
                let result =
                    TrackPopupMenuEx(styled.0, flags, anchor.x, anchor.y, hwnd, ptr::null());
                drop(styled);
                return result as u32;
            }
            drop(styled);
        }
    }
    limit_height(menu);
    TrackPopupMenuEx(
        menu,
        flags | TPM_NONOTIFY,
        anchor.x,
        anchor.y,
        hwnd,
        ptr::null(),
    ) as u32
}

unsafe fn build(
    hwnd: HWND,
    source: HMENU,
    anchor: POINT,
    theme: Theme,
    rtl: bool,
    icon: &dyn Fn(u32, bool, &str) -> Option<Icon>,
) -> Option<(Popup, Rc<Session>)> {
    let dc = GetDC(hwnd);
    if dc.is_null() {
        return None;
    }
    let result = (|| {
        let mut session = Session {
            style: Style::new(hwnd, dc, anchor, theme, rtl)?,
            items: HashMap::new(),
            menus: HashMap::new(),
        };
        let popup = session.copy_menu(dc, source, icon)?;
        Some((popup, Rc::new(session)))
    })();
    ReleaseDC(hwnd, dc);
    result
}

// Oleacc reads this header through dwItemData; our message handlers only use
// the address as a key into the session's own allocations.
#[repr(C)]
struct Item {
    accessible: MSAAMENUINFO,
    title: Box<[u16]>,
    label_len: usize,
    id: u32,
    menu: HMENU,
    position: u32,
    submenu: bool,
    separator: bool,
    state: u32,
    icon: Option<Icon>,
    mnemonic: Option<u16>,
    width: i32,
    key_width: i32,
    has_submenus: bool,
}

impl Item {
    fn label(&self) -> &[u16] {
        &self.title[..self.label_len]
    }

    fn shortcut(&self) -> &[u16] {
        let end = self.title.len() - 1;
        &self.title[(self.label_len + 1).min(end)..end]
    }

    fn matches_id(&self, id: u32) -> bool {
        self.submenu || self.separator || self.id == id
    }

    fn enabled(&self) -> bool {
        !self.separator && self.state & MFS_DISABLED == 0
    }
}

struct Session {
    style: Style,
    items: HashMap<usize, Box<Item>>,
    menus: HashMap<usize, Vec<usize>>,
}

impl Session {
    unsafe fn copy_menu(
        &mut self,
        dc: HDC,
        source: HMENU,
        icon: &dyn Fn(u32, bool, &str) -> Option<Icon>,
    ) -> Option<Popup> {
        let count = u32::try_from(GetMenuItemCount(source)).ok()?;
        let menu = Popup::new()?;
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND | MIM_STYLE | MIM_MAXHEIGHT,
            hbrBack: self.style.background,
            dwStyle: MNS_NOCHECK,
            cyMax: self.style.max_height,
            ..Default::default()
        };
        if SetMenuInfo(menu.0, &info) == 0 {
            return None;
        }

        let mut keys = Vec::with_capacity(count as usize);
        let mut widest_row = 0;
        let mut has_submenus = false;
        for position in 0..count {
            let mut source_info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STRING | MIIM_STATE | MIIM_FTYPE | MIIM_SUBMENU | MIIM_BITMAP,
                ..Default::default()
            };
            if GetMenuItemInfoW(source, position, 1, &mut source_info) == 0
                || source_info.fType & !MFT_SEPARATOR != 0
                || !source_info.hbmpItem.is_null()
            {
                return None;
            }
            let separator = source_info.fType & MFT_SEPARATOR != 0;
            let mut title = vec![0; source_info.cch as usize + 1].into_boxed_slice();
            if !separator {
                source_info.dwTypeData = title.as_mut_ptr();
                source_info.cch += 1;
                if GetMenuItemInfoW(source, position, 1, &mut source_info) == 0 {
                    return None;
                }
            }
            let child = if source_info.hSubMenu.is_null() {
                None
            } else {
                Some(self.copy_menu(dc, source_info.hSubMenu, icon)?)
            };
            let submenu = child.is_some();
            has_submenus |= submenu;
            let label_len = title
                .iter()
                .position(|&unit| unit == 9)
                .unwrap_or(title.len() - 1);
            let id = if submenu || separator {
                0
            } else {
                source_info.wID
            };
            let row_icon = (!separator)
                .then(|| icon(id, submenu, &String::from_utf16_lossy(&title[..label_len])))
                .flatten();
            let mut item = Box::new(Item {
                accessible: MSAAMENUINFO {
                    dwMSAASignature: MSAA_MENU_SIG as u32,
                    cchWText: (title.len() - 1) as u32,
                    pszWText: if separator {
                        ptr::null_mut()
                    } else {
                        title.as_mut_ptr()
                    },
                },
                mnemonic: mnemonic(&title[..label_len]),
                title,
                label_len,
                menu: menu.0,
                id,
                position,
                submenu,
                separator,
                state: source_info.fState,
                icon: row_icon,
                width: 0,
                key_width: 0,
                has_submenus: false,
            });
            if !separator {
                let label_width = self.style.text_width(dc, item.label(), false);
                item.key_width = self.style.text_width(dc, item.shortcut(), true);
                widest_row = widest_row.max(self.style.content_width(label_width, item.key_width));
            }
            let address = ptr::from_mut(item.as_mut()) as usize;
            let item_info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE
                    | MIIM_STATE
                    | MIIM_ID
                    | MIIM_DATA
                    | if submenu { MIIM_SUBMENU } else { 0 }
                    | if separator { 0 } else { MIIM_STRING },
                fType: source_info.fType | MFT_OWNERDRAW,
                fState: item.state,
                wID: id,
                hSubMenu: child.as_ref().map_or(ptr::null_mut(), |popup| popup.0),
                dwItemData: address,
                dwTypeData: item.accessible.pszWText,
                cch: item.accessible.cchWText,
                ..Default::default()
            };
            if InsertMenuItemW(menu.0, position, 1, &item_info) == 0 {
                return None;
            }
            // USER32 transfers child ownership to the parent only on success.
            if let Some(child) = child {
                std::mem::forget(child);
            }
            keys.push(address);
            self.items.insert(address, item);
        }
        let width = self.style.menu_width(widest_row, has_submenus);
        for key in &keys {
            if let Some(item) = self.items.get_mut(key) {
                item.width = width;
                item.has_submenus = has_submenus;
            }
        }
        self.menus.insert(menu.0 as usize, keys);
        Some(menu)
    }

    unsafe fn menu_char(&self, menu: HMENU, input: u16) -> Option<LRESULT> {
        let keys = self.menus.get(&(menu as usize))?;
        let mut matches = keys
            .iter()
            .filter_map(|key| self.items.get(key))
            .filter(|item| item.enabled() && item.mnemonic == Some(lowercase(input)));
        let Some(first) = matches.next() else {
            return Some(MNC_IGNORE as LRESULT);
        };
        let Some(second) = matches.next() else {
            return Some((first.position | (MNC_EXECUTE << 16)) as LRESULT);
        };
        let mut positions = [first, second].into_iter().chain(matches);
        let highlighted = positions.find(|item| {
            let state = GetMenuState(menu, item.position, MF_BYPOSITION);
            state != u32::MAX && state & MFS_HILITE != 0
        });
        let next = highlighted.and_then(|_| positions.next()).unwrap_or(first);
        Some((next.position | (MNC_SELECT << 16)) as LRESULT)
    }
}

fn lowercase(unit: u16) -> u16 {
    char::from_u32(u32::from(unit))
        .and_then(|c| c.to_lowercase().next())
        .and_then(|c| u16::try_from(u32::from(c)).ok())
        .unwrap_or(unit)
}

fn mnemonic(text: &[u16]) -> Option<u16> {
    let mut chars = text.iter().copied();
    while let Some(unit) = chars.next() {
        if unit == b'&' as u16 {
            let next = chars.next()?;
            if next != b'&' as u16 {
                return Some(lowercase(next));
            }
        }
    }
    None
}

#[derive(Default)]
struct ActiveSessions {
    last_id: usize,
    states: HashMap<usize, Rc<Session>>,
}

thread_local! {
    static ACTIVE: RefCell<ActiveSessions> = RefCell::new(ActiveSessions::default());
}

struct Subclass {
    owner: HWND,
    id: usize,
}

impl Subclass {
    unsafe fn install(owner: HWND, session: Rc<Session>) -> Option<Self> {
        let id = ACTIVE.with_borrow_mut(|active| {
            active.last_id = active.last_id.wrapping_add(1);
            active.states.insert(active.last_id, session);
            active.last_id
        });
        let guard = Self { owner, id };
        (SetWindowSubclass(owner, Some(owner_proc), id, 0) != 0).then_some(guard)
    }
}

impl Drop for Subclass {
    fn drop(&mut self) {
        // If the owner was destroyed in the modal loop, the callback already
        // removed itself. Clearing the map also makes a stale token inert.
        unsafe { RemoveWindowSubclass(self.owner, Some(owner_proc), self.id) };
        let _ = ACTIVE.try_with(|active| active.borrow_mut().states.remove(&self.id));
    }
}

unsafe extern "system" fn owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(owner_proc), id);
        return DefSubclassProc(hwnd, message, wparam, lparam);
    }
    let session = ACTIVE
        .try_with(|active| active.borrow().states.get(&id).cloned())
        .ok()
        .flatten();
    if let Some(session) = session {
        match message {
            WM_MEASUREITEM if wparam == 0 && lparam != 0 => {
                let info = &mut *(lparam as *mut MEASUREITEMSTRUCT);
                if info.CtlType == ODT_MENU {
                    if let Some(item) = session
                        .items
                        .get(&info.itemData)
                        .filter(|row| row.matches_id(info.itemID))
                    {
                        info.itemWidth = item.width as u32;
                        info.itemHeight = session.style.row_height(item) as u32;
                        return 1;
                    }
                }
            }
            WM_DRAWITEM if wparam == 0 && lparam != 0 => {
                let info = &*(lparam as *const DRAWITEMSTRUCT);
                if info.CtlType == ODT_MENU && !info.hDC.is_null() {
                    if let Some(item) = session
                        .items
                        .get(&info.itemData)
                        .filter(|row| row.menu == info.hwndItem && row.matches_id(info.itemID))
                    {
                        session.style.draw(info, item);
                        return 1;
                    }
                }
            }
            WM_MENUCHAR => {
                if let Some(result) = session.menu_char(lparam as HMENU, wparam as u16) {
                    return result;
                }
            }
            _ => {}
        }
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::mnemonic;

    #[test]
    fn mnemonic_skips_escaped_ampersands() {
        let key = |text: &str| mnemonic(&text.encode_utf16().collect::<Vec<_>>());
        assert_eq!(key("A && B"), None);
        assert_eq!(key("A && &Édit"), Some('é' as u16));
        assert_eq!(key("&View"), Some(u16::from(b'v')));
        assert_eq!(key("Trailing &"), None);
    }
}
