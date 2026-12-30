//! MSAA client container with lightweight children from the live hit layout.

use super::super::{
    control_label, host,
    keyboard::{activate, layout_controls, Control, Target},
    label, page_title, same_rect, site_cue_changed, Host, Snapshot,
};
use crate::{queue, Msg};
use model::{shortcuts, Action, Group, Tab};
use std::{
    cell::{Cell, OnceCell},
    ptr::null_mut,
    rc::Rc,
};
use ui::TabDormancy;
use windows::{
    core::{implement, IUnknownImpl, Interface, Result, BOOL, BSTR, GUID, HRESULT, PCWSTR},
    Win32::{
        Foundation::{
            DISP_E_BADINDEX, DISP_E_UNKNOWNINTERFACE, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER,
            HWND, MAX_PATH, S_FALSE, S_OK,
        },
        System::{
            Com::{IDispatch, IDispatch_Impl, ITypeInfo, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO},
            Ole::{
                DispInvoke, IEnumVARIANT, IEnumVARIANT_Impl, IOleWindow, IOleWindow_Impl,
                LoadTypeLibEx, REGKIND_NONE,
            },
            Variant::VARIANT,
        },
        UI::Accessibility::{
            AccessibleChildren, CreateStdAccessibleObject, IAccessible, IAccessible_Impl,
            LresultFromObject, NAVDIR_DOWN, NAVDIR_FIRSTCHILD, NAVDIR_LASTCHILD, NAVDIR_LEFT,
            NAVDIR_NEXT, NAVDIR_PREVIOUS, NAVDIR_RIGHT, NAVDIR_UP, ROLE_SYSTEM_BUTTONMENU,
            ROLE_SYSTEM_LINK, ROLE_SYSTEM_PAGETAB, ROLE_SYSTEM_PUSHBUTTON, SELFLAG_TAKEFOCUS,
            SELFLAG_TAKESELECTION, STATE_SYSTEM_HASPOPUP,
        },
    },
};
use windows_sys::Win32::{
    Foundation::{HWND as RawHwnd, LRESULT, POINT, WPARAM},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::SystemInformation::GetSystemDirectoryW,
    UI::{
        Accessibility::{IsWinEventHookInstalled, NotifyWinEvent},
        Controls::{STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_PRESSED, STATE_SYSTEM_UNAVAILABLE},
        Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled},
        WindowsAndMessaging::{
            EVENT_OBJECT_ACCELERATORCHANGE, EVENT_OBJECT_DEFACTIONCHANGE,
            EVENT_OBJECT_DESCRIPTIONCHANGE, EVENT_OBJECT_FOCUS, EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_REORDER, EVENT_OBJECT_SELECTION,
            EVENT_OBJECT_SELECTIONWITHIN, EVENT_OBJECT_STATECHANGE, OBJID_CLIENT,
            STATE_SYSTEM_BUSY, STATE_SYSTEM_COLLAPSED, STATE_SYSTEM_EXPANDED, STATE_SYSTEM_FOCUSED,
            STATE_SYSTEM_SELECTABLE, STATE_SYSTEM_SELECTED,
        },
    },
};

fn controls(view: &Snapshot) -> impl Iterator<Item = Control> + '_ {
    // The native EDIT provides its own accessible object.
    layout_controls(&view.layout, view.settings.vertical).filter(|c| !c.target.address())
}

fn focused_index(view: &Snapshot, focused: Option<Target>) -> Option<usize> {
    let target = focused?;
    controls(view).position(|control| control.target == target)
}

fn tab_index(view: &Snapshot, tab: u64) -> Option<usize> {
    controls(view).position(|control| control.target.tab() == Some(tab))
}

fn tab(view: &Snapshot, id: u64) -> Option<&Tab> {
    view.window.tabs.iter().find(|tab| tab.id == id)
}

fn group(view: &Snapshot, id: u64) -> Option<&Group> {
    view.window.groups.iter().find(|group| group.id == id)
}

fn tab_status(view: &Snapshot, tab: &Tab) -> [Option<&'static str>; 3] {
    let lifecycle = if tab.failed {
        Some("Page failed to load")
    } else {
        TabDormancy::of(tab).map(TabDormancy::description)
    };
    let audio = if tab.muted {
        Some("Muted")
    } else if view.site_muted_tabs.contains(&tab.id) {
        Some("Muted by site")
    } else {
        tab.audio.then_some("Audio playing")
    };
    [tab.pinned.then_some("Pinned"), lifecycle, audio]
}

fn site_description_changed(previous: &Snapshot, current: &Snapshot) -> bool {
    let before = previous.window.active_tab();
    let after = current.window.active_tab();
    if let Some((before, after)) = before.zip(after) {
        if !site_cue_changed(before, after) {
            return false;
        }
    } else if before.is_none() && after.is_none() {
        return false;
    }
    ui::site_tooltip(before) != ui::site_tooltip(after)
}

fn search_tabs_description(view: &Snapshot) -> BSTR {
    match view.layout.hidden_tab_count() {
        0 => "Search open tabs by name, address, or workspace.".into(),
        1 => "1 tab is outside the visible strip.".into(),
        count => format!("{count} tabs are outside the visible strip.").into(),
    }
}

fn spatial_neighbor(view: &Snapshot, from: Control, direction: u32) -> Option<usize> {
    let center = |control: Control| {
        let r = control.bounds;
        (
            i64::from(r.left) + i64::from(r.right),
            i64::from(r.top) + i64::from(r.bottom),
        )
    };
    let (x, y) = center(from);
    controls(view)
        .enumerate()
        .filter_map(|(index, control)| {
            let (cx, cy) = center(control);
            let (forward, across) = match direction {
                NAVDIR_UP => (y - cy, cx - x),
                NAVDIR_DOWN => (cy - y, cx - x),
                NAVDIR_LEFT => (x - cx, cy - y),
                NAVDIR_RIGHT => (cx - x, cy - y),
                _ => return None,
            };
            (forward > 0).then_some((forward + 2 * across.abs(), index))
        })
        .min()
        .map(|(_, index)| index)
}

unsafe fn standard(hwnd: RawHwnd) -> Result<IAccessible> {
    let mut raw = null_mut();
    CreateStdAccessibleObject(HWND(hwnd), OBJID_CLIENT, &IAccessible::IID, &mut raw)?;
    if raw.is_null() {
        return Err(E_NOTIMPL.into());
    }
    Ok(IAccessible::from_raw(raw))
}

pub(in crate::frame) unsafe fn object(
    hwnd: RawHwnd,
    state: &Rc<Host>,
    wp: WPARAM,
) -> Option<LRESULT> {
    let client: IAccessible = Client {
        hwnd,
        host: Rc::downgrade(state),
        native: standard(hwnd).ok()?,
        type_info: OnceCell::new(),
        child_cursor: Cell::new(0),
    }
    .into();
    Some(
        LresultFromObject(
            &IAccessible::IID,
            windows::Win32::Foundation::WPARAM(wp),
            &client,
        )
        .0,
    )
}

pub(in crate::frame) unsafe fn layout_changed(
    hwnd: RawHwnd,
    previous: &Snapshot,
    current: &Snapshot,
    old_focus: Option<Target>,
    focus: Option<Target>,
) {
    let reordered = !controls(previous)
        .map(|c| c.target)
        .eq(controls(current).map(|c| c.target));
    if reordered {
        NotifyWinEvent(EVENT_OBJECT_REORDER, hwnd, OBJID_CLIENT, 0);
    } else if IsWinEventHookInstalled(EVENT_OBJECT_LOCATIONCHANGE) != 0 {
        // Reordering invalidates cached child IDs. With stable IDs, tell clients
        // which painted controls changed bounds relative to the frame.
        locations_changed(hwnd, previous, current);
    }
    let old_index = focused_index(previous, old_focus);
    let new_index = focused_index(current, focus);
    if old_focus != focus || old_index != new_index {
        focus_changed(hwnd, current, focus);
    }
    if previous.window.active == current.window.active && !reordered {
        return;
    }
    let previous_selection = tab_index(previous, previous.window.active);
    let selection = tab_index(current, current.window.active);
    if previous.window.active == current.window.active
        && previous_selection.is_some() == selection.is_some()
    {
        return;
    }
    let Ok(native) = standard(hwnd).and_then(|native| native.accChildCount()) else {
        return;
    };
    if previous.window.active != current.window.active {
        if let Some(index) = tab_index(current, previous.window.active) {
            NotifyWinEvent(
                EVENT_OBJECT_STATECHANGE,
                hwnd,
                OBJID_CLIENT,
                native + index as i32 + 1,
            );
        }
    }
    if let Some(index) = selection {
        NotifyWinEvent(
            EVENT_OBJECT_SELECTION,
            hwnd,
            OBJID_CLIENT,
            native + index as i32 + 1,
        );
    } else if previous_selection.is_some() {
        NotifyWinEvent(EVENT_OBJECT_SELECTIONWITHIN, hwnd, OBJID_CLIENT, 0);
    }
}

unsafe fn locations_changed(hwnd: RawHwnd, previous: &Snapshot, current: &Snapshot) {
    let mut moved = controls(previous)
        .zip(controls(current))
        .enumerate()
        .filter(|(_, (old, new))| !same_rect(old.bounds, new.bounds))
        .peekable();
    if moved.peek().is_none() {
        return;
    }
    let Ok(native) = standard(hwnd).and_then(|native| native.accChildCount()) else {
        return;
    };
    for (index, _) in moved {
        NotifyWinEvent(
            EVENT_OBJECT_LOCATIONCHANGE,
            hwnd,
            OBJID_CLIENT,
            native + index as i32 + 1,
        );
    }
}

pub(in crate::frame) unsafe fn focus_changed(
    hwnd: RawHwnd,
    view: &Snapshot,
    focused: Option<Target>,
) {
    if GetFocus() != hwnd {
        return;
    }
    let child = match focused_index(view, focused) {
        Some(index) => match standard(hwnd).and_then(|native| native.accChildCount()) {
            Ok(count) => count + index as i32 + 1,
            Err(_) => return,
        },
        None => 0,
    };
    NotifyWinEvent(EVENT_OBJECT_FOCUS, hwnd, OBJID_CLIENT, child);
}

pub(in crate::frame) unsafe fn properties_changed(
    hwnd: RawHwnd,
    previous: &Snapshot,
    current: &Snapshot,
) {
    let names = IsWinEventHookInstalled(EVENT_OBJECT_NAMECHANGE) != 0;
    let states = IsWinEventHookInstalled(EVENT_OBJECT_STATECHANGE) != 0;
    let descriptions = IsWinEventHookInstalled(EVENT_OBJECT_DESCRIPTIONCHANGE) != 0;
    let accelerators = !Rc::ptr_eq(&previous.settings, &current.settings)
        && previous.settings.shortcuts != current.settings.shortcuts
        && IsWinEventHookInstalled(EVENT_OBJECT_ACCELERATORCHANGE) != 0;
    let split_changed = previous.window.split.is_some() != current.window.split.is_some();
    let groups_changed = previous.window.groups != current.window.groups;
    let vertical_changed = previous.settings.vertical != current.settings.vertical;
    let sidebar_changed = previous.settings.collapsed != current.settings.collapsed;
    let default_actions = (split_changed || groups_changed || vertical_changed || sidebar_changed)
        && IsWinEventHookInstalled(EVENT_OBJECT_DEFACTIONCHANGE) != 0;
    if !names && !states && !descriptions && !default_actions && !accelerators {
        return;
    }
    let mut native_count = None;
    let mut notify = |index, event| {
        let count = native_count.get_or_insert_with(|| {
            standard(hwnd)
                .and_then(|native| native.accChildCount())
                .ok()
        });
        if let Some(count) = *count {
            NotifyWinEvent(event, hwnd, OBJID_CLIENT, count + index as i32 + 1);
        }
    };
    let tabs = if names || states || descriptions {
        current.window.tabs.as_slice()
    } else {
        &[]
    };
    for (index, new) in tabs.iter().enumerate() {
        let old = previous
            .window
            .tabs
            .get(index)
            .filter(|old| old.id == new.id)
            .or_else(|| tab(previous, new.id));
        let Some(old) = old else {
            continue;
        };
        let name_changed = names
            && (old.title != new.title || old.url != new.url)
            && page_title(old) != page_title(new);
        let busy_changed = states && old.loading != new.loading;
        let description_changed =
            descriptions && tab_status(previous, old) != tab_status(current, new);
        if !name_changed && !busy_changed && !description_changed {
            continue;
        }
        for (index, control) in controls(current).enumerate() {
            if control.target.tab() == Some(new.id) {
                if busy_changed {
                    notify(index, EVENT_OBJECT_STATECHANGE);
                }
                if description_changed {
                    notify(index, EVENT_OBJECT_DESCRIPTIONCHANGE);
                }
            }
            if name_changed
                && matches!(control.target.action, Action::Select(id) | Action::Close(id) if id == new.id)
            {
                notify(index, EVENT_OBJECT_NAMECHANGE);
            }
        }
    }
    let site_changed = descriptions && site_description_changed(previous, current);
    let search_tabs_changed =
        descriptions && previous.layout.hidden_tab_count() != current.layout.hidden_tab_count();
    if groups_changed
        || split_changed
        || vertical_changed
        || sidebar_changed
        || site_changed
        || search_tabs_changed
        || accelerators
    {
        for (index, control) in controls(current).enumerate() {
            let action = control.target.action;
            if accelerators
                && shortcuts::display(action, &previous.settings)
                    != shortcuts::display(action, &current.settings)
            {
                notify(index, EVENT_OBJECT_ACCELERATORCHANGE);
            }
            let button_changed = match action {
                Action::Split => split_changed,
                Action::Vertical => vertical_changed,
                Action::CollapseSidebar => sidebar_changed,
                _ => false,
            };
            if button_changed {
                if states {
                    notify(index, EVENT_OBJECT_STATECHANGE);
                }
                if default_actions {
                    notify(index, EVENT_OBJECT_DEFACTIONCHANGE);
                }
            }
            match action {
                Action::SiteInfo if site_changed => {
                    notify(index, EVENT_OBJECT_DESCRIPTIONCHANGE);
                }
                Action::SearchTabs if search_tabs_changed => {
                    notify(index, EVENT_OBJECT_DESCRIPTIONCHANGE);
                }
                Action::ToggleGroup(id) if groups_changed => {
                    if let Some((old, new)) = group(previous, id).zip(group(current, id)) {
                        if old.collapsed != new.collapsed {
                            if states {
                                notify(index, EVENT_OBJECT_STATECHANGE);
                            }
                            if default_actions {
                                notify(index, EVENT_OBJECT_DEFACTIONCHANGE);
                            }
                        }
                        if names && old.name != new.name {
                            notify(index, EVENT_OBJECT_NAMECHANGE);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[implement(IAccessible, IOleWindow, IEnumVARIANT, Agile = false)]
struct Client {
    hwnd: RawHwnd,
    host: std::rc::Weak<Host>,
    native: IAccessible,
    type_info: OnceCell<ITypeInfo>,
    child_cursor: Cell<u32>,
}

type PaintedChild = (Rc<Host>, Rc<Snapshot>, Control);

impl Client {
    fn live(&self) -> Result<(Rc<Host>, Rc<Snapshot>)> {
        let state = self.host.upgrade().ok_or(E_NOTIMPL)?;
        let current = host(self.hwnd).filter(|current| Rc::ptr_eq(current, &state));
        if current.is_none() {
            return Err(E_NOTIMPL.into());
        }
        let view = state.view.borrow().clone().ok_or(E_NOTIMPL)?;
        Ok((state, view))
    }

    fn painted(&self, child: &VARIANT) -> Result<Option<PaintedChild>> {
        let (state, view) = self.live()?;
        let child = i32::try_from(child)?;
        let native = unsafe { self.native.accChildCount()? };
        if (0..=native).contains(&child) {
            return Ok(None);
        }
        if child <= native {
            return Err(E_INVALIDARG.into());
        }
        let control = controls(&view)
            .nth((child - native - 1) as usize)
            .ok_or(E_INVALIDARG)?;
        Ok(Some((state, view, control)))
    }

    fn id(&self, index: usize) -> Result<VARIANT> {
        Ok((unsafe { self.native.accChildCount()? } + index as i32 + 1).into())
    }

    fn child_counts(&self) -> Result<(u32, u32)> {
        let (_, view) = self.live()?;
        let native = unsafe { self.native.accChildCount()? };
        let painted = i32::try_from(controls(&view).count()).map_err(|_| E_FAIL)?;
        let total = native.checked_add(painted).ok_or(E_FAIL)?;
        if native < 0 {
            return Err(E_FAIL.into());
        }
        Ok((native as u32, total as u32))
    }

    fn dispatch_type(&self) -> Result<ITypeInfo> {
        if let Some(info) = self.type_info.get() {
            return Ok(info.clone());
        }
        // Resolve the inbox MSAA type library without a DLL search or registration writes.
        const MODULE: &[u8] = b"\\oleacc.dll\0";
        let mut path = [0; MAX_PATH as usize];
        let len = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
        if len == 0 {
            return Err(windows::core::Error::from_win32());
        }
        let suffix = path
            .get_mut(len..len.saturating_add(MODULE.len()))
            .ok_or(E_FAIL)?;
        for (slot, byte) in suffix.iter_mut().zip(MODULE) {
            *slot = u16::from(*byte);
        }
        let library = unsafe { LoadTypeLibEx(PCWSTR(path.as_ptr()), REGKIND_NONE)? };
        let info = unsafe { library.GetTypeInfoOfGuid(&IAccessible::IID)? };
        let _ = self.type_info.set(info.clone());
        Ok(info)
    }
}

fn name(view: &Snapshot, target: Target) -> String {
    match target.action {
        Action::Select(id) | Action::Close(id) => {
            let title = tab(view, id).map_or_else(|| "Tab".into(), page_title);
            if matches!(target.action, Action::Close(_)) {
                format!("Close {title}")
            } else if target.tab().is_none() {
                format!("Activate pane for {title}")
            } else {
                title
            }
        }
        Action::Quick(index) => ui::home::site(index)
            .map_or("Quick link", |(title, _)| title)
            .into(),
        Action::ToggleGroup(id) => group(view, id)
            .map(|group| format!("{} group", label(&group.name)))
            .unwrap_or_else(|| "Tab group".into()),
        Action::Split => "Split view".into(),
        Action::SiteInfo => "Site information".into(),
        Action::Vertical => "Vertical tabs".into(),
        Action::CollapseSidebar => "Keep tab sidebar collapsed".into(),
        Action::FocusAddress => "Search or enter URL".into(),
        Action::Import => "Import from Chrome or Edge".into(),
        action => control_label(action, view).map_or_else(|| format!("{action:?}"), str::to_owned),
    }
}

fn control_state(view: &Snapshot, action: Action) -> u32 {
    match action {
        Action::ToggleGroup(id) => group(view, id).map_or(0, |group| {
            if group.collapsed {
                STATE_SYSTEM_COLLAPSED
            } else {
                STATE_SYSTEM_EXPANDED
            }
        }),
        // Small windows may force a narrow sidebar independently of this preference.
        Action::CollapseSidebar if view.settings.collapsed => STATE_SYSTEM_PRESSED,
        Action::Vertical if view.settings.vertical => STATE_SYSTEM_PRESSED,
        Action::Split if view.window.split.is_some() => STATE_SYSTEM_PRESSED,
        Action::Menu | Action::Profiles => STATE_SYSTEM_HASPOPUP,
        _ => 0,
    }
}

fn default_action(view: &Snapshot, target: Target) -> &'static str {
    match target.action {
        Action::Select(_) if target.tab().is_some() => "Switch",
        Action::Select(_) => "Activate pane",
        Action::Quick(_)
        | Action::Menu
        | Action::Profiles
        | Action::SearchTabs
        | Action::SiteInfo => "Open",
        Action::Split if view.window.split.is_some() => "Exit split view",
        Action::Split => "Enter split view",
        Action::Vertical if view.settings.vertical => "Use horizontal tabs",
        Action::Vertical => "Use vertical tabs",
        Action::CollapseSidebar if view.settings.collapsed => "Allow sidebar to expand",
        Action::CollapseSidebar => "Keep sidebar collapsed",
        Action::ToggleGroup(id) if group(view, id).is_some_and(|g| g.collapsed) => "Expand",
        Action::ToggleGroup(_) => "Collapse",
        _ => "Press",
    }
}

impl IDispatch_Impl for Client_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(u32::from(self.dispatch_type().is_ok()))
    }

    fn GetTypeInfo(&self, index: u32, _: u32) -> Result<ITypeInfo> {
        if index != 0 {
            return Err(DISP_E_BADINDEX.into());
        }
        self.dispatch_type()
    }

    fn GetIDsOfNames(
        &self,
        interface: *const GUID,
        names: *const PCWSTR,
        count: u32,
        _: u32,
        ids: *mut i32,
    ) -> Result<()> {
        if *unsafe { interface.as_ref() }.ok_or(E_POINTER)? != GUID::zeroed() {
            return Err(DISP_E_UNKNOWNINTERFACE.into());
        }
        if names.is_null() || ids.is_null() {
            return Err(E_POINTER.into());
        }
        if count == 0 {
            return Err(E_INVALIDARG.into());
        }
        unsafe { self.dispatch_type()?.GetIDsOfNames(names, count, ids) }
    }

    fn Invoke(
        &self,
        member: i32,
        interface: *const GUID,
        _: u32,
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
        // Invoke against the real client vtable so late-bound calls can reach painted children.
        unsafe {
            DispInvoke(
                target.as_raw(),
                &self.dispatch_type()?,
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

impl IOleWindow_Impl for Client_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        self.live()?;
        Ok(HWND(self.hwnd))
    }

    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IEnumVARIANT_Impl for Client_Impl {
    fn Next(&self, requested: u32, values: *mut VARIANT, fetched: *mut u32) -> HRESULT {
        if fetched.is_null() && requested != 1 {
            return E_POINTER;
        }
        if !fetched.is_null() {
            unsafe { fetched.write(0) };
        }
        if requested == 0 {
            return S_OK;
        }
        if values.is_null() {
            return E_POINTER;
        }
        let (native, total) = match self.child_counts() {
            Ok(counts) => counts,
            Err(error) => return error.code(),
        };
        let start = self.child_cursor.get().min(total);
        let count = requested.min(total - start);
        let native_count = count.min(native.saturating_sub(start));
        if native_count > 0 {
            let mut children = vec![VARIANT::default(); native_count as usize];
            if let Err(error) = self.native_children(start as i32, &mut children) {
                return error.code();
            }
            for (offset, child) in children.into_iter().enumerate() {
                unsafe { values.add(offset).write(child) };
            }
        }
        for offset in native_count..count {
            let id = (start + offset + 1) as i32;
            unsafe { values.add(offset as usize).write(id.into()) };
        }
        self.child_cursor.set(start + count);
        if !fetched.is_null() {
            unsafe { fetched.write(count) };
        }
        if count == requested {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, requested: u32) -> HRESULT {
        let (_, total) = match self.child_counts() {
            Ok(counts) => counts,
            Err(error) => return error.code(),
        };
        let start = self.child_cursor.get().min(total);
        let skipped = requested.min(total - start);
        self.child_cursor.set(start + skipped);
        if skipped == requested {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Reset(&self) -> Result<()> {
        self.child_cursor.set(0);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumVARIANT> {
        self.live()?;
        Ok(Client {
            hwnd: self.hwnd,
            host: self.host.clone(),
            native: self.native.clone(),
            type_info: self.type_info.clone(),
            child_cursor: Cell::new(self.child_cursor.get()),
        }
        .into())
    }
}

impl IAccessible_Impl for Client_Impl {
    fn accParent(&self) -> Result<IDispatch> {
        self.live()?;
        unsafe { self.native.accParent() }
    }

    fn accChildCount(&self) -> Result<i32> {
        self.child_counts().map(|(_, total)| total as i32)
    }

    fn get_accChild(&self, child: &VARIANT) -> Result<IDispatch> {
        if self.painted(child)?.is_some() {
            return Err(S_FALSE.into());
        }
        let id = i32::try_from(child)?;
        if id == 0 {
            return unsafe { self.native.get_accChild(child) };
        }
        IDispatch::try_from(&self.native_child(id)?)
    }

    fn get_accName(&self, child: &VARIANT) -> Result<BSTR> {
        if let Some((_, view, control)) = self.painted(child)? {
            return Ok(name(&view, control.target).into());
        }
        unsafe { self.native.get_accName(child) }
    }

    fn get_accRole(&self, child: &VARIANT) -> Result<VARIANT> {
        if let Some((_, _, control)) = self.painted(child)? {
            let role = match control.target.action {
                Action::Select(_) if control.target.tab().is_some() => ROLE_SYSTEM_PAGETAB,
                Action::Quick(_) => ROLE_SYSTEM_LINK,
                Action::Menu | Action::Profiles => ROLE_SYSTEM_BUTTONMENU,
                _ => ROLE_SYSTEM_PUSHBUTTON,
            };
            return Ok((role as i32).into());
        }
        unsafe { self.native.get_accRole(child) }
    }

    fn get_accState(&self, child: &VARIANT) -> Result<VARIANT> {
        if let Some((host, view, control)) = self.painted(child)? {
            let enabled = unsafe { IsWindowEnabled(self.hwnd) } != 0;
            let mut state = if enabled {
                STATE_SYSTEM_FOCUSABLE
            } else {
                STATE_SYSTEM_UNAVAILABLE
            };
            if unsafe { host.keyboard.focused_target(self.hwnd) } == Some(control.target) {
                state |= STATE_SYSTEM_FOCUSED;
            }
            if let Some(id) = control.target.tab() {
                if enabled {
                    state |= STATE_SYSTEM_SELECTABLE;
                }
                if view.window.active == id {
                    state |= STATE_SYSTEM_SELECTED;
                }
                if tab(&view, id).is_some_and(|tab| tab.loading) {
                    state |= STATE_SYSTEM_BUSY;
                }
            } else {
                state |= control_state(&view, control.target.action);
            }
            return Ok((state as i32).into());
        }
        let state = unsafe { self.native.get_accState(child)? };
        if i32::try_from(child)? == 0 {
            let (host, view) = self.live()?;
            let focused = unsafe { host.keyboard.focused_target(self.hwnd) };
            if focused_index(&view, focused).is_some() {
                return Ok((i32::try_from(&state)? & !(STATE_SYSTEM_FOCUSED as i32)).into());
            }
        }
        Ok(state)
    }

    fn get_accValue(&self, child: &VARIANT) -> Result<BSTR> {
        if self.painted(child)?.is_some() {
            return Err(S_FALSE.into());
        }
        unsafe { self.native.get_accValue(child) }
    }
    fn get_accDescription(&self, child: &VARIANT) -> Result<BSTR> {
        if let Some((_, view, control)) = self.painted(child)? {
            if control.target.action == Action::SiteInfo {
                return Ok(ui::site_tooltip(view.window.active_tab()).into());
            }
            if control.target.action == Action::SearchTabs {
                return Ok(search_tabs_description(&view));
            }
            let tab = control
                .target
                .tab()
                .and_then(|id| tab(&view, id))
                .ok_or(S_FALSE)?;
            let mut statuses = tab_status(&view, tab).into_iter().flatten();
            let first = statuses.next().ok_or(S_FALSE)?;
            let Some(second) = statuses.next() else {
                return Ok(first.into());
            };
            let mut description = format!("{first}, {second}");
            if let Some(third) = statuses.next() {
                description.push_str(", ");
                description.push_str(third);
            }
            return Ok(description.into());
        }
        unsafe { self.native.get_accDescription(child) }
    }
    fn get_accHelp(&self, child: &VARIANT) -> Result<BSTR> {
        if self.painted(child)?.is_some() {
            return Err(S_FALSE.into());
        }
        unsafe { self.native.get_accHelp(child) }
    }
    fn get_accHelpTopic(&self, help: *mut BSTR, child: &VARIANT) -> Result<i32> {
        if self.painted(child)?.is_some() || help.is_null() {
            return Err(E_NOTIMPL.into());
        }
        unsafe { self.native.get_accHelpTopic(help, child) }
    }
    fn get_accKeyboardShortcut(&self, child: &VARIANT) -> Result<BSTR> {
        if let Some((_, view, control)) = self.painted(child)? {
            return shortcuts::display(control.target.action, &view.settings)
                .map(BSTR::from)
                .ok_or_else(|| S_FALSE.into());
        }
        unsafe { self.native.get_accKeyboardShortcut(child) }
    }
    fn get_accDefaultAction(&self, child: &VARIANT) -> Result<BSTR> {
        if let Some((_, view, control)) = self.painted(child)? {
            return Ok(default_action(&view, control.target).into());
        }
        unsafe { self.native.get_accDefaultAction(child) }
    }

    fn accFocus(&self) -> Result<VARIANT> {
        let (host, view) = self.live()?;
        let focused = unsafe { host.keyboard.focused_target(self.hwnd) };
        if let Some(index) = focused_index(&view, focused) {
            return self.id(index);
        }
        unsafe { self.native.accFocus() }
    }

    fn accSelection(&self) -> Result<VARIANT> {
        let (_, view) = self.live()?;
        if let Some(index) = tab_index(&view, view.window.active) {
            return self.id(index);
        }
        unsafe { self.native.accSelection() }
    }

    fn accSelect(&self, flags: i32, child: &VARIANT) -> Result<()> {
        if let Some((host, view, control)) = self.painted(child)? {
            let flags = flags as u32;
            let select = flags & SELFLAG_TAKESELECTION != 0;
            if flags == 0
                || flags & !(SELFLAG_TAKEFOCUS | SELFLAG_TAKESELECTION) != 0
                || select && control.target.tab().is_none()
            {
                return Err(E_INVALIDARG.into());
            }
            if unsafe { IsWindowEnabled(self.hwnd) } == 0
                || flags & SELFLAG_TAKEFOCUS != 0
                    && !unsafe { host.keyboard.focus_control(self.hwnd, &view, control) }
            {
                return Err(E_FAIL.into());
            }
            if let Some(tab) = control
                .target
                .tab()
                .filter(|&tab| select && tab != view.window.active)
            {
                // MSAA asks for selection separately from keyboard focus.
                queue(Msg::AccessibilitySelect(view.window.id, tab));
            }
            return Ok(());
        }
        unsafe { self.native.accSelect(flags, child) }
    }

    fn accDoDefaultAction(&self, child: &VARIANT) -> Result<()> {
        if let Some((host, view, control)) = self.painted(child)? {
            if unsafe { IsWindowEnabled(self.hwnd) } == 0 {
                return Err(E_FAIL.into());
            }
            let retain_focus =
                unsafe { host.keyboard.focused_target(self.hwnd) } == Some(control.target);
            activate(&view, control, retain_focus);
            return Ok(());
        }
        unsafe { self.native.accDoDefaultAction(child) }
    }

    fn accLocation(
        &self,
        x: *mut i32,
        y: *mut i32,
        w: *mut i32,
        h: *mut i32,
        child: &VARIANT,
    ) -> Result<()> {
        if [x, y, w, h].iter().any(|p| p.is_null()) {
            return Err(E_INVALIDARG.into());
        }
        if let Some((_, _, control)) = self.painted(child)? {
            let r = control.bounds;
            let mut p = POINT {
                x: r.left,
                y: r.top,
            };
            if unsafe { ClientToScreen(self.hwnd, &mut p) } == 0 {
                return Err(E_NOTIMPL.into());
            }
            unsafe {
                x.write(p.x);
                y.write(p.y);
                w.write(r.right - r.left);
                h.write(r.bottom - r.top);
            }
            return Ok(());
        }
        unsafe { self.native.accLocation(x, y, w, h, child) }
    }

    fn accHitTest(&self, x: i32, y: i32) -> Result<VARIANT> {
        let (_, view) = self.live()?;
        let mut p = POINT { x, y };
        if unsafe { ScreenToClient(self.hwnd, &mut p) } != 0 {
            if let Some(index) = controls(&view).position(|control| {
                let r = control.bounds;
                p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
            }) {
                return self.id(index);
            }
        }
        unsafe { self.native.accHitTest(x, y) }
    }

    fn accNavigate(&self, direction: i32, child: &VARIANT) -> Result<VARIANT> {
        let (_, view) = self.live()?;
        let id = i32::try_from(child)?;
        let native = unsafe { self.native.accChildCount()? };
        let count = native + controls(&view).count() as i32;
        if !(0..=count).contains(&id) {
            return Err(E_INVALIDARG.into());
        }
        let navigation = direction as u32;
        let next = match navigation {
            NAVDIR_FIRSTCHILD if id == 0 && count > 0 => Some(1),
            NAVDIR_LASTCHILD if id == 0 && count > 0 => Some(count),
            NAVDIR_NEXT if id > 0 && id >= native && id < count => Some(id + 1),
            NAVDIR_PREVIOUS if id > native && id > 1 => Some(id - 1),
            NAVDIR_UP | NAVDIR_DOWN | NAVDIR_LEFT | NAVDIR_RIGHT if id > native => controls(&view)
                .nth((id - native - 1) as usize)
                .and_then(|from| spatial_neighbor(&view, from, navigation))
                .map(|index| native + index as i32 + 1),
            _ => None,
        };
        if let Some(next) = next {
            if next <= native {
                return self.native_child(next);
            }
            return Ok(next.into());
        }
        if id > native {
            return Ok(VARIANT::default());
        }
        unsafe { self.native.accNavigate(direction, child) }
    }

    fn put_accName(&self, _: &VARIANT, _: &BSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn put_accValue(&self, _: &VARIANT, _: &BSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl Client {
    fn native_children(&self, start: i32, children: &mut [VARIANT]) -> Result<()> {
        // The default client exposes child HWNDs through enumeration, even when
        // its get_accChild rejects an integer ID for those windows.
        let mut fetched = 0;
        unsafe { AccessibleChildren(&self.native, start, children, &mut fetched)? };
        if fetched != children.len() as i32 {
            return Err(E_FAIL.into());
        }
        Ok(())
    }

    fn native_child(&self, id: i32) -> Result<VARIANT> {
        let mut child = VARIANT::default();
        self.native_children(id - 1, std::slice::from_mut(&mut child))?;
        Ok(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painted_name_is_stable_when_shortcut_changes() {
        let mut session = model::Session::default();
        session.new_window(String::new());
        let window = &session.windows[0];
        let mut settings = model::Settings::default();
        let geometry = (1440, 900, 96, false);
        let before = Snapshot::new(window, &settings, geometry, None);
        let button = controls(&before)
            .find(|control| control.target.action == Action::NewTab)
            .unwrap()
            .target;
        assert_eq!(name(&before, button), "New tab");
        assert_eq!(
            shortcuts::display(button.action, &before.settings).as_deref(),
            Some("Ctrl+T")
        );

        settings.shortcuts.insert("NewTab".into(), "Ctrl+B".into());
        let after = Snapshot::new(window, &settings, geometry, Some(&before));
        assert_eq!(name(&after, button), "New tab");
        assert_eq!(
            shortcuts::display(button.action, &after.settings).as_deref(),
            Some("Ctrl+B")
        );
    }

    #[test]
    fn site_details_change_with_connection_cue() {
        let mut session = model::Session::default();
        session.new_window("http://example.test/initial".into());
        let mut window = session.windows.remove(0);
        let settings = model::Settings::default();
        let geometry = (1440, 900, 96, false);
        let before = Snapshot::new(&window, &settings, geometry, None);
        let button = controls(&before)
            .find(|control| control.target.action == Action::SiteInfo)
            .unwrap()
            .target;
        assert_eq!(name(&before, button), "Site information");
        assert_eq!(default_action(&before, button), "Open");

        window.tabs[0].url = "http://example.test/next?private=yes".into();
        let same_origin = Snapshot::new(&window, &settings, geometry, Some(&before));
        assert!(!site_description_changed(&before, &same_origin));

        window.tabs[0].failed = true;
        let failed = Snapshot::new(&window, &settings, geometry, Some(&same_origin));
        assert!(site_description_changed(&same_origin, &failed));
        assert_eq!(name(&failed, button), "Site information");
    }

    #[test]
    fn search_tabs_exposes_strip_overflow_without_exposing_other_workspaces() {
        let mut session = model::Session::default();
        let window_id = session.new_window(String::new());
        for _ in 0..5 {
            session.new_tab(window_id, String::new(), false);
        }
        let other = session.new_tab(window_id, "https://example.test/synthetic".into(), false);
        session.move_to_workspace(other, "Other".into());
        let window = &session.windows[0];
        assert_eq!(window.visible().len(), 6);

        let settings = model::Settings::default();
        let wide = Snapshot::new(window, &settings, (1250, 900, 96, false), None);
        let button = controls(&wide)
            .find(|control| control.target.action == Action::SearchTabs)
            .unwrap()
            .target;
        assert_eq!(name(&wide, button), "Search tabs");
        assert_eq!(default_action(&wide, button), "Open");
        assert_eq!(
            search_tabs_description(&wide).to_string(),
            "Search open tabs by name, address, or workspace."
        );

        let one_hidden = Snapshot::new(window, &settings, (900, 900, 96, false), Some(&wide));
        assert_eq!(
            search_tabs_description(&one_hidden).to_string(),
            "1 tab is outside the visible strip."
        );

        let narrow = Snapshot::new(window, &settings, (600, 900, 96, false), Some(&wide));
        let vertical = Snapshot::new(
            window,
            &model::Settings {
                vertical: true,
                ..settings
            },
            (1250, 280, 96, false),
            Some(&narrow),
        );
        for view in [&narrow, &vertical] {
            let visible = controls(view)
                .filter(|control| control.target.tab().is_some())
                .count();
            let hidden = 6 - visible;
            assert!(hidden > 0);
            let expected = if hidden == 1 {
                "1 tab is outside the visible strip.".to_owned()
            } else {
                format!("{hidden} tabs are outside the visible strip.")
            };
            assert_eq!(search_tabs_description(view).to_string(), expected);
        }
    }

    #[test]
    fn search_tabs_counts_only_eligible_tabs_and_tracks_group_expansion() {
        let mut window = model::Window {
            tabs: (1..=32)
                .map(|id| Tab {
                    id,
                    group: (8..=16).contains(&id).then_some(42),
                    workspace: if id > 16 {
                        "Other".into()
                    } else {
                        String::new()
                    },
                    title: "Fixture title".into(),
                    url: "https://example.test/fixture".into(),
                    ..Default::default()
                })
                .collect(),
            active: 1,
            groups: vec![Group {
                id: 42,
                collapsed: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let settings = model::Settings {
            vertical: true,
            compact: false,
            collapsed: false,
            ..Default::default()
        };
        let cramped = (900, 398, 96, false);
        let view = Snapshot::new(&window, &settings, cramped, None);
        let target = controls(&view)
            .find(|control| control.target.action == Action::SearchTabs)
            .unwrap()
            .target;
        assert_eq!(name(&view, target), "Search tabs");
        assert_eq!(
            search_tabs_description(&view).to_string(),
            "1 tab is outside the visible strip."
        );

        // The collapsed group occupies just its label and gap.
        let last_row = Snapshot::new(&window, &settings, (900, 436, 96, false), Some(&view));
        assert_eq!(last_row.layout.hidden_tab_count(), 0);
        let taller = Snapshot::new(&window, &settings, (900, 462, 96, false), Some(&last_row));
        assert!(taller
            .layout
            .hits
            .iter()
            .any(|(_, action)| *action == Action::ToggleGroup(42)));
        assert_eq!(
            search_tabs_description(&taller).to_string(),
            "Search open tabs by name, address, or workspace."
        );

        window.groups[0].collapsed = false;
        let expanded = Snapshot::new(&window, &settings, cramped, Some(&view));
        assert_eq!(
            search_tabs_description(&expanded).to_string(),
            "9 tabs are outside the visible strip."
        );

        let fullscreen = Snapshot::new(&window, &settings, (900, 398, 96, true), Some(&expanded));
        assert!(!controls(&fullscreen).any(|control| control.target.action == Action::SearchTabs));
    }

    #[test]
    fn sidebar_button_reports_collapse_preference_at_any_width() {
        let mut session = model::Session::default();
        session.new_window(String::new());
        let window = &session.windows[0];
        let mut settings = model::Settings {
            vertical: true,
            collapsed: false,
            ..Default::default()
        };
        let geometry = (1440, 900, 96, false);
        let expanded = Snapshot::new(window, &settings, geometry, None);
        let button = controls(&expanded)
            .find(|control| control.target.action == Action::CollapseSidebar)
            .unwrap()
            .target;
        assert_eq!(name(&expanded, button), "Keep tab sidebar collapsed");
        assert_eq!(control_state(&expanded, button.action), 0);
        assert_eq!(default_action(&expanded, button), "Keep sidebar collapsed");

        let narrow = Snapshot::new(window, &settings, (640, 900, 96, false), Some(&expanded));
        assert!(narrow.layout.content.left < expanded.layout.content.left);
        assert_eq!(control_state(&narrow, button.action), 0);
        assert_eq!(default_action(&narrow, button), "Keep sidebar collapsed");

        settings.collapsed = true;
        let collapsed = Snapshot::new(window, &settings, geometry, Some(&expanded));
        assert_eq!(name(&collapsed, button), "Keep tab sidebar collapsed");
        assert_eq!(
            control_state(&collapsed, button.action),
            STATE_SYSTEM_PRESSED
        );
        assert_eq!(
            default_action(&collapsed, button),
            "Allow sidebar to expand"
        );
    }

    #[test]
    fn site_mute_updates_only_matching_tabs_without_rebuilding_layout() {
        let mut session = model::Session::default();
        let wid = session.new_window("https://example.test:8443/player".into());
        let other = session.new_tab(wid, "https://example.test:9443/player".into(), false);
        let mut window = session.windows.remove(0);
        let active = window.active;
        window.tabs[0].audio = true;
        window.tabs[1].muted = true;
        let mut settings = model::Settings::default();
        let geometry = (1440, 900, 96, false);
        let before = Snapshot::new(&window, &settings, geometry, None);
        let audio_status = |view: &Snapshot, id| tab_status(view, tab(view, id).unwrap())[2];
        assert_eq!(audio_status(&before, active), Some("Audio playing"));
        assert_eq!(audio_status(&before, other), Some("Muted"));

        settings
            .muted_sites
            .insert("https://example.test:8443".into());
        assert!(before.matches_settings(&settings));
        assert!(before.matches_window(&window));
        assert!(!before.matches_site_mutes(&settings));
        let muted = Snapshot::new(&window, &settings, geometry, Some(&before));
        assert!(muted.matches_site_mutes(&settings));
        assert!(Rc::ptr_eq(&muted.layout, &before.layout));
        assert_eq!(audio_status(&muted, active), Some("Muted by site"));
        assert_eq!(audio_status(&muted, other), Some("Muted"));
        let mut redraw = Vec::new();
        muted.changed_controls(&before, |action| redraw.push(action));
        assert_eq!(redraw, [Action::Select(active)]);

        settings.muted_sites.clear();
        let unmuted = Snapshot::new(&window, &settings, geometry, Some(&muted));
        assert_eq!(audio_status(&unmuted, active), Some("Audio playing"));
        assert_eq!(audio_status(&unmuted, other), Some("Muted"));
        assert!(!window.tabs[0].muted);
    }
}
