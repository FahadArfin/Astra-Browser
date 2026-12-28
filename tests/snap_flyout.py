"""Read the Windows shell's Snap Layouts accessibility surface without invoking it."""

from contextlib import ExitStack
import ctypes
from ctypes import wintypes as w
from pathlib import Path
import time

from msaa_live import Long, Pointer, S_FALSE, S_OK, Variant, check, guid, method, reference
from smoke import SmokeFailure, bind, win_error


HOST_CLASSES = {
    "XamlExplorerHostIslandWindow",
    "XamlExplorerHostIslandWindow_WASDK",
    "Xaml_WindowedPopupClass",
    "Microsoft.UI.Content.PopupWindowSiteBridge",
    "Windows.UI.Core.CoreWindow",
}
SHELL_SYSTEM_EXES = {"shellhost.exe", "shellhost_uia.exe"}
SHELL_APP_EXES = {"shellexperiencehost.exe", "shellhost.exe", "shellhost_uia.exe"}
# These names and IDs are present in the SnapLayout package's resources. The
# English accessible name is a fallback when the provider omits the XAML ID.
PICKER_ID = (
    "SnapLayoutPickerUserControl", "SnapLayoutPickerControl",
    "SnapLayout.SnapLayoutPickerControl", "SnapFlyoutControl",
)
PICKER_NAME = "Snap Layouts Menu"

# COM interface IDs, property IDs, and vtable order follow UIAutomationClient.h.
CLSID_CUI_AUTOMATION8 = "e22ad333-b25f-460c-83d0-0581107395c9"
IID_UI_AUTOMATION2 = "34723aff-0c9d-49d0-9896-7ab52df8cd8a"
TREE_SCOPE_SUBTREE = 7
UIA_NAME = 30005
UIA_AUTOMATION_ID = 30011
UIA_CLASS_NAME = 30012
UIA_IS_OFFSCREEN = 30022
VT_BSTR, VT_BOOL = 8, 11


def inspect_picker(hwnd):
    ole = ctypes.WinDLL("ole32")
    strings = ctypes.WinDLL("oleaut32")
    initialize = bind(ole, "CoInitializeEx", Long, Pointer, w.DWORD)
    uninitialize = bind(ole, "CoUninitialize", None)
    create = bind(ole, "CoCreateInstance", Long, Pointer, Pointer, w.DWORD, Pointer,
                  ctypes.POINTER(Pointer))
    alloc_string = bind(strings, "SysAllocString", Pointer, w.LPCWSTR)
    free_string = bind(strings, "SysFreeString", None, Pointer)
    string_length = bind(strings, "SysStringLen", w.UINT, Pointer)

    try:
        check(initialize(None, 0), "CoInitializeEx(MTA)", (S_OK, S_FALSE))
        try:
            automation = Pointer()
            check(create(guid(CLSID_CUI_AUTOMATION8), None, 1, guid(IID_UI_AUTOMATION2),
                         ctypes.byref(automation)), "CoCreateInstance(CUIAutomation8)")
            with reference(automation, "CoCreateInstance(CUIAutomation8)"):
                # IUIAutomation2 bounds remote provider calls. This is local to the UIA client.
                check(method(automation, 61, w.DWORD)(automation, 1000), "UIA ConnectionTimeout")
                check(method(automation, 63, w.DWORD)(automation, 1500), "UIA TransactionTimeout")
                return read_picker(automation, hwnd, alloc_string, free_string, string_length)
        finally:
            uninitialize()
    except (OSError, SmokeFailure) as error:
        return {"matched": False, "error": str(error)}


def read_picker(automation, hwnd, alloc_string, free_string, string_length):
    out_pointer = ctypes.POINTER(Pointer)
    root = Pointer()
    check(method(automation, 6, w.HWND, out_pointer)(automation, hwnd, ctypes.byref(root)),
          "UIA ElementFromHandle")
    with reference(root, "UIA ElementFromHandle"), ExitStack() as stack:
        create_property = method(automation, 23, ctypes.c_int, Variant, out_pointer)

        def property_condition(property_id, value):
            condition = Pointer()
            check(create_property(automation, property_id, value, ctypes.byref(condition)),
                  "UIA CreatePropertyCondition")
            return stack.enter_context(reference(condition, "UIA CreatePropertyCondition"))

        identities = []
        picker_properties = [(UIA_NAME, PICKER_NAME)]
        for picker_id in PICKER_ID:
            picker_properties.extend(((UIA_AUTOMATION_ID, picker_id), (UIA_CLASS_NAME, picker_id)))
        for property_id, value in picker_properties:
            text = alloc_string(value)
            if not text:
                raise SmokeFailure("UI Automation could not allocate a picker identity")
            try:
                identities.append(property_condition(property_id, Variant(kind=VT_BSTR, object=text)))
            finally:
                free_string(text)

        conditions = (Pointer * len(identities))(*[condition.value for condition in identities])
        identity = Pointer()
        check(method(automation, 30, out_pointer, ctypes.c_int, out_pointer)(
            automation, conditions, len(conditions), ctypes.byref(identity),
        ), "UIA CreateOrConditionFromNativeArray")
        stack.enter_context(reference(identity, "UIA CreateOrConditionFromNativeArray"))

        visible = property_condition(UIA_IS_OFFSCREEN, Variant(kind=VT_BOOL))
        match = Pointer()
        check(method(automation, 25, Pointer, Pointer, out_pointer)(
            automation, visible, identity, ctypes.byref(match),
        ), "UIA CreateAndCondition")
        stack.enter_context(reference(match, "UIA CreateAndCondition"))

        element = Pointer()
        check(method(root, 5, ctypes.c_int, Pointer, out_pointer)(
            root, TREE_SCOPE_SUBTREE, match, ctypes.byref(element),
        ), "UIA FindFirst")
        if not element:
            return {"matched": False}

        with reference(element, "UIA FindFirst"):
            provider = ctypes.c_int()
            rect = w.RECT()
            check(method(element, 20, ctypes.POINTER(ctypes.c_int))(
                element, ctypes.byref(provider),
            ), "UIA CurrentProcessId")
            check(method(element, 43, ctypes.POINTER(w.RECT))(
                element, ctypes.byref(rect),
            ), "UIA CurrentBoundingRectangle")

            def read_string(slot, label):
                text = Pointer()
                check(method(element, slot, out_pointer)(
                    element, ctypes.byref(text),
                ), f"UIA {label}")
                if not text:
                    return ""
                try:
                    return ctypes.wstring_at(text, string_length(text))
                finally:
                    free_string(text)

            name = read_string(23, "CurrentName")
            automation_id = read_string(29, "CurrentAutomationId")
            control_class = read_string(30, "CurrentClassName")
            if name != PICKER_NAME and automation_id not in PICKER_ID and control_class not in PICKER_ID:
                return {"matched": False, "error": "The UI Automation element changed during the read"}
            return {
                "matched": True,
                "automation_id": automation_id,
                "control_class": control_class,
                "named_picker": name == PICKER_NAME,
                "provider_pid": provider.value,
                "bounds": (rect.left, rect.top, rect.right, rect.bottom),
            }


class FlyoutProbe:
    def __init__(self, native, desktop, title, anchor):
        self.native = native
        self.desktop = desktop
        self.title = title
        self.anchor = anchor
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        windows_dir = bind(kernel, "GetSystemWindowsDirectoryW", w.UINT, w.LPWSTR, w.UINT)
        buffer = ctypes.create_unicode_buffer(32768)
        length = windows_dir(buffer, len(buffer))
        if not 0 < length < len(buffer):
            raise win_error("GetSystemWindowsDirectoryW")
        self.windows = Path(buffer.value)
        self.open_process = bind(kernel, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        self.image_path = bind(kernel, "QueryFullProcessImageNameW", w.BOOL, w.HANDLE, w.DWORD,
                               w.LPWSTR, ctypes.POINTER(w.DWORD))
        self.close = bind(kernel, "CloseHandle", w.BOOL, w.HANDLE)
        self.attempts = {}
        self.initial = {hwnd: bounds for hwnd, _, bounds in self.host_windows()}

    def shell_image(self, pid):
        handle = self.open_process(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            return None
        try:
            buffer = ctypes.create_unicode_buffer(32768)
            length = w.DWORD(len(buffer))
            if not self.image_path(handle, 0, buffer, ctypes.byref(length)):
                return None
            path = Path(buffer.value)
        finally:
            self.close(handle)
        if path == self.windows / "explorer.exe":
            return path.name
        if path.parent == self.windows / "System32" and path.name.casefold() in SHELL_SYSTEM_EXES:
            return path.name
        if path.is_relative_to(self.windows / "SystemApps") and path.name.casefold() in SHELL_APP_EXES:
            return path.name
        return None

    def host_windows(self):
        candidates = []
        x, y = self.anchor
        px = self.title.px

        @self.native.enumerator
        def visit(hwnd, _):
            if not self.native.visible(hwnd):
                return True
            name = ctypes.create_unicode_buffer(128)
            if not self.native.class_name(hwnd, name, len(name)):
                return True
            cloaked = w.DWORD()
            if self.desktop.dwm_attribute(hwnd, 14, ctypes.byref(cloaked), ctypes.sizeof(cloaked)) or cloaked.value:
                return True
            rect = w.RECT()
            if self.desktop.dwm_attribute(hwnd, 9, ctypes.byref(rect), ctypes.sizeof(rect)):
                return True
            if (
                px(80) <= rect.right - rect.left <= px(850)
                and px(32) <= rect.bottom - rect.top <= px(650)
                and rect.left - px(120) <= x <= rect.right + px(120)
                and rect.top - px(90) <= y <= rect.bottom + px(90)
            ):
                candidates.append((hwnd, name.value, (rect.left, rect.top, rect.right, rect.bottom)))
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        candidates.sort(key=lambda item: item[1] not in HOST_CLASSES)
        return candidates

    def read(self, diagnostics):
        for hwnd, window_class, bounds in self.host_windows():
            if self.initial.get(hwnd) == bounds:
                continue
            pid = self.native.pid(hwnd)
            if not pid or not (image := self.shell_image(pid)):
                continue

            # Force a second read if the HWND was still creating its UIA tree.
            now = time.monotonic()
            count, last = self.attempts.get(hwnd, (0, 0))
            if count >= 2 or now - last < 0.5 or len(diagnostics) >= 8:
                continue
            self.attempts[hwnd] = count + 1, now
            result = inspect_picker(hwnd)
            record = {"host": image, "window_class": window_class, "window_bounds": bounds, **result}
            diagnostics.append(record)
            host_still_present = self.native.visible(hwnd) and self.native.pid(hwnd) == pid
            provider_pid = result.get("provider_pid")
            if result.get("matched") and host_still_present and (
                provider_pid == pid or provider_pid and self.shell_image(provider_pid)
            ):
                return hwnd, record
        return None
