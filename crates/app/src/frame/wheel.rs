//! Native wheel routing. Only the tab strip quantizes input into detents.
use super::*;
use windows_sys::Win32::UI::Input::{
    GetCurrentInputMessageSource, IMDT_MOUSE, IMDT_TOUCHPAD, IMO_UNAVAILABLE, INPUT_MESSAGE_SOURCE,
};

#[derive(Clone, Copy, Default)]
struct Axis {
    time: u32,
    remainder: i32,
}

impl Axis {
    fn steps(&mut self, delta: i32, time: u32) -> i32 {
        // A new gesture must not inherit a partial step from an old one.
        // GetMessageTime is a wrapping millisecond counter.
        if time.wrapping_sub(self.time) > 400
            || (delta.abs() >= WHEEL_DELTA as i32 && delta.signum() != self.remainder.signum())
        {
            self.remainder = 0;
        }
        self.time = time;
        let total = self.remainder + delta;
        self.remainder = total % WHEEL_DELTA as i32;
        total / WHEEL_DELTA as i32
    }
}

#[derive(Default)]
pub(super) struct Wheel {
    axes: Cell<[Axis; 2]>,
    hover_routing: Cell<Option<bool>>,
}

impl Wheel {
    pub(super) fn reset(&self) {
        self.axes.set(Default::default());
    }

    pub(super) fn invalidate_routing(&self) {
        self.hover_routing.set(None);
    }

    fn routes_to_hover(&self) -> bool {
        if let Some(enabled) = self.hover_routing.get() {
            return enabled;
        }
        let mut routing = MOUSEWHEEL_ROUTING_FOCUS;
        // Hybrid mode follows focus for desktop windows. Defer to Windows
        // when its routing preference is unavailable.
        let enabled = unsafe {
            SystemParametersInfoW(SPI_GETMOUSEWHEELROUTING, 0, (&raw mut routing).cast(), 0) != 0
        } && routing == MOUSEWHEEL_ROUTING_MOUSE_POS;
        self.hover_routing.set(Some(enabled));
        enabled
    }

    fn steps(&self, msg: u32, wp: WPARAM, time: u32) -> i32 {
        let horizontal = msg == WM_MOUSEHWHEEL;
        let delta = (wp >> 16) as i16 as i32;
        // Right and down both move forward. Diagonal touchpad gestures
        // must never add horizontal fractions to vertical fractions.
        let mut axes = self.axes.get();
        let steps =
            axes[usize::from(horizontal)].steps(if horizontal { delta } else { -delta }, time);
        self.axes.set(axes);
        steps
    }
}

fn has_cycle_destination(view: &Snapshot) -> bool {
    let active = view.window.active;
    let mut tabs = view.tab_order.iter().filter(|tab| tab.in_workspace);
    let Some(first) = tabs.next() else {
        return false;
    };
    let Some(group) = first.group.filter(|id| {
        view.window
            .groups
            .iter()
            .any(|group| group.id == *id && group.collapsed)
    }) else {
        return first.id != active || tabs.next().is_some();
    };
    // A workspace containing only one collapsed group displays its active
    // member. Cycling it would only sync the browser and refocus its WebView.
    let mut active_is_member = first.id == active;
    for tab in tabs {
        if tab.group != Some(group) {
            return true;
        }
        active_is_member |= tab.id == active;
    }
    !active_is_member
}

// A fast wheel can deliver several detents in one packet. Resolve just the
// destination so that intermediate tabs never resume or acquire controllers.
// Snapshot.window contains only the current page, so mirror Window::visible
// over the compact full order, including active collapsed representatives.
fn destination(view: &Snapshot, steps: i32) -> Option<u64> {
    let active = view.window.active;
    let collapsed: HashSet<_> = view
        .window
        .groups
        .iter()
        .filter(|g| g.collapsed)
        .map(|g| g.id)
        .collect();
    let active_group = view.tab_order.iter().find(|t| t.id == active)?.group;
    let visible = || {
        let collapsed = &collapsed;
        let mut seen = HashSet::new();
        view.tab_order.iter().filter_map(move |tab| {
            if !tab.in_workspace {
                return None;
            }
            let Some(group) = tab.group.filter(|id| collapsed.contains(id)) else {
                return Some(tab.id);
            };
            seen.insert(group)
                .then_some(if Some(group) == active_group {
                    active
                } else {
                    tab.id
                })
        })
    };
    let mut tabs = visible();
    let index = tabs.position(|id| id == active)?;
    let count = index + 1 + tabs.count();
    let target = (index as i64 + i64::from(steps)).rem_euclid(count as i64) as usize;
    if target == index {
        return None;
    }
    visible().nth(target)
}

unsafe fn native_packet() -> bool {
    // DefWindowProc can propagate an unhandled wheel from a child. Only
    // process packets backed by an input device to avoid replaying that wheel.
    if InSendMessageEx(null()) != ISMEX_NOSEND {
        return false;
    }
    let mut source = INPUT_MESSAGE_SOURCE::default();
    GetCurrentInputMessageSource(&mut source) != 0
        && matches!(source.deviceType, IMDT_MOUSE | IMDT_TOUCHPAD)
        && source.originId != IMO_UNAVAILABLE
}

unsafe fn handoff(
    hwnd: HWND,
    state: &Host,
    screen: POINT,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> bool {
    // GetCapture only reports this thread's capture. A WebView window can
    // belong to another thread, including during a drag or native menu.
    let mut foreground = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if GetGUIThreadInfo(0, &mut foreground) == 0
        || !foreground.hwndCapture.is_null()
        || foreground.flags & (GUI_INMENUMODE | GUI_INMOVESIZE) != 0
    {
        return false;
    }
    // The desktop preference governs inactive windows. Within the active
    // frame, the address field and both panes share a single browser window.
    if foreground.hwndActive != hwnd && (!GetCapture().is_null() || !state.wheel.routes_to_hover())
    {
        return false;
    }
    // Resolve the live child under this packet, including the second pane.
    // Preserve the raw signed delta, modifiers and screen coordinates. Do
    // not take focus or synchronously wait for the browser process.
    let target = WindowFromPoint(screen);
    !target.is_null()
        && target != state.edit
        && IsChild(hwnd, target) != 0
        && PostMessageW(target, msg, wp, lp) != 0
}

pub(super) unsafe fn handle(
    hwnd: HWND,
    state: &Host,
    view: &Snapshot,
    layout: &ui::Layout,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> bool {
    if (wp >> 16) as i16 == 0 || !native_packet() {
        return false;
    }
    state.preview.cancel(hwnd);
    let screen = point(lp);
    let mut pos = screen;
    // During native sizing, the last published snapshot can still describe
    // the old window. Use the same pane edges that the frame is painting.
    let right = layout.second.unwrap_or(layout.content).right;
    if state.press.get().is_some()
        || state.caption_pressed.get() != 0
        || ScreenToClient(hwnd, &mut pos) == 0
        || pos.x < 0
        || pos.y < 0
        || pos.x >= right
        || pos.y >= layout.content.bottom
    {
        state.wheel.reset();
        return false;
    }
    let inside = |r: RECT| pos.x >= r.left && pos.x < r.right && pos.y >= r.top && pos.y < r.bottom;
    if inside(layout.content) || layout.second.is_some_and(inside) {
        state.wheel.reset();
        return handoff(hwnd, state, screen, msg, wp, lp);
    }
    if wp as u16 != 0
        || view.geometry.3
        || !in_tab_strip(layout, pos)
        || (!view.settings.vertical && pos.y >= layout.controls[0].0.bottom)
        || layout.controls.iter().any(|&(rect, _)| inside(rect))
    {
        state.wheel.reset();
        return false;
    }
    let steps = state.wheel.steps(msg, wp, GetMessageTime() as u32);
    let action = match steps {
        0 => None,
        _ if view.tab_order.len() < 2 => None,
        1 | -1 => has_cycle_destination(view).then_some(if steps == 1 {
            Action::NextTab
        } else {
            Action::PrevTab
        }),
        _ => destination(view, steps).map(Action::Select),
    };
    if let Some(action) = action {
        queue(Msg::Act(view.window.id, action));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(delta: i16) -> WPARAM {
        (delta as u16 as usize) << 16
    }

    #[test]
    fn precision_packets_keep_distinct_axes_and_signed_residuals() {
        let wheel = Wheel::default();
        assert_eq!(wheel.steps(WM_MOUSEWHEEL, packet(-60), 1), 0);
        assert_eq!(wheel.steps(WM_MOUSEHWHEEL, packet(60), 2), 0);
        assert_eq!(wheel.steps(WM_MOUSEWHEEL, packet(-240), 3), 2);
        assert_eq!(wheel.steps(WM_MOUSEWHEEL, packet(-60), 4), 1);
        assert_eq!(wheel.steps(WM_MOUSEHWHEEL, packet(60), 5), 1);
        assert_eq!(wheel.steps(WM_MOUSEHWHEEL, packet(-120), 6), -1);
    }

    #[test]
    fn idle_reset_and_reversal_preserve_whole_detents_across_tick_wrap() {
        let mut axis = Axis::default();
        assert_eq!(axis.steps(60, u32::MAX - 2), 0);
        assert_eq!(axis.steps(60, 1), 1);
        assert_eq!(axis.steps(80, 2), 0);
        assert_eq!(axis.steps(40, 800), 0);
        assert_eq!(axis.steps(-120, 801), -1);
    }
}
