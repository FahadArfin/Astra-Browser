"""Load the companion through the stock Chromium extensions page on Windows."""

import ctypes
from ctypes import wintypes
from pathlib import Path
import re
import time
from uuid import uuid4

from msaa_live import Long, Pointer, S_FALSE, S_OK, UInt, byref, check, guid, method, reference
from smoke import Browser, Native, SmokeFailure, WM_GETTEXT, WM_SETTEXT, bind
from wizard import EDIT1, FILENAME_COMBO, IDOK, assert_equal


GA_ROOT = 2
GA_ROOTOWNER = 3
COINIT_MULTITHREADED = 0
CLSCTX_INPROC_SERVER = 1
CLSID_CUI_AUTOMATION = "ff48dba4-60ef-4201-aa87-54103eef594e"
IID_UI_AUTOMATION = "30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"
IID_INVOKE_PATTERN = "fb377fbe-8ea6-46d5-9c73-6499642d3059"
UIA_INVOKE_PATTERN = 10000


def invoke_button(hwnd, verify_target):
    ole = ctypes.WinDLL("ole32")
    initialize = bind(ole, "CoInitializeEx", Long, Pointer, UInt)
    uninitialize = bind(ole, "CoUninitialize", None)
    create = bind(ole, "CoCreateInstance", Long, Pointer, Pointer, UInt, Pointer,
                  ctypes.POINTER(Pointer))

    check(initialize(None, COINIT_MULTITHREADED), "CoInitializeEx", (S_OK, S_FALSE))
    try:
        automation = Pointer()
        check(create(guid(CLSID_CUI_AUTOMATION), None, CLSCTX_INPROC_SERVER, guid(IID_UI_AUTOMATION),
                     byref(automation)), "CoCreateInstance(CUIAutomation)")
        with reference(automation, "CoCreateInstance(CUIAutomation)"):
            element = Pointer()
            verify_target(hwnd)
            element_from_handle = method(automation, 6, wintypes.HWND, ctypes.POINTER(Pointer))
            check(element_from_handle(automation, hwnd, byref(element)), "UIA ElementFromHandle")
            with reference(element, "UIA ElementFromHandle"):
                pattern = Pointer()
                current_pattern_as = method(element, 14, Long, Pointer, ctypes.POINTER(Pointer))
                check(current_pattern_as(element, UIA_INVOKE_PATTERN, guid(IID_INVOKE_PATTERN),
                                         byref(pattern)), "UIA GetCurrentPatternAs(Invoke)")
                with reference(pattern, "UIA GetCurrentPatternAs(Invoke)"):
                    verify_target(hwnd)
                    check(method(pattern, 3)(pattern), "UIA Select Folder Invoke")
    finally:
        uninitialize()


class ExtensionFolderPicker(Browser):
    """Use only the common dialog owned by the marked fixture browser window."""

    def __init__(self, page, timeout):
        self.native = Native()
        self.timeout = timeout
        self.dialog = None
        self.dialog_pid = None
        user = ctypes.WinDLL("user32", use_last_error=True)
        hwnd = wintypes.HWND
        self.get_ancestor = bind(user, "GetAncestor", hwnd, hwnd, wintypes.UINT)
        self.get_parent = bind(user, "GetParent", hwnd, hwnd)
        self.is_child = bind(user, "IsChild", wintypes.BOOL, hwnd, hwnd)
        self.is_enabled = bind(user, "IsWindowEnabled", wintypes.BOOL, hwnd)
        self.is_window = bind(user, "IsWindow", wintypes.BOOL, hwnd)
        self.control_id = bind(user, "GetDlgCtrlID", ctypes.c_int, hwnd)
        self.enum_children = bind(
            user, "EnumChildWindows", wintypes.BOOL, hwnd,
            self.native.enumerator, wintypes.LPARAM,
        )

        token = f"Astra companion fixture {uuid4().hex}"
        page.bring_to_front()
        page.evaluate("(title) => { document.title = title; }", token)
        self.frame = self.wait("the marked fixture browser window", lambda: self.find(
            lambda candidate: self.class_name(candidate) == "Chrome_WidgetWin_1"
            and token in self.caption(candidate)
        ))
        self.frame_pid = self.native.pid(self.frame)
        if not self.frame_pid:
            raise SmokeFailure("The marked fixture browser window has closed")

    def wait(self, description, find):
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            if result := find():
                return result
            time.sleep(0.05)
        raise SmokeFailure(f"Timed out waiting for {description}")

    def find(self, matches, parent=None):
        windows = []

        @self.native.enumerator
        def visit(window, _):
            if self.native.visible(window) and matches(window):
                windows.append(window)
            return True

        if parent is None:
            self.native.enum_windows(visit, 0)
        else:
            self.enum_children(parent, visit, 0)
        if len(windows) > 1:
            raise SmokeFailure("More than one window matched a fixture dialog or control")
        return next(iter(windows), None)

    def class_name(self, hwnd):
        name = ctypes.create_unicode_buffer(128)
        self.native.class_name(hwnd, name, len(name))
        return name.value

    def caption(self, hwnd):
        title = ctypes.create_unicode_buffer(256)
        self.native.window_title(hwnd, title, len(title))
        return title.value

    def owned_dialog(self, window):
        # Chromium can host the common dialog in a shell utility process.
        # The root owner identifies its browser window across that process boundary.
        return (self.native.pid(self.frame) == self.frame_pid
                and self.get_ancestor(window, GA_ROOT) == window
                and self.get_ancestor(window, GA_ROOTOWNER) == self.frame)

    def owns(self, hwnd):
        if (not self.dialog or self.native.pid(self.dialog) != self.dialog_pid
                or not self.owned_dialog(self.dialog)):
            return False
        return hwnd == self.dialog or (self.is_child(self.dialog, hwnd)
                                       and self.get_ancestor(hwnd, GA_ROOT) == self.dialog)

    def is_folder_edit(self, hwnd):
        if not self.owns(hwnd) or self.class_name(hwnd) != "Edit" or not self.is_enabled(hwnd):
            return False
        if self.control_id(hwnd) == EDIT1:
            return True
        parent = self.get_parent(hwnd)
        while parent and parent != self.dialog and self.owns(parent):
            if self.control_id(parent) == FILENAME_COMBO:
                return True
            parent = self.get_parent(parent)
        return False

    def is_select_button(self, hwnd):
        return (self.owns(hwnd) and self.class_name(hwnd) == "Button"
                and self.control_id(hwnd) == IDOK and self.is_enabled(hwnd))

    def choose(self, folder):
        folder = folder.resolve(strict=True)
        self.dialog = self.wait("the fixture browser's Load unpacked folder dialog", lambda: self.find(
            lambda window: self.class_name(window) == "#32770" and self.owned_dialog(window)
        ))
        self.dialog_pid = self.native.pid(self.dialog)
        edit = self.wait("the fixture browser's folder field", lambda: self.find(
            self.is_folder_edit, parent=self.dialog
        ))
        folder_text = ctypes.create_unicode_buffer(str(folder))
        accepted = self.send(edit, WM_SETTEXT, 0, folder_text)
        assert_equal(accepted, 1, "Folder dialog accepted the companion directory")

        def verify_target(hwnd):
            if not self.is_select_button(hwnd) or not self.is_folder_edit(edit):
                raise SmokeFailure("The fixture dialog's selection controls changed")
            value = ctypes.create_unicode_buffer(len(folder_text) + 1)
            self.send(edit, WM_GETTEXT, len(value), value)
            if Path(value.value) != folder:
                raise SmokeFailure("The fixture dialog's folder field lost the companion directory")

        select = self.wait("the fixture browser's Select Folder button", lambda: self.find(
            self.is_select_button, parent=self.dialog,
        ))
        print("Invoking Select Folder on the owned fixture dialog", flush=True)
        invoke_button(select, verify_target)
        self.wait("the fixture browser's folder dialog to close",
                  lambda: not self.is_window(self.dialog))
        print("The fixture folder picker closed", flush=True)


def verify_disposable_profile(page, source, profile):
    page.goto(source.VERSION_URL)
    profile_path = page.locator("#profile_path").filter(has_text=re.compile(r"\S"))
    actual_profile = Path(profile_path.inner_text().strip())
    if actual_profile.parent != profile:
        raise SmokeFailure("The installed browser is outside the fixture user data directory")
    expected_directory = getattr(source, "PROFILE_DIRECTORY", None)
    if expected_directory is not None and actual_profile.name != expected_directory:
        raise SmokeFailure("The installed browser did not use the expected fixture profile")
    version = page.locator("#version").inner_text().strip()
    if not version:
        raise SmokeFailure("The installed browser's version page returned no version")
    return version


def install_companion(page, source, folder, timeout):
    page.goto(source.EXTENSIONS_URL)
    load = page.locator(source.LOAD_UNPACKED)
    developer = page.locator(source.DEVELOPER_TOGGLE)
    developer.wait_for(state="visible")
    checked = developer.get_attribute("aria-checked")
    if checked == "false" or (checked is None and not load.is_visible()):
        if not developer.is_enabled():
            raise SmokeFailure(f"{source.LABEL} has disabled its developer mode control")
        developer.click()
    load.wait_for(state="visible")
    picker = ExtensionFolderPicker(page, timeout)
    load.click()
    picker.choose(folder)
