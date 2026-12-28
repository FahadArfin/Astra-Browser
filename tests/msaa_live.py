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
import uuid

from smoke import Smoke, SmokeFailure, bind, loopback_fixture


S_OK, S_FALSE = 0, 1
OBJID_CLIENT = 0xFFFFFFFC
VT_I4, VT_DISPATCH = 3, 9
ROLE_PAGE_TAB, ROLE_PUSH_BUTTON = 37, 43
STATE_FOCUSED, STATE_SELECTED = 4, 2
TAKE_FOCUS, TAKE_SELECTION = 1, 2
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

    def name(self, child):
        value = Pointer()
        try:
            status = method(self.obj, 10, Variant, ctypes.POINTER(Pointer))(
                self.obj, child_id(child), byref(value)
            )
            check(status, "accName", (S_OK, S_FALSE))
            return ctypes.wstring_at(value, self.string_length(value)) if value.value else ""
        finally:
            self.free_string(value)

    def integer(self, slot, operation, child=None):
        value = Variant()
        invoke = (ctypes.POINTER(Variant),)
        arguments = ()
        if child is not None:
            invoke = (Variant, *invoke)
            arguments = (child_id(child),)
        try:
            check(method(self.obj, slot, *invoke)(self.obj, *arguments, byref(value)), operation)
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
            open_client(frame, OBJID_CLIENT, guid(IID_ACCESSIBLE), byref(obj)),
            "AccessibleObjectFromWindow",
        )
        with reference(obj, "AccessibleObjectFromWindow"):
            yield Client(obj, accessibility, automation)
    finally:
        uninitialize()


def run(smoke):
    (frame,) = smoke.wait("one owned browser window", lambda: smoke.window_count(1))
    smoke.blank_tab(frame)
    smoke.navigate(frame, "one")
    with client_for(smoke, frame) as client:
        require(client.owner() == frame, "IOleWindow did not return the owned frame")
        address = smoke.browser.address(frame)
        require(address, "Owned frame does not have a native address edit")
        ids = client.children(verify_address=address)
        new_tab = client.find(ids, "New tab", ROLE_PUSH_BUTTON, prefix=True)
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
