"""Verify cross-process MSAA interaction with a native Astra executable."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Timer
from types import SimpleNamespace
import uuid

from keyboard_nav import Keyboard
from smoke import Smoke, SmokeFailure, VK_CONTROL, WM_SETTEXT, bind, loopback_fixture, win_error
from titlebar import WM_LBUTTONDOWN, WM_LBUTTONUP, TitleBar, packed_point
from visual import edit_rect, resize


S_OK, S_FALSE = 0, 1
OBJID_CLIENT = -4
EVENT_OBJECT_STATECHANGE = 0x800A
EVENT_OBJECT_LOCATIONCHANGE = 0x800B
EVENT_OBJECT_DESCRIPTIONCHANGE = 0x800D
EVENT_OBJECT_SELECTION = 0x8006
WINEVENT_OUTOFCONTEXT, PM_REMOVE = 0, 1
GW_OWNER = 4
VT_EMPTY, VT_I4, VT_DISPATCH = 0, 3, 9
ROLE_LIST, ROLE_LIST_ITEM = 33, 34
ROLE_PAGE_TAB, ROLE_PUSH_BUTTON, ROLE_MENU_BUTTON = 37, 43, 57
STATE_FOCUSED, STATE_SELECTED, STATE_PRESSED = 4, 2, 8
TAKE_FOCUS, TAKE_SELECTION = 1, 2
VK_DOWN = 0x28
IID_ACCESSIBLE = "618736e0-3c3d-11cf-810c-00aa00389b71"
IID_ENUM_VARIANT = "00020404-0000-0000-c000-000000000046"
IID_OLE_WINDOW = "00000114-0000-0000-c000-000000000046"

Pointer = ctypes.c_void_p
Long = ctypes.c_int32
UInt = ctypes.c_uint32
byref = ctypes.byref


class VariantValue(ctypes.Union):
    _fields_ = [
        ("integer", Long),
        ("object", Pointer),
        ("record", Pointer * 2),
    ]


class Variant(ctypes.Structure):
    _anonymous_ = ("value",)
    _fields_ = [
        ("kind", ctypes.c_uint16),
        ("reserved", ctypes.c_uint16 * 3),
        ("value", VariantValue),
    ]


def child_id(value):
    result = Variant(kind=VT_I4)
    result.integer = value
    return result


def require(condition, message):
    if not condition:
        raise SmokeFailure(message)


def check(status, operation, allowed=(S_OK,)):
    require(status in allowed, f"{operation} returned HRESULT 0x{status & 0xFFFFFFFF:08X}")


def method(obj, slot, *arguments, result=Long):
    vtable = ctypes.cast(obj, ctypes.POINTER(ctypes.POINTER(Pointer))).contents
    return ctypes.WINFUNCTYPE(result, Pointer, *arguments)(vtable[slot])


def guid(value):
    return ctypes.create_string_buffer(uuid.UUID(value).bytes_le)


@contextmanager
def reference(obj, operation):
    require(obj.value, f"{operation} returned a null interface")
    try:
        yield obj
    finally:
        method(obj, 2, result=UInt)(obj)


@contextmanager
def query(obj, iid):
    output = Pointer()
    check(
        method(obj, 0, Pointer, ctypes.POINTER(Pointer))(obj, guid(iid), byref(output)),
        f"QueryInterface({iid})",
    )
    with reference(output, "QueryInterface") as interface:
        yield interface


class Client:
    def __init__(self, obj, accessibility, automation):
        self.obj = obj
        self.window_from_accessible = bind(
            accessibility, "WindowFromAccessibleObject", Long, Pointer,
            ctypes.POINTER(wintypes.HWND),
        )
        self.clear = bind(automation, "VariantClear", Long, ctypes.POINTER(Variant))
        self.free_string = bind(automation, "SysFreeString", None, Pointer)
        self.string_length = bind(automation, "SysStringLen", UInt, Pointer)

    def owner(self):
        with query(self.obj, IID_OLE_WINDOW) as window:
            hwnd = wintypes.HWND()
            check(
                method(window, 3, ctypes.POINTER(wintypes.HWND))(window, byref(hwnd)),
                "IOleWindow.GetWindow",
            )
            return hwnd.value

    def next(self, enumerator, count):
        values, fetched = (Variant * count)(), UInt()
        try:
            status = method(enumerator, 3, UInt, ctypes.POINTER(Variant), ctypes.POINTER(UInt))(
                enumerator, count, values, byref(fetched)
            )
            check(status, "IEnumVARIANT.Next", (S_OK, S_FALSE))
            require(fetched.value <= count, "Enumerator returned too many values")
            require((status == S_OK) == (fetched.value == count), "Invalid enumeration status")
            entries = []
            for value in values[: fetched.value]:
                if value.kind == VT_I4:
                    require(value.integer > 0, "Enumerator returned an invalid simple child ID")
                    entries.append(value.integer)
                else:
                    require(
                        value.kind == VT_DISPATCH and value.object,
                        f"Unexpected enumerated child variant {value.kind}",
                    )
                    hwnd = wintypes.HWND()
                    with query(value.object, IID_ACCESSIBLE) as accessible:
                        check(
                            self.window_from_accessible(accessible, byref(hwnd)),
                            "WindowFromAccessibleObject",
                        )
                    require(hwnd.value, "Native child did not return an HWND")
                    entries.append((VT_DISPATCH, hwnd.value))
            return entries
        finally:
            for value in values:
                self.clear(byref(value))

    def children(self, verify_address=None):
        count = Long()
        check(method(self.obj, 8, ctypes.POINTER(Long))(self.obj, byref(count)), "accChildCount")
        require(0 < count.value <= 4096, f"Unexpected child count {count.value}")
        with query(self.obj, IID_ENUM_VARIANT) as enumerator:
            reset = method(enumerator, 5)
            check(reset(enumerator), "IEnumVARIANT.Reset")
            entries = []
            while True:
                page = self.next(enumerator, 8)
                entries.extend(page)
                require(len(entries) <= count.value, "Enumeration exceeded accChildCount")
                if len(page) < 8:
                    break
            require(len(entries) == count.value, "Enumeration did not match accChildCount")
            ids = [entry for entry in entries if isinstance(entry, int)]
            require(len(set(ids)) == len(ids), "Duplicate simple child IDs")
            if verify_address is not None:
                require(
                    (VT_DISPATCH, verify_address) in entries,
                    "Native address edit missing from enumeration",
                )
                require(ids, "No simple child IDs found")
                check(reset(enumerator), "IEnumVARIANT.Reset")
                skip = method(enumerator, 4, UInt)
                check(skip(enumerator, entries.index(ids[0])), "IEnumVARIANT.Skip")
                clone = Pointer()
                check(
                    method(enumerator, 6, ctypes.POINTER(Pointer))(enumerator, byref(clone)),
                    "IEnumVARIANT.Clone",
                )
                with reference(clone, "IEnumVARIANT.Clone"):
                    require(self.next(clone, 1) == ids[:1], "Clone lost its cursor")
                    require(self.next(enumerator, 1) == ids[:1], "Clone moved the original cursor")
        return ids

    def string(self, slot, operation, child):
        value = Pointer()
        try:
            status = method(self.obj, slot, Variant, ctypes.POINTER(Pointer))(
                self.obj, child_id(child), byref(value)
            )
            check(status, operation, (S_OK, S_FALSE))
            return ctypes.wstring_at(value, self.string_length(value)) if value.value else ""
        finally:
            self.free_string(value)

    def name(self, child):
        return self.string(10, "accName", child)

    def integer(self, slot, operation, child=None, *, empty=False):
        value = Variant()
        invoke = (ctypes.POINTER(Variant),)
        arguments = ()
        if child is not None:
            invoke = (Variant, *invoke)
            arguments = (child_id(child),)
        try:
            check(method(self.obj, slot, *invoke)(self.obj, *arguments, byref(value)), operation)
            if empty and value.kind == VT_EMPTY:
                return None
            require(value.kind == VT_I4, f"{operation} did not return a simple child value")
            return value.integer
        finally:
            self.clear(byref(value))

    def find(self, ids, label, role, prefix=False):
        matches = []
        for child in ids:
            if self.integer(13, "accRole", child) != role:
                continue
            name = self.name(child)
            matching = name.startswith(label) if prefix else name == label
            if matching:
                matches.append(child)
        require(len(matches) == 1, f"Expected one {label!r} control, found {len(matches)}")
        return matches[0]

    def select(self, child, flags):
        check(method(self.obj, 21, Long, Variant)(self.obj, flags, child_id(child)), "accSelect")

    def invoke(self, child):
        check(method(self.obj, 25, Variant)(self.obj, child_id(child)), "accDoDefaultAction")

    def location(self, child):
        bounds = [Long() for _ in range(4)]
        get_location = method(self.obj, 22, *([ctypes.POINTER(Long)] * 4), Variant)
        check(get_location(self.obj, *(byref(value) for value in bounds), child_id(child)),
              "accLocation")
        x, y, width, height = (value.value for value in bounds)
        require(width > 0 and height > 0, "Painted control has empty screen bounds")
        return x, y, width, height

    def verify_selection(self, selected, focused, other):
        require(self.integer(19, "accSelection") == selected, "Incorrect selected child")
        require(self.integer(18, "accFocus") == focused, "Incorrect focused child")
        selected_state = self.integer(14, "accState", selected)
        other_state = self.integer(14, "accState", other)
        require(selected_state & STATE_SELECTED, "Selected child lacks STATE_SYSTEM_SELECTED")
        require(not other_state & STATE_SELECTED, "Inactive child also reports selection")
        focus_state = selected_state if selected == focused else other_state
        require(focus_state & STATE_FOCUSED, "Focused child lacks STATE_SYSTEM_FOCUSED")
        unfocused_state = other_state if selected == focused else selected_state
        require(not unfocused_state & STATE_FOCUSED, "Unfocused child also reports focus")


@contextmanager
def client_for(smoke, frame):
    smoke.browser.require_owned(frame)
    ole = ctypes.WinDLL("ole32")
    accessibility = ctypes.WinDLL("oleacc")
    automation = ctypes.WinDLL("oleaut32")
    initialize = bind(ole, "CoInitializeEx", Long, Pointer, UInt)
    uninitialize = bind(ole, "CoUninitialize", None)
    open_client = bind(
        accessibility, "AccessibleObjectFromWindow", Long,
        wintypes.HWND, UInt, Pointer, ctypes.POINTER(Pointer),
    )
    check(initialize(None, 2), "CoInitializeEx", (S_OK, S_FALSE))
    try:
        obj = Pointer()
        check(
            open_client(frame, UInt(OBJID_CLIENT), guid(IID_ACCESSIBLE), byref(obj)),
            "AccessibleObjectFromWindow",
        )
        with reference(obj, "AccessibleObjectFromWindow"):
            yield Client(obj, accessibility, automation)
    finally:
        uninitialize()


def click_main_menu(browser, frame):
    """Click the real Astra menu button using messages to an owned frame."""
    with client_for(SimpleNamespace(browser=browser), frame) as client:
        button = client.find(client.children(), "Astra menu", ROLE_MENU_BUTTON, prefix=True)
        x, y, width, height = client.location(button)
    point = wintypes.POINT(x + width // 2, y + height // 2)
    user = ctypes.WinDLL("user32", use_last_error=True)
    to_client = bind(user, "ScreenToClient", wintypes.BOOL, wintypes.HWND, ctypes.POINTER(wintypes.POINT))
    browser.require_owned(frame)
    if not to_client(frame, byref(point)):
        raise win_error("Translate the owned Astra menu button position")
    position = packed_point(point.x, point.y)
    browser.post(frame, WM_LBUTTONDOWN, 1, position)
    browser.post(frame, WM_LBUTTONUP, 0, position)


@contextmanager
def watch_child_event(smoke, frame, event):
    smoke.browser.require_owned(frame)
    user = ctypes.WinDLL("user32", use_last_error=True)
    procedure = ctypes.WINFUNCTYPE(
        None, wintypes.HANDLE, UInt, wintypes.HWND, Long, Long, UInt, UInt,
    )
    install = bind(user, "SetWinEventHook", wintypes.HANDLE,
                   UInt, UInt, wintypes.HMODULE, procedure, UInt, UInt, UInt)
    unhook = bind(user, "UnhookWinEvent", wintypes.BOOL, wintypes.HANDLE)
    peek = bind(user, "PeekMessageW", wintypes.BOOL,
                ctypes.POINTER(wintypes.MSG), wintypes.HWND, UInt, UInt, UInt)
    dispatch = bind(user, "DispatchMessageW", ctypes.c_ssize_t, ctypes.POINTER(wintypes.MSG))
    seen = set()

    @procedure
    def record(_hook, _event, hwnd, object_id, child, _thread, _time):
        if hwnd == frame and object_id == OBJID_CLIENT and child > 0:
            seen.add(child)

    hook = install(event, event, None, record, smoke.browser.process.pid, 0, WINEVENT_OUTOFCONTEXT)
    if not hook:
        raise win_error("SetWinEventHook")

    def received(child):
        # Out-of-context WinEvents are delivered on the thread that installed the hook.
        message = wintypes.MSG()
        for _ in range(64):
            if not peek(byref(message), None, 0, 0, PM_REMOVE):
                break
            dispatch(byref(message))
        return child in seen

    try:
        yield received
    finally:
        if not unhook(hook):
            raise win_error("UnhookWinEvent")


def verify_location_events(smoke, frame, client):
    title = TitleBar(smoke, frame)

    def menu():
        return client.find(client.children(), "Astra menu", ROLE_MENU_BUTTON, prefix=True)

    # Use two wide layouts to keep the same toolbar controls at every tested DPI.
    start = title.px(1200)
    end = title.px(1250)
    left, top, right, bottom = title.bounds(frame)
    before_x = client.location(menu())[0]
    resize(smoke, frame, start, bottom - top)
    expected_x = before_x + start - (right - left)

    def settled_menu():
        child = menu()
        return child if client.location(child)[0] == expected_x else None

    child = smoke.wait("Astra menu to reach the starting width", settled_menu)
    before = client.location(child)

    with watch_child_event(smoke, frame, EVENT_OBJECT_LOCATIONCHANGE) as received:
        resize(smoke, frame, end, bottom - top)
        smoke.wait("location change WinEvent for the painted Astra menu", lambda: received(child))
        require(menu() == child, "Resize replaced the menu child")
        x, y, width, height = before
        require(client.location(child) == (x + end - start, y, width, height),
                "Menu location event did not describe the new screen bounds")
    smoke.passed("Cross-process MSAA received the menu location event and read its resized bounds")


def verify_site_information(smoke, frame, client):
    def site():
        return client.find(client.children(), "Site information", ROLE_PUSH_BUTTON)

    require(client.string(12, "accDescription", site()) == "New tab · No site connection",
            "Blank tab did not expose a no-connection description")
    smoke.navigate(frame, "one")
    # Let the native child tree settle before watching an origin-only update.
    # First navigation creates a WebView and can shift integer MSAA child IDs.
    with loopback_fixture() as second:
        destination = second.url("two")
        with watch_child_event(smoke, frame, EVENT_OBJECT_DESCRIPTIONCHANGE) as received:
            smoke.browser.navigate(frame, destination)
            smoke.wait("the second loopback origin to render", lambda: second.beacons("two")
                       and smoke.browser.state(frame) == ("Astra Fixture Two — Astra", destination))
            child = site()
            smoke.wait("description WinEvent for Site information", lambda: received(child))
        origin = destination.removesuffix("/smoke/two")
        expected = ["HTTP is unencrypted. Avoid entering passwords or payment details.", origin]
        require(client.string(12, "accDescription", child).splitlines() == expected,
                "Site information did not expose the HTTP warning and origin")
        smoke.navigate(frame, "one")
    smoke.passed("Cross-process MSAA retained the site name and announced a changed origin")


def verify_sidebar(smoke, frame, client, address):
    def control(label):
        return client.find(client.children(), label, ROLE_PUSH_BUTTON)

    def state(child):
        return client.integer(14, "accState", child)

    def action(child):
        return client.string(20, "accDefaultAction", child)

    def address_left():
        return edit_rect(smoke, frame, address)["left"]

    horizontal = address_left()
    vertical = control("Vertical tabs")
    require(not state(vertical) & STATE_PRESSED, "Vertical tabs starts pressed in horizontal mode")
    require(action(vertical) == "Use vertical tabs", "Missing action to enable vertical tabs")
    client.invoke(vertical)
    smoke.wait("the address edit to move right of the expanded sidebar",
               lambda: address_left() > horizontal)
    expanded = address_left()
    vertical = control("Vertical tabs")
    require(state(vertical) & STATE_PRESSED, "Vertical tabs lacks pressed state")
    require(action(vertical) == "Use horizontal tabs", "Missing action to restore horizontal tabs")

    def sidebar(pressed, expected_action):
        child = control("Keep tab sidebar collapsed")
        require(bool(state(child) & STATE_PRESSED) == pressed,
                f"Incorrect sidebar preference state for {expected_action}")
        require(action(child) == expected_action, f"Incorrect sidebar action for {expected_action}")
        return child

    toggle = sidebar(False, "Keep sidebar collapsed")
    with watch_child_event(smoke, frame, EVENT_OBJECT_STATECHANGE) as received:
        client.invoke(toggle)
        smoke.wait("the address edit to move left when the sidebar collapses",
                   lambda: address_left() < expanded)
        smoke.wait("state-change WinEvent for the sidebar preference", lambda: received(toggle))
    client.invoke(sidebar(True, "Allow sidebar to expand"))
    smoke.wait("the address edit to return after the sidebar expands",
               lambda: address_left() == expanded)
    sidebar(False, "Keep sidebar collapsed")
    client.invoke(control("Vertical tabs"))
    smoke.wait("the address edit to return to the horizontal layout",
               lambda: address_left() == horizontal)
    smoke.passed("Cross-process MSAA toggled vertical tabs and announced the sidebar preference")


def verify_tab_search_overflow(smoke, frame, client):
    title = TitleBar(smoke, frame)
    _, top, _, bottom = title.bounds(frame)
    height = bottom - top
    wide, narrow = title.px(1250), title.px(600)
    total_tabs = 6
    search_help = "Search open tabs by name, address, or workspace."

    def search_button():
        return client.find(client.children(), "Search tabs", ROLE_PUSH_BUTTON)

    def tab_count():
        return sum(client.integer(13, "accRole", child) == ROLE_PAGE_TAB
                   for child in client.children())

    resize(smoke, frame, wide, height)
    require(tab_count() == 2, "Overflow fixture did not start with two visible tabs")
    for count in range(3, total_tabs + 1):
        button = client.find(client.children(), "New tab", ROLE_PUSH_BUTTON)
        client.invoke(button)
        smoke.wait(f"{count} visible tabs in the wide strip", lambda: tab_count() == count)

    search = search_button()
    require(client.string(12, "accDescription", search) == search_help,
            "Search tabs reported overflow while all tabs fit")
    require(client.string(17, "accKeyboardShortcut", search) == "Ctrl+Shift+A",
            "Search tabs lost its separately exposed shortcut")
    require(client.string(20, "accDefaultAction", search) == "Open",
            "Search tabs did not expose an Open action")

    with watch_child_event(smoke, frame, EVENT_OBJECT_DESCRIPTIONCHANGE) as received:
        resize(smoke, frame, narrow, height)
        smoke.wait("tab overflow in the narrow strip", lambda: 0 < tab_count() < total_tabs)
        # Simple child IDs can change when tabs leave the visible accessibility tree.
        search = search_button()
        smoke.wait("Search tabs overflow description event", lambda: received(search))
        hidden = total_tabs - tab_count()
        expected = ("1 tab is outside the visible strip." if hidden == 1
                    else f"{hidden} tabs are outside the visible strip.")
        require(client.string(12, "accDescription", search) == expected,
                "Search tabs did not expose the number of omitted tabs")

    with watch_child_event(smoke, frame, EVENT_OBJECT_DESCRIPTIONCHANGE) as received:
        resize(smoke, frame, wide, height)
        smoke.wait("all overflowed tabs to return to the wide strip",
                   lambda: tab_count() == total_tabs)
        search = search_button()
        smoke.wait("Search tabs overflow clearance event", lambda: received(search))
        require(client.string(12, "accDescription", search) == search_help,
                "Search tabs retained a stale overflow description")
    smoke.passed("Cross-process MSAA exposed and cleared the Search tabs overflow count")


def verify_suggestions(smoke, frame):
    keyboard = Keyboard(smoke, frame)
    keyboard.key(ord("L"), VK_CONTROL)
    smoke.wait("focus in the address edit", lambda: keyboard.focus() == keyboard.edit)
    search = ctypes.create_unicode_buffer(smoke.server.url(""))
    require(smoke.browser.send(keyboard.edit, WM_SETTEXT, 0, search), "Address edit rejected fixture")

    owner = bind(ctypes.WinDLL("user32"), "GetWindow", wintypes.HWND, wintypes.HWND, UInt)

    def popup():
        matches = []

        @smoke.native.enumerator
        def visit(hwnd, _):
            if (smoke.browser.owns(hwnd) and smoke.native.visible(hwnd)
                    and owner(hwnd, GW_OWNER) == frame):
                kind = ctypes.create_unicode_buffer(64)
                smoke.native.class_name(hwnd, kind, len(kind))
                if kind.value == "Astra.NavigationSuggestions":
                    matches.append(hwnd)
            return True

        smoke.native.enum_windows(visit, 0)
        return matches[0] if matches else None

    window = smoke.wait("the owned suggestion list", popup)
    with client_for(smoke, window) as client:
        require(client.owner() == window, "IOleWindow did not return the suggestion popup")
        require(client.name(0) == "Address suggestions", "Incorrect suggestion list name")
        require(client.integer(13, "accRole", 0) == ROLE_LIST, "Incorrect suggestion list role")
        count = Long()
        check(method(client.obj, 8, ctypes.POINTER(Long))(client.obj, byref(count)), "accChildCount")
        destinations = {
            client.string(11, "accValue", child): child for child in range(1, count.value + 1)
        }
        require(all(smoke.server.url(page) in destinations for page in ("one", "two")),
                "Address list omitted fixture destinations")
        one, two = (destinations[smoke.server.url(page)] for page in ("one", "two"))
        require(client.name(one).endswith("Astra Fixture One"), "Incorrect suggestion name")
        require(client.integer(13, "accRole", one) == ROLE_LIST_ITEM, "Incorrect suggestion row role")
        require(client.string(20, "accDefaultAction", one) == "Open", "Missing suggestion action")
        require(client.integer(19, "accSelection", empty=True) is None, "Initial selection exists")
        with watch_child_event(smoke, window, EVENT_OBJECT_SELECTION) as received:
            keyboard.key(VK_DOWN)
            smoke.wait("selection WinEvent for the keyboard-highlighted row", lambda: received(1))
        require(client.integer(19, "accSelection") == 1, "Down did not select the first row")
        client.select(two, TAKE_SELECTION)
        require(client.integer(19, "accSelection") == two, "MSAA selection did not move")
        require(client.integer(14, "accState", two) & STATE_SELECTED, "Selected state is missing")
        require(not client.integer(14, "accState", one) & STATE_SELECTED, "Stale selected state")
        require(keyboard.focus() == keyboard.edit, "Selection moved focus out of the address edit")
        client.select(one, TAKE_SELECTION)
        client.invoke(one)
        smoke.page(frame, "one")
        smoke.wait("the suggestion list to dismiss after invocation", lambda: popup() is None)
        check(method(client.obj, 8, ctypes.POINTER(Long))(client.obj, byref(count)), "accChildCount")
        require(count.value == 0, "Dismissed list retained stale children")
    smoke.passed("Cross-process MSAA tracked keyboard selection and opened an address suggestion")


def run(smoke):
    (frame,) = smoke.wait("one owned browser window", lambda: smoke.window_count(1))
    smoke.blank_tab(frame)
    with client_for(smoke, frame) as client:
        require(client.owner() == frame, "IOleWindow did not return the owned frame")
        verify_site_information(smoke, frame, client)
        address = smoke.browser.address(frame)
        require(address, "Owned frame does not have a native address edit")
        ids = client.children(verify_address=address)
        new_tab = client.find(ids, "New tab", ROLE_PUSH_BUTTON)
        require(client.string(17, "accKeyboardShortcut", new_tab) == "Ctrl+T",
                "New tab shortcut was not exposed separately as Ctrl+T")
        client.invoke(new_tab)
        smoke.blank_tab(frame)
        smoke.navigate(frame, "two")
        smoke.passed("Cross-process MSAA enumerated mixed children and invoked New tab")

        def tabs():
            children = client.children()
            return tuple(
                client.find(children, f"Astra Fixture {name}", ROLE_PAGE_TAB)
                for name in ("One", "Two")
            )

        one, two = tabs()
        client.select(one, TAKE_FOCUS)
        client.verify_selection(selected=two, focused=one, other=one)
        smoke.page(frame, "two")
        smoke.passed("Focus alone preserved the visible tab selection")
        client.select(two, TAKE_FOCUS)
        client.verify_selection(selected=two, focused=two, other=one)
        client.select(one, TAKE_SELECTION)
        smoke.page(frame, "one")
        one, two = tabs()
        client.verify_selection(selected=one, focused=two, other=two)
        smoke.passed("Selection alone changed the visible tab and preserved painted focus")

        client.select(one, TAKE_FOCUS)
        client.verify_selection(selected=one, focused=one, other=two)
        client.select(two, TAKE_FOCUS | TAKE_SELECTION)
        smoke.page(frame, "two")
        one, two = tabs()
        client.verify_selection(selected=two, focused=two, other=one)
        smoke.passed("Combined MSAA selection and focus stayed on the chosen painted tab")
        verify_location_events(smoke, frame, client)
        verify_sidebar(smoke, frame, client, address)
    verify_suggestions(smoke, frame)
    with client_for(smoke, frame) as client:
        verify_tab_search_overflow(smoke, frame, client)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/msaa-live"))
    parser.add_argument("--timeout", type=float, default=10)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(Pointer) != 8 or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable and use 64-bit Python")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)

    failure = None
    with (
        tempfile.TemporaryDirectory(prefix="astra-msaa-", ignore_cleanup_errors=True) as profile,
        loopback_fixture() as server,
    ):
        smoke = Smoke(args, Path(profile).resolve(), server)
        watchdog = None
        try:
            smoke.start(restore=False)
            # A blocked COM call can outlast the individual fixture waits.
            watchdog = Timer(max(60, 6 * args.timeout), smoke.browser.kill)
            watchdog.daemon = True
            watchdog.start()
            run(smoke)
        except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
            failure = str(error)
            print(f"FAIL  {failure}", file=sys.stderr)
        finally:
            if watchdog:
                watchdog.cancel()
            if smoke.browser:
                smoke.browser.cleanup()
    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed" if failure else "passed",
        "checks": smoke.checks,
        "failure": failure,
    }
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(failure is not None)


if __name__ == "__main__":
    sys.exit(main())
