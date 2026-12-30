//! Keyboard navigation for controls that share the frame's client HWND.
use super::*;
use windows_sys::Win32::UI::Input::Ime::{
    ImmGetVirtualKey, CS_INSERTCHAR, GCS_COMPATTR, GCS_COMPCLAUSE, GCS_COMPREADATTR,
    GCS_COMPREADCLAUSE, GCS_COMPREADSTR, GCS_COMPSTR, GCS_CURSORPOS, GCS_DELTASTART,
    IMN_CHANGECANDIDATE, IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE,
};

#[derive(Clone, Copy, Default)]
pub(super) struct InputMethod {
    composing: bool,
    candidates: u32,
    owned_keys: [u64; 4],
}

impl InputMethod {
    pub(super) fn active(self) -> bool {
        self.composing || self.candidates != 0
    }

    fn owns_key(&mut self, key: u8, down: bool, repeated: bool, ime_handled: bool) -> bool {
        let active = self.active();
        let keys = &mut self.owned_keys[usize::from(key / 64)];
        let bit = 1u64 << (key % 64);

        // A candidate can close on the first keydown. Keep repeats of that
        // same press in EDIT, and let each fresh press be classified anew.
        let owned = down && (ime_handled || active || repeated && *keys & bit != 0);
        if owned {
            *keys |= bit;
        } else {
            *keys &= !bit;
        }
        owned
    }

    fn apply(&mut self, event: ImeEvent) {
        match event {
            ImeEvent::Start => self.composing = true,
            ImeEvent::End => self.composing = false,
            ImeEvent::OpenCandidates(mask) => self.candidates |= mask,
            ImeEvent::CloseCandidates(mask) => self.candidates &= !mask,
            ImeEvent::Reset => *self = Self::default(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ImeEvent {
    Start,
    End,
    OpenCandidates(u32),
    CloseCandidates(u32),
    Reset,
}

impl ImeEvent {
    pub(super) fn from_message(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Self> {
        const PREEDIT: u32 = GCS_COMPSTR
            | GCS_COMPATTR
            | GCS_COMPCLAUSE
            | GCS_COMPREADSTR
            | GCS_COMPREADATTR
            | GCS_COMPREADCLAUSE
            | GCS_CURSORPOS
            | GCS_DELTASTART
            | CS_INSERTCHAR;
        match msg {
            WM_IME_STARTCOMPOSITION => Some(Self::Start),
            WM_IME_COMPOSITION if lp as u32 & PREEDIT != 0 => Some(Self::Start),
            WM_IME_COMPOSITION if lp == 0 => Some(Self::End),
            WM_IME_ENDCOMPOSITION => Some(Self::End),
            WM_IME_NOTIFY => match wp as u32 {
                // A change also identifies an active list when the EDIT did
                // not observe its opening notification.
                IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE => Some(Self::OpenCandidates(lp as u32)),
                IMN_CLOSECANDIDATE => Some(Self::CloseCandidates(lp as u32)),
                _ => None,
            },
            WM_IME_SETCONTEXT if wp == 0 => Some(Self::Reset),
            WM_INPUTLANGCHANGE | WM_KILLFOCUS => Some(Self::Reset),
            _ => None,
        }
    }

    pub(super) unsafe fn dispatch(self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let Some(state) = host(GetParent(hwnd)) else {
            return DefSubclassProc(hwnd, msg, wp, lp);
        };
        let update = || {
            let previous = state.input_method.get();
            let mut current = previous;
            current.apply(self);
            state.input_method.set(current);
            if previous.active() != current.active() {
                if current.active() {
                    state.address.set(Address::Typing);
                }
                InvalidateRect(hwnd, null(), 1);
                if msg != WM_KILLFOCUS && GetFocus() == hwnd {
                    if let Some(view) = state.view.borrow().as_ref() {
                        queue(Msg::Edit(view.window.id));
                    }
                }
            }
        };
        // Mark entry before EDIT can emit a change. On exit, let EDIT finish
        // the commit or cancellation before the app reads the field again.
        let entering = matches!(self, Self::Start | Self::OpenCandidates(_));
        if entering {
            update();
        }
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if !entering {
            update();
        }
        result
    }
}

pub(super) unsafe fn unicode_char(hwnd: HWND, value: WPARAM, lp: LPARAM) -> LRESULT {
    if value == UNICODE_NOCHAR as usize {
        return 1;
    }
    let Some(character) = u32::try_from(value).ok().and_then(char::from_u32) else {
        return 0;
    };
    let mut units = [0; 3];
    if let [unit] = character.encode_utf16(&mut units) {
        SendMessageW(hwnd, WM_CHAR, usize::from(*unit), lp);
        return 0;
    }

    if GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & ES_READONLY as u32 != 0 {
        return 0;
    }
    let (mut start, mut end) = (0u32, 0u32);
    SendMessageW(
        hwnd,
        EM_GETSEL,
        (&mut start as *mut u32) as WPARAM,
        (&mut end as *mut u32) as LPARAM,
    );
    let length = GetWindowTextLengthW(hwnd).max(0) as usize;
    let limit = SendMessageW(hwnd, EM_GETLIMITTEXT, 0, 0).max(0) as usize;
    let selected = end.saturating_sub(start) as usize;
    let remaining = limit.saturating_sub(length.saturating_sub(selected));
    if remaining >= 2 {
        // Keep the surrogate pair together in one undoable native edit.
        SendMessageW(hwnd, EM_REPLACESEL, 1, units.as_ptr() as LPARAM);
    }
    0
}

pub(crate) fn address_owns_key(msg: &MSG, ctrl: bool, alt: bool) -> bool {
    let down = matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN);
    let repeated = msg.lParam & (1 << 30) != 0;
    let ime_handled = down && msg.wParam == usize::from(VK_PROCESSKEY);
    // The first press may arrive as VK_PROCESSKEY. Keep its original VK so
    // repeats arriving after composition ends still match the same press.
    let key = if ime_handled {
        unsafe { ImmGetVirtualKey(msg.hwnd) as usize }
    } else {
        msg.wParam
    };
    let owned = u8::try_from(key).ok().is_some_and(|key| unsafe {
        host(GetParent(msg.hwnd)).is_some_and(|host| {
            let mut input_method = host.input_method.get();
            let owned = input_method.owns_key(key, down, repeated, ime_handled);
            host.input_method.set(input_method);
            owned
        })
    });
    down && (owned || native_input_key(msg.wParam as u16, ctrl, alt) || unsafe { is_dead_key(msg) })
}

fn native_input_key(key: u16, ctrl: bool, alt: bool) -> bool {
    // Windows reports AltGr as Ctrl+Alt. Alt+numpad sequences also belong to EDIT.
    matches!(
        key,
        VK_PROCESSKEY
            | VK_PACKET
            | VK_IME_ON
            | VK_IME_OFF
            | VK_KANA
            | VK_KANJI
            | VK_CONVERT
            | VK_NONCONVERT
            | VK_ACCEPT
            | VK_MODECHANGE
            | VK_JUNJA
            | VK_FINAL
    ) || (ctrl && alt)
        || model::shortcuts::is_alt_numpad_input(u32::from(key), alt)
}

unsafe fn is_dead_key(msg: &MSG) -> bool {
    let mut keys = [0; 256];
    if GetKeyboardState(keys.as_mut_ptr()) == 0 {
        return false;
    }
    let mut output = [0; 8];
    let scancode = (msg.lParam as u32 >> 16) & 0xff;
    // Bit 2 preserves the keyboard's dead-key state for the actual TranslateMessage call.
    const PRESERVE_KEYBOARD_STATE: u32 = 1 << 2;
    ToUnicodeEx(
        msg.wParam as u32,
        scancode,
        keys.as_ptr(),
        output.as_mut_ptr(),
        output.len() as i32,
        PRESERVE_KEYBOARD_STATE,
        GetKeyboardLayout(0),
    ) < 0
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Region {
    Tabs,
    Toolbar,
    Bookmarks,
    Panes,
    Page,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) action: Action,
    region: Region,
}

impl Target {
    pub(super) fn address(self) -> bool {
        self.action == Action::FocusAddress && self.region == Region::Toolbar
    }

    pub(super) fn tab(self) -> Option<u64> {
        match self {
            Self {
                action: Action::Select(id),
                region: Region::Tabs,
            } => Some(id),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Control {
    pub(super) target: Target,
    pub(super) bounds: RECT,
}

// Focus painting needs just one target in the layout being drawn. Only
// keyboard traversal needs to allocate and sort the complete list.
pub(super) fn layout_controls(
    layout: &ui::Layout,
    vertical: bool,
) -> impl Iterator<Item = Control> + '_ {
    layout.hits.iter().filter_map(move |&(mut bounds, action)| {
        let region = if vertical && bounds.left < layout.content.left
            || !vertical && bounds.bottom <= layout.address.top
        {
            Region::Tabs
        } else if bounds.top >= layout.content.top {
            Region::Page
        } else if matches!(
            action,
            Action::BookmarkBarItem(_) | Action::BookmarkBarOverflow
        ) {
            Region::Bookmarks
        } else if matches!(action, Action::Select(_)) {
            Region::Panes
        } else {
            Region::Toolbar
        };
        let target = Target { action, region };
        if target.address() {
            bounds = layout.address;
        }
        (bounds.right > bounds.left && bounds.bottom > bounds.top)
            .then_some(Control { target, bounds })
    })
}

fn controls(view: &Snapshot) -> Vec<Control> {
    let vertical = view.settings.vertical;
    let mut controls: Vec<_> = layout_controls(&view.layout, vertical).collect();
    controls.sort_by_key(|c| {
        let r = c.bounds;
        let row = match c.target.region {
            Region::Tabs if vertical => (r.top + r.bottom) / 2,
            Region::Page => r.top,
            _ => 0,
        };
        (c.target.region, row, r.left)
    });
    controls
}

#[derive(Default)]
pub(super) struct Navigation {
    focused: Cell<Option<Target>>,
}

pub(crate) enum Result {
    Unhandled,
    Handled,
    Content,
}

impl Navigation {
    pub(super) unsafe fn key(
        &self,
        hwnd: HWND,
        host: &Host,
        view: &Snapshot,
        key: u16,
        shift: bool,
        repeated: bool,
    ) -> Result {
        let focus = GetFocus();
        if key != VK_F6
            && (focus != host.edit && focus != hwnd
                || shift && key != VK_TAB
                || !matches!(
                    key,
                    VK_TAB
                        | VK_ESCAPE
                        | VK_HOME
                        | VK_END
                        | VK_LEFT
                        | VK_RIGHT
                        | VK_UP
                        | VK_DOWN
                        | VK_RETURN
                        | VK_SPACE
                ))
        {
            return Result::Unhandled;
        }
        let controls = controls(view);
        let current = controls.iter().position(|c| {
            if focus == host.edit {
                c.target.address()
            } else {
                focus == hwnd && Some(c.target) == self.focused.get()
            }
        });
        if key == VK_F6 {
            if controls.is_empty() {
                return Result::Unhandled;
            }
            if repeated {
                return Result::Handled;
            }
            let address = controls.iter().find(|c| c.target.address());
            let chrome = controls
                .iter()
                .find(|c| {
                    c.target.region == Region::Tabs
                        && c.target.action == Action::Select(view.window.active)
                })
                .or_else(|| {
                    controls
                        .iter()
                        .find(|c| c.target.region != Region::Page && !c.target.address())
                });
            let page = controls.iter().find(|c| c.target.region == Region::Page);
            let next = match (current.map(|i| controls[i].target), shift) {
                (Some(t), true) if t.address() => page,
                (Some(t), false) if t.address() => chrome.or(page),
                (Some(t), true) if t.region == Region::Page => chrome.or(address),
                (Some(t), false) if t.region == Region::Page => address.or(chrome),
                (Some(_), true) => address.or(page),
                (Some(_), false) => page,
                (None, true) => chrome.or(page),
                (None, false) => address.or(chrome).or(page),
            };
            return self.move_to(hwnd, host, view, next);
        }
        if key == VK_TAB {
            let next = match (current, shift) {
                (Some(i), true) => i.checked_sub(1).and_then(|i| controls.get(i)),
                (Some(i), false) => controls.get(i + 1),
                (None, true) => controls.last(),
                (None, false) => controls.first(),
            };
            return self.move_to(hwnd, host, view, next);
        }
        let Some(i) = current.filter(|&i| !controls[i].target.address()) else {
            return Result::Unhandled;
        };
        let current = controls[i];
        match key {
            VK_RETURN | VK_SPACE => {
                if !repeated {
                    activate(view, current, true);
                }
            }
            VK_ESCAPE if view.geometry.3 => {
                self.clear(hwnd, view);
                return Result::Unhandled;
            }
            VK_ESCAPE => return self.move_to(hwnd, host, view, None),
            VK_HOME | VK_END => {
                let tab = current.target.region == Region::Tabs
                    && matches!(current.target.action, Action::Select(_));
                let scope = |c: &&Control| {
                    c.target.region == current.target.region
                        && (!tab || matches!(c.target.action, Action::Select(_)))
                };
                let next = if key == VK_HOME {
                    controls.iter().find(scope)
                } else {
                    controls.iter().rev().find(scope)
                };
                return self.move_to(hwnd, host, view, next);
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                if let Some(next) = neighbor(&controls, current, key, view.settings.vertical) {
                    return self.move_to(hwnd, host, view, Some(next));
                }
            }
            _ => return Result::Unhandled,
        }
        Result::Handled
    }

    unsafe fn move_to(
        &self,
        hwnd: HWND,
        host: &Host,
        view: &Snapshot,
        next: Option<&Control>,
    ) -> Result {
        let Some(next) = next else {
            self.clear(hwnd, view);
            return Result::Content;
        };
        if next.target.address() {
            self.clear(hwnd, view);
            SetFocus(host.edit);
            SendMessageW(host.edit, EM_SETSEL, 0, -1);
        } else {
            self.focus_control(hwnd, view, *next);
        }
        Result::Handled
    }

    pub(super) unsafe fn focus_control(
        &self,
        hwnd: HWND,
        view: &Snapshot,
        control: Control,
    ) -> bool {
        let before = self.focused_target(hwnd);
        if GetFocus() != hwnd {
            SetFocus(hwnd);
            if GetFocus() != hwnd {
                return false;
            }
        }
        if before != Some(control.target) {
            self.clear(hwnd, view);
            self.focused.set(Some(control.target));
            InvalidateRect(hwnd, &control.bounds, 0);
            accessibility::focus_changed(hwnd, view, Some(control.target));
        }
        true
    }

    pub(super) unsafe fn focused_target(&self, hwnd: HWND) -> Option<Target> {
        (GetFocus() == hwnd).then(|| self.focused.get()).flatten()
    }

    pub(super) unsafe fn focus_rect(
        &self,
        hwnd: HWND,
        layout: &ui::Layout,
        vertical: bool,
    ) -> Option<RECT> {
        let focused = self.focused_target(hwnd)?;
        layout_controls(layout, vertical)
            .find(|c| c.target == focused)
            .map(|c| c.bounds)
    }

    pub(super) unsafe fn context_menu(&self, hwnd: HWND, layout: &ui::Layout, view: &Snapshot) {
        let Some(target) = self.focused_target(hwnd) else {
            return;
        };
        let wid = view.window.id;
        match target.action {
            Action::Back => queue(Msg::NavigationHistory(wid, true)),
            Action::Forward => queue(Msg::NavigationHistory(wid, false)),
            Action::ToggleGroup(id) => queue(Msg::Act(wid, Action::EditGroup(id))),
            Action::BookmarkBarItem(_) | Action::BookmarkBarOverflow => {
                if let Some(r) = self.focus_rect(hwnd, layout, view.settings.vertical) {
                    queue(Msg::At(wid, Action::BookmarkBarMenu, r.left, r.bottom));
                }
            }
            Action::Select(id) | Action::Close(id) if target.region == Region::Tabs => {
                if let Some(r) = self.focus_rect(hwnd, layout, view.settings.vertical) {
                    queue(Msg::At(wid, Action::TabMenu(id), r.left, r.bottom));
                }
            }
            _ => {}
        }
    }

    pub(super) unsafe fn clear(&self, hwnd: HWND, view: &Snapshot) -> bool {
        if let Some(focused) = self.focused.take() {
            if let Some(c) =
                layout_controls(&view.layout, view.settings.vertical).find(|c| c.target == focused)
            {
                InvalidateRect(hwnd, &c.bounds, 0);
            }
            return true;
        }
        false
    }

    pub(super) fn reconcile(&self, view: &Snapshot) {
        if let Some(target) = self.focused.get() {
            let replacement = match target.action {
                Action::Reload => Action::Stop,
                Action::Stop => Action::Reload,
                action => action,
            };
            let available = || layout_controls(&view.layout, view.settings.vertical);
            let next = available()
                .find(|c| {
                    c.target.region == target.region
                        && (c.target.action == target.action || c.target.action == replacement)
                })
                .or_else(|| {
                    if target.region == Region::Tabs
                        && matches!(target.action, Action::Select(_) | Action::Close(_))
                    {
                        available().find(|c| c.target.tab() == Some(view.window.active))
                    } else {
                        None
                    }
                });
            self.focused.set(next.map(|c| c.target));
        }
    }
}

pub(super) fn activate(view: &Snapshot, control: Control, retain_focus: bool) {
    let id = view.window.id;
    let action = control.target.action;
    if let Some(tab) = control.target.tab().filter(|_| retain_focus) {
        // Keep the tab strip focused after keyboard or assistive activation.
        // F6 then moves into the selected tab's document when requested.
        queue(Msg::AccessibilitySelect(id, tab));
    } else {
        queue(Msg::Act(id, action));
    }
}

fn neighbor(controls: &[Control], from: Control, key: u16, vertical: bool) -> Option<&Control> {
    let center = |r: RECT| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let (x, y) = center(from.bounds);
    let tab_axis = if vertical {
        matches!(key, VK_UP | VK_DOWN)
    } else {
        matches!(key, VK_LEFT | VK_RIGHT)
    };
    let between_tabs = from.target.region == Region::Tabs
        && matches!(from.target.action, Action::Select(_))
        && tab_axis;
    controls
        .iter()
        .filter(|c| c.target.region == from.target.region)
        .filter(|c| !between_tabs || matches!(c.target.action, Action::Select(_)))
        .filter_map(|c| {
            let (nx, ny) = center(c.bounds);
            let (dx, dy) = (nx - x, ny - y);
            let (forward, across) = match key {
                VK_LEFT => (-dx, dy),
                VK_RIGHT => (dx, dy),
                VK_UP => (-dy, dx),
                _ => (dy, dx),
            };
            (forward > 0).then_some((forward + 2 * across.abs(), c))
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, control)| control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_preserves_native_input_keys() {
        assert!(native_input_key(VK_PROCESSKEY, false, false));
        assert!(native_input_key(VK_PACKET, false, false));
        assert!(native_input_key(VK_CONVERT, false, false));
        assert!(native_input_key(VK_NONCONVERT, false, false));
        assert!(native_input_key(u16::from(b'E'), true, true));
        assert!(native_input_key(VK_NUMPAD0, false, true));
        assert!(native_input_key(VK_ADD, false, true));
    }

    #[test]
    fn address_keeps_ordinary_browser_keys_available() {
        assert!(!native_input_key(VK_RETURN, false, false));
        assert!(!native_input_key(VK_F6, false, false));
        assert!(!native_input_key(u16::from(b'L'), true, false));
        assert!(!native_input_key(u16::from(b'D'), false, true));
        assert!(!native_input_key(u16::from(b'0'), false, true));
        assert!(!native_input_key(VK_NUMPAD0, true, false));
    }

    #[test]
    fn candidate_lists_keep_the_ime_active_until_each_list_closes() {
        let mut ime = InputMethod::default();
        ime.apply(ImeEvent::Start);
        ime.apply(ImeEvent::OpenCandidates(0b11));
        ime.apply(ImeEvent::End);
        ime.apply(ImeEvent::CloseCandidates(0b01));
        assert!(ime.active());
        ime.apply(ImeEvent::CloseCandidates(0b10));
        assert!(!ime.active());
    }

    #[test]
    fn a_candidate_change_protects_the_edit_until_the_list_closes() {
        let mut ime = InputMethod::default();
        let change = ImeEvent::from_message(WM_IME_NOTIFY, IMN_CHANGECANDIDATE as WPARAM, 0b10);
        ime.apply(change.unwrap());
        assert!(ime.active());
        ime.apply(ImeEvent::CloseCandidates(0b10));
        assert!(!ime.active());
    }

    #[test]
    fn preedit_updates_are_tracked_even_without_a_start_message() {
        let mut ime = InputMethod::default();
        let preedit = ImeEvent::from_message(WM_IME_COMPOSITION, 0, GCS_COMPSTR as LPARAM);
        ime.apply(preedit.unwrap());
        assert!(ime.active());
        ime.apply(ImeEvent::from_message(WM_IME_COMPOSITION, 0, 0).unwrap());
        assert!(!ime.active());
    }
}
