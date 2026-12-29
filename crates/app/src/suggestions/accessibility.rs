//! Expose the painted suggestion rows without moving focus out of the address edit.

use super::{activate, select, Popup};
use std::{cell::RefCell, ptr::null_mut, rc::Weak};
use windows::{
    core::{implement, IUnknownImpl, Interface, Result, BOOL, BSTR, GUID, PCWSTR},
    Win32::{
        Foundation::{
            DISP_E_UNKNOWNINTERFACE, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, HWND, S_FALSE,
            WPARAM,
        },
        System::{
            Com::{IDispatch, IDispatch_Impl, ITypeInfo, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO},
            Ole::{DispInvoke, IOleWindow, IOleWindow_Impl},
            Variant::VARIANT,
        },
        UI::Accessibility::{
            CreateStdAccessibleObject, IAccessible, IAccessible_Impl, LresultFromObject,
            NAVDIR_DOWN, NAVDIR_FIRSTCHILD, NAVDIR_LASTCHILD, NAVDIR_NEXT, NAVDIR_PREVIOUS,
            NAVDIR_UP, ROLE_SYSTEM_LIST, ROLE_SYSTEM_LISTITEM, SELFLAG_TAKESELECTION,
        },
    },
};
use windows_sys::Win32::{
    Foundation::{HWND as RawHwnd, LRESULT, POINT},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    UI::{
        Controls::STATE_SYSTEM_INVISIBLE,
        Input::KeyboardAndMouse::GetFocus,
        WindowsAndMessaging::{
            GetClientRect, IsWindowVisible, OBJID_CLIENT, STATE_SYSTEM_SELECTABLE,
            STATE_SYSTEM_SELECTED,
        },
    },
};

pub(super) unsafe fn object(
    hwnd: RawHwnd,
    wparam: usize,
    popup: Weak<RefCell<Popup>>,
) -> Option<LRESULT> {
    let mut raw = null_mut();
    CreateStdAccessibleObject(HWND(hwnd), OBJID_CLIENT, &IAccessible::IID, &mut raw).ok()?;
    if raw.is_null() {
        return None;
    }
    let accessible: IAccessible = SuggestionList {
        hwnd,
        popup,
        native: IAccessible::from_raw(raw),
    }
    .into();
    Some(LresultFromObject(&IAccessible::IID, WPARAM(wparam), &accessible).0)
}

#[implement(IAccessible, IOleWindow, Agile = false)]
struct SuggestionList {
    hwnd: RawHwnd,
    popup: Weak<RefCell<Popup>>,
    native: IAccessible,
}

impl SuggestionList {
    fn read<T>(&self, read: impl FnOnce(&Popup) -> Result<T>) -> Result<T> {
        let data = self.popup.upgrade().ok_or(E_FAIL)?;
        let popup = data.borrow();
        if popup.window != self.hwnd {
            return Err(E_FAIL.into());
        }
        read(&popup)
    }

    fn interact(&self, child: &VARIANT, action: impl FnOnce(&RefCell<Popup>, usize)) -> Result<()> {
        let row = self.read(|popup| {
            if !popup.active
                || unsafe { GetFocus() } != popup.edit
                || unsafe { IsWindowVisible(self.hwnd) } == 0
            {
                return Err(E_FAIL.into());
            }
            row(popup, child)?.ok_or_else(|| E_INVALIDARG.into())
        })?;
        let data = self.popup.upgrade().ok_or(E_FAIL)?;
        action(&data, row);
        Ok(())
    }
}

fn row(popup: &Popup, child: &VARIANT) -> Result<Option<usize>> {
    match i32::try_from(child)? {
        0 => Ok(None),
        id if id > 0 && id as usize <= popup.item_count() => Ok(Some(id as usize - 1)),
        _ => Err(E_INVALIDARG.into()),
    }
}

fn child_id(row: usize) -> VARIANT {
    (row as i32 + 1).into()
}

impl IDispatch_Impl for SuggestionList_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        unsafe { self.native.GetTypeInfoCount() }
    }

    fn GetTypeInfo(&self, index: u32, locale: u32) -> Result<ITypeInfo> {
        unsafe { self.native.GetTypeInfo(index, locale) }
    }

    fn GetIDsOfNames(
        &self,
        interface: *const GUID,
        names: *const PCWSTR,
        count: u32,
        locale: u32,
        ids: *mut i32,
    ) -> Result<()> {
        unsafe {
            self.native
                .GetIDsOfNames(interface, names, count, locale, ids)
        }
    }

    fn Invoke(
        &self,
        member: i32,
        interface: *const GUID,
        locale: u32,
        flags: DISPATCH_FLAGS,
        parameters: *const DISPPARAMS,
        result: *mut VARIANT,
        exception: *mut EXCEPINFO,
        argument_error: *mut u32,
    ) -> Result<()> {
        if *unsafe { interface.as_ref() }.ok_or(E_POINTER)? != GUID::zeroed() {
            return Err(DISP_E_UNKNOWNINTERFACE.into());
        }
        let mut parameters = *unsafe { parameters.as_ref() }.ok_or(E_POINTER)?;
        let target = self.as_interface::<IAccessible>();
        unsafe {
            DispInvoke(
                target.as_raw(),
                &self.GetTypeInfo(0, locale)?,
                member,
                flags.0,
                &mut parameters,
                result,
                exception,
                argument_error,
            )
        }
    }
}

impl IOleWindow_Impl for SuggestionList_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        self.read(|_| Ok(HWND(self.hwnd)))
    }

    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IAccessible_Impl for SuggestionList_Impl {
    fn accParent(&self) -> Result<IDispatch> {
        self.read(|_| unsafe { self.native.accParent() })
    }

    fn accChildCount(&self) -> Result<i32> {
        self.read(|popup| Ok(popup.item_count() as i32))
    }

    fn get_accChild(&self, child: &VARIANT) -> Result<IDispatch> {
        self.read(|popup| {
            row(popup, child)?;
            Err(S_FALSE.into()) // Rows are represented by child IDs.
        })
    }

    fn get_accName(&self, child: &VARIANT) -> Result<BSTR> {
        self.read(|popup| {
            let name = row(popup, child)?
                .map(|row| &*popup.items[row].0)
                .unwrap_or("Address suggestions");
            Ok(name.into())
        })
    }

    fn get_accValue(&self, child: &VARIANT) -> Result<BSTR> {
        self.read(|popup| {
            let row = row(popup, child)?.ok_or(S_FALSE)?;
            Ok(popup.items[row].1.as_str().into())
        })
    }

    fn get_accDescription(&self, _: &VARIANT) -> Result<BSTR> {
        Err(S_FALSE.into())
    }

    fn get_accRole(&self, child: &VARIANT) -> Result<VARIANT> {
        self.read(|popup| {
            let role = if row(popup, child)?.is_some() {
                ROLE_SYSTEM_LISTITEM
            } else {
                ROLE_SYSTEM_LIST
            };
            Ok((role as i32).into())
        })
    }

    fn get_accState(&self, child: &VARIANT) -> Result<VARIANT> {
        self.read(|popup| {
            let mut state = 0;
            if let Some(row) = row(popup, child)? {
                state |= STATE_SYSTEM_SELECTABLE;
                if popup.selected == Some(row) {
                    state |= STATE_SYSTEM_SELECTED;
                }
            }
            if !popup.active || unsafe { IsWindowVisible(self.hwnd) } == 0 {
                state |= STATE_SYSTEM_INVISIBLE;
            }
            Ok((state as i32).into())
        })
    }

    fn get_accHelp(&self, _: &VARIANT) -> Result<BSTR> {
        Err(S_FALSE.into())
    }

    fn get_accHelpTopic(&self, _: *mut BSTR, _: &VARIANT) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }

    fn get_accKeyboardShortcut(&self, _: &VARIANT) -> Result<BSTR> {
        Err(S_FALSE.into())
    }

    fn accFocus(&self) -> Result<VARIANT> {
        // The native EDIT still receives text and keyboard input.
        Ok(VARIANT::default())
    }

    fn accSelection(&self) -> Result<VARIANT> {
        self.read(|popup| {
            Ok(popup
                .selected
                .filter(|_| popup.active)
                .map(child_id)
                .unwrap_or_default())
        })
    }

    fn get_accDefaultAction(&self, child: &VARIANT) -> Result<BSTR> {
        self.read(|popup| {
            row(popup, child)?.ok_or(S_FALSE)?;
            Ok("Open".into())
        })
    }

    fn accSelect(&self, flags: i32, child: &VARIANT) -> Result<()> {
        if flags != SELFLAG_TAKESELECTION as i32 {
            return Err(E_INVALIDARG.into());
        }
        self.interact(child, select)
    }

    fn accLocation(
        &self,
        x: *mut i32,
        y: *mut i32,
        width: *mut i32,
        height: *mut i32,
        child: &VARIANT,
    ) -> Result<()> {
        if [x, y, width, height].iter().any(|p| p.is_null()) {
            return Err(E_POINTER.into());
        }
        let bounds = self.read(|popup| Ok(row(popup, child)?.map(|row| popup.row_bounds(row))))?;
        let Some(bounds) = bounds else {
            return unsafe { self.native.accLocation(x, y, width, height, child) };
        };
        let mut point = POINT {
            x: bounds.left,
            y: bounds.top,
        };
        unsafe {
            if ClientToScreen(self.hwnd, &mut point) == 0 {
                return Err(E_FAIL.into());
            }
            x.write(point.x);
            y.write(point.y);
            width.write(bounds.right - bounds.left);
            height.write(bounds.bottom - bounds.top);
        }
        Ok(())
    }

    fn accNavigate(&self, direction: i32, child: &VARIANT) -> Result<VARIANT> {
        self.read(|popup| {
            let len = popup.item_count();
            let next = match (direction as u32, row(popup, child)?) {
                (NAVDIR_FIRSTCHILD, None) if len > 0 => Some(0),
                (NAVDIR_LASTCHILD, None) => len.checked_sub(1),
                (NAVDIR_DOWN | NAVDIR_NEXT, Some(row)) if row + 1 < len => Some(row + 1),
                (NAVDIR_UP | NAVDIR_PREVIOUS, Some(row)) => row.checked_sub(1),
                _ => None,
            };
            Ok(next.map(child_id).unwrap_or_default())
        })
    }

    fn accHitTest(&self, x: i32, y: i32) -> Result<VARIANT> {
        let mut point = POINT { x, y };
        let mut bounds = Default::default();
        if unsafe {
            IsWindowVisible(self.hwnd) == 0
                || ScreenToClient(self.hwnd, &mut point) == 0
                || GetClientRect(self.hwnd, &mut bounds) == 0
                || point.x < bounds.left
                || point.x >= bounds.right
                || point.y < bounds.top
                || point.y >= bounds.bottom
        } {
            return Ok(VARIANT::default());
        }
        self.read(|popup| {
            if !popup.active {
                return Ok(VARIANT::default());
            }
            Ok(popup
                .hit_point(point.x, point.y)
                .map_or_else(|| 0i32.into(), child_id))
        })
    }

    fn accDoDefaultAction(&self, child: &VARIANT) -> Result<()> {
        self.interact(child, |data, row| {
            activate(data, row);
        })
    }

    fn put_accName(&self, _: &VARIANT, _: &BSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn put_accValue(&self, _: &VARIANT, _: &BSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}
