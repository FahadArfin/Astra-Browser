"""Invoke the Save action only in the disposable WebView2 fixture's prompt."""

from contextlib import ExitStack, contextmanager
import ctypes
from ctypes import wintypes as w
import multiprocessing
import re
import time

from msaa_live import Long, Pointer, S_FALSE, S_OK, UInt, Variant, byref, check, guid, method, reference, require
from smoke import Native, SmokeFailure, bind
from wheel_live import GA_ROOT, Input, MouseInput, WheelInput


# Native UI Automation client interfaces and vtable slots from UIAutomationClient.h.
CLSID_CUI_AUTOMATION8 = "e22ad333-b25f-460c-83d0-0581107395c9"
IID_UI_AUTOMATION2 = "34723aff-0c9d-49d0-9896-7ab52df8cd8a"
IID_INVOKE_PATTERN = "fb377fbe-8ea6-46d5-9c73-6499642d3059"
UIA_INVOKE_PATTERN = 10000
UIA_CONTROL_TYPE, UIA_NAME, UIA_ENABLED, UIA_OFFSCREEN = 30003, 30005, 30010, 30022
UIA_INVOKE_AVAILABLE = 30031
UIA_BUTTON, UIA_LINK, UIA_TEXT, UIA_SPLIT_BUTTON = 50000, 50005, 50020, 50031
VT_BOOL = 11
TREE_ELEMENT_AND_DESCENDANTS = 0x7
GA_ROOTOWNER = 3
GET_CACHED_CHILDREN = 19
GET_CACHED_CONTROL_TYPE, GET_CACHED_NAME, GET_CACHED_ENABLED, GET_CACHED_OFFSCREEN = 53, 55, 60, 70
SAVE = {"save", "save password", "save this password", "save and fill", "save to this device",
        "save on this device", "save password to this device"}
ACKNOWLEDGE_SAVE = "got it"
DECLINE_SAVE = "not now"
PROMPT_ACTIONS = SAVE | {ACKNOWLEDGE_SAVE, DECLINE_SAVE, "never", "never for this site", "don't save", "cancel", "close"}
HEADING = re.compile(r"(?i)^(save (?:this |your )?password\??|would you like to save (?:this|your) "
                     r"password\??|microsoft edge will save and fill your password\b.*)$")
QUERY_SECONDS = 18


class PromptWindows:
    def __init__(self, host, host_pid, broker_pid):
        self.host = host
        self.host_pid = host_pid
        self.pids = {host_pid, broker_pid}
        self.native = Native()
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.enum_children = bind(user, "EnumChildWindows", w.BOOL, w.HWND, self.native.enumerator, w.LPARAM)
        self.root_owner = bind(user, "GetAncestor", w.HWND, w.HWND, w.UINT)
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)

    def roots(self):
        require(self.native.pid(self.host) == self.host_pid and self.native.visible(self.host),
                "The credential fixture host is no longer available")
        owned_popups = []
        children = []

        @self.native.enumerator
        def collect_popup(hwnd, _):
            if hwnd != self.host and self.native.pid(hwnd) in self.pids and self.native.visible(hwnd):
                owned_popups.append(hwnd)
            return True

        @self.native.enumerator
        def collect_child(hwnd, _):
            if self.native.pid(hwnd) in self.pids and self.native.visible(hwnd):
                children.append(hwnd)
            return True

        require(self.native.enum_windows(collect_popup, 0), "Could not enumerate the hosted fixture popup windows")
        self.enum_children(self.host, collect_child, 0)
        return list(dict.fromkeys([*owned_popups, *reversed(children), self.host]))

    def can_invoke(self, hwnd):
        foreground = self.foreground()
        return (self.native.pid(self.host) == self.host_pid and self.native.pid(hwnd) in self.pids
                and self.native.visible(hwnd) and (foreground in (self.host, hwnd) or (
                    self.native.pid(foreground) in self.pids
                    and self.root_owner(foreground, GA_ROOTOWNER) == self.host)))

    def click(self, hwnd, point):
        pointer = WheelInput()
        bounds = w.RECT()
        require(self.native.window_rect(hwnd, byref(bounds))
                and bounds.left <= point.x < bounds.right and bounds.top <= point.y < bounds.bottom,
                "The Save action's point is outside the owned prompt window")
        original = pointer.cursor()
        position = point.x, point.y
        try:
            require(pointer.move(*position), "Could not move to the Save action")
            hit = pointer.hit(point)
            root = pointer.root(hit, GA_ROOT) if hit else None
            require(self.can_invoke(hwnd) and hit and self.native.pid(hit) in self.pids
                    and root in (self.host, pointer.root(hwnd, GA_ROOT))
                    and pointer.cursor() == position, "The Save action is covered by another window")
            clicks = (Input * 2)(Input(mouse=MouseInput(flags=0x0002)), Input(mouse=MouseInput(flags=0x0004)))
            sent = pointer.send(len(clicks), clicks, ctypes.sizeof(Input))
            if sent == 1:
                pointer.send(1, byref(clicks[1]), ctypes.sizeof(Input))
            require(sent == len(clicks), "Windows did not deliver the Save click")
        finally:
            if pointer.cursor() == position:
                pointer.move(*original)


@contextmanager
def automation_client():
    ole = ctypes.WinDLL("ole32")
    initialize = bind(ole, "CoInitializeEx", Long, Pointer, UInt)
    uninitialize = bind(ole, "CoUninitialize", None)
    create = bind(ole, "CoCreateInstance", Long, Pointer, Pointer, UInt, Pointer, ctypes.POINTER(Pointer))
    check(initialize(None, 0), "Initialize the fixture UIA client in an MTA", (S_OK, S_FALSE))
    try:
        automation = Pointer()
        check(create(guid(CLSID_CUI_AUTOMATION8), None, 1, guid(IID_UI_AUTOMATION2), byref(automation)),
              "Create the native UIA client")
        with reference(automation, "Native UIA client"):
            check(method(automation, 59, w.BOOL)(automation, False), "Disable implicit UIA focus changes")
            check(method(automation, 61, w.DWORD)(automation, 500), "Set the UIA connection timeout")
            check(method(automation, 63, w.DWORD)(automation, 1400), "Set the UIA transaction timeout")
            yield automation
    finally:
        uninitialize()


def cached_property(element, slot, ctype):
    output = ctype()
    check(method(element, slot, ctypes.POINTER(ctype))(element, byref(output)), "Read cached prompt metadata")
    return output.value


class PromptAutomation:
    def __init__(self, automation):
        self.automation = automation
        strings = ctypes.WinDLL("oleaut32")
        self.free = bind(strings, "SysFreeString", None, Pointer)
        self.clear = bind(strings, "VariantClear", Long, ctypes.POINTER(Variant))

    def name(self, element):
        string = cached_property(element, GET_CACHED_NAME, Pointer)
        try:
            return " ".join(ctypes.wstring_at(string).split()) if string else ""
        finally:
            self.free(string)

    def choices(self, root, references):
        pending = [root]
        actions = []
        clickable = []
        caption_targets = []
        acknowledgements = []
        labels = set()
        heading_seen = False
        decline_seen = False
        visited = 0
        node_budget = 256
        while pending:
            visited += 1
            require(visited <= node_budget, "The cached fixture prompt scope exceeded its node budget")
            element = pending.pop()
            if not cached_property(element, GET_CACHED_OFFSCREEN, w.BOOL):
                name = self.name(element)
                heading_seen |= bool(HEADING.fullmatch(name))
                caption = re.sub(r"&(?=\w)", "", name).casefold().rstrip(".… ")
                if caption in PROMPT_ACTIONS:
                    # Report only predefined prompt captions and numeric roles.
                    role = cached_property(element, GET_CACHED_CONTROL_TYPE, Long)
                    enabled = bool(cached_property(element, GET_CACHED_ENABLED, w.BOOL))
                    invoke = self.invoke_available(element)
                    labels.add(f"{caption}/{role}/enabled={enabled}/invoke={invoke}")
                    if enabled and caption in SAVE:
                        if invoke:
                            actions.append(element)
                        elif role in (UIA_BUTTON, UIA_LINK, UIA_SPLIT_BUTTON):
                            clickable.append(element)
                        elif role == UIA_TEXT and caption == "save":
                            caption_targets.append(element)
                    if enabled and role in (UIA_BUTTON, UIA_SPLIT_BUTTON):
                        if caption == DECLINE_SAVE:
                            decline_seen = True
                        elif caption == ACKNOWLEDGE_SAVE:
                            acknowledgements.append(element)
            children = Pointer()
            check(method(element, GET_CACHED_CHILDREN, ctypes.POINTER(Pointer))(element, byref(children)),
                  "Read cached prompt children")
            if children.value:
                with reference(children, "Cached prompt children"):
                    count = cached_property(children, 3, ctypes.c_int)
                    require(0 <= count <= node_budget - visited - len(pending), "The cached prompt contains too many children")
                    for index in range(count):
                        child = Pointer()
                        check(method(children, 4, ctypes.c_int, ctypes.POINTER(Pointer))(
                            children, index, byref(child)), "Read a cached prompt child")
                        pending.append(references.enter_context(reference(child, "Cached prompt child")))
        # Some WebView2 Save Password prompts label the affirmative button "Got it".
        # Require the password heading and its "Not now" alternative in the same owned scope.
        if not (heading_seen and decline_seen):
            acknowledgements.clear()
        return heading_seen, actions or clickable or acknowledgements or caption_targets, labels

    def invoke_available(self, element):
        # VARIANT layout is shared with the MSAA client. No Value properties are read.
        value = Variant()
        try:
            check(method(element, 12, Long, ctypes.POINTER(Variant))(
                element, UIA_INVOKE_AVAILABLE, byref(value)), "Read cached Invoke availability")
            return value.kind == VT_BOOL and bool(value.integer & 0xffff)
        finally:
            self.clear(byref(value))

    def invoke(self, hwnd, windows):
        with ExitStack() as references:
            root = Pointer()
            check(method(self.automation, 6, w.HWND, ctypes.POINTER(Pointer))(
                self.automation, hwnd, byref(root)), "Get UIA element for the owned window")
            references.enter_context(reference(root, "Owned window UIA element"))
            request = Pointer()
            check(method(self.automation, 20, ctypes.POINTER(Pointer))(
                self.automation, byref(request)), "Create a prompt metadata cache")
            references.enter_context(reference(request, "Prompt metadata cache"))
            for prop in (UIA_NAME, UIA_CONTROL_TYPE, UIA_ENABLED, UIA_OFFSCREEN, UIA_INVOKE_AVAILABLE):
                check(method(request, 3, Long)(request, prop), "Add a prompt metadata property to the cache")
            check(method(request, 7, Long)(request, TREE_ELEMENT_AND_DESCENDANTS), "Set the owned prompt scope")
            condition = Pointer()
            check(method(self.automation, 17, ctypes.POINTER(Pointer))(
                self.automation, byref(condition)), "Get the raw UIA view for the owned window")
            references.enter_context(reference(condition, "Raw UIA view"))
            check(method(request, 9, Pointer)(request, condition), "Include the raw prompt controls")
            cached = Pointer()
            check(method(root, 9, Pointer, ctypes.POINTER(Pointer))(
                root, request, byref(cached)), "Cache the owned window's prompt metadata")
            references.enter_context(reference(cached, "Cached owned window scope"))
            heading_seen, actions, labels = self.choices(cached, references)
            if not heading_seen or len(actions) != 1:
                return False, heading_seen, bool(actions), labels

            require(windows.can_invoke(hwnd), "The credential fixture lost the owned prompt before Save")
            action = actions[0]
            if self.invoke_available(action):
                pattern = Pointer()
                check(method(action, 14, Long, Pointer, ctypes.POINTER(Pointer))(
                    action, UIA_INVOKE_PATTERN, guid(IID_INVOKE_PATTERN), byref(pattern)), "Get the prompt's Save action")
                with reference(pattern, "Prompt Save action"):
                    check(method(pattern, 3)(pattern), "Invoke the owned WebView2 Save action")
            else:
                point, available = w.POINT(), w.BOOL()
                check(method(action, 84, ctypes.POINTER(w.POINT), ctypes.POINTER(w.BOOL))(
                    action, byref(point), byref(available)), "Get the verified Save action's click point")
                if not available.value:
                    bounds = w.RECT()
                    check(method(action, 43, ctypes.POINTER(w.RECT))(action, byref(bounds)),
                          "Get the visible Save action's bounds")
                    require(bounds.left < bounds.right and bounds.top < bounds.bottom,
                            "The visible Save action has no click target")
                    point = w.POINT((bounds.left + bounds.right) // 2, (bounds.top + bounds.bottom) // 2)
                windows.click(hwnd, point)
            return True, True, True, labels


def inspect_prompt(results, hwnd, host_pid, broker_pid):
    try:
        with automation_client() as automation:
            windows = PromptWindows(hwnd, host_pid, broker_pid)
            inspector = PromptAutomation(automation)
            deadline = time.monotonic() + QUERY_SECONDS
            inspected, failed = set(), set()
            heading_seen = action_seen = False
            labels = set()
            error = "none"

            def diagnostic():
                actions = ", ".join(sorted(labels)) or "none"
                return (f"cached scopes {len(inspected)}, provider errors {len(failed)}, prompt heading {heading_seen}, "
                        f"Save action {action_seen}; known labels: {actions}; {error}")

            while time.monotonic() < deadline:
                for root in windows.roots():
                    if time.monotonic() >= deadline:
                        break
                    results.send(("searching", diagnostic()))
                    try:
                        invoked, heading, action, found_labels = inspector.invoke(root, windows)
                        inspected.add(root)
                        heading_seen |= heading
                        action_seen |= action
                        if heading:
                            labels.update(found_labels)
                    except SmokeFailure as failure:
                        failed.add(root)
                        error = str(failure)
                        continue
                    if invoked:
                        results.send(("invoked", ""))
                        return
                time.sleep(0.12)
            results.send(("failed", diagnostic()))
    except (OSError, SmokeFailure) as error:
        results.send(("failed", str(error)))
    finally:
        results.close()


def save_prompt(hwnd, host_pid, broker_pid):
    # A provider can still stall COM; isolate it from the trusted fixture driver.
    context = multiprocessing.get_context("spawn")
    incoming, outgoing = context.Pipe(duplex=False)
    worker = context.Process(target=inspect_prompt, args=(outgoing, hwnd, host_pid, broker_pid))
    with incoming, outgoing:
        worker.start()
        outgoing.close()
        try:
            deadline = time.monotonic() + QUERY_SECONDS + 6
            detail = "Native UIA worker returned no fixture diagnostics"
            while incoming.poll(max(0, deadline - time.monotonic())):
                try:
                    result, detail = incoming.recv()
                except EOFError:
                    break
                if result == "invoked":
                    return "save invoked"
                if result == "failed":
                    raise SmokeFailure(f"The WebView2 Save prompt could not be invoked. {detail}.")
            raise SmokeFailure(f"The native WebView2 Save prompt search ended without confirmation. {detail}.")
        finally:
            worker.join(timeout=1)
            if worker.is_alive():
                worker.terminate()
                worker.join(timeout=4)
