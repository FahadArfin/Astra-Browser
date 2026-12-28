"""Use the installed Microsoft Japanese IME on the opt-in hosted Windows VM."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

from features import FeatureRun, powershell
from hosted_clipboard import require_hosted_candidate
from ime_live import EM_SETSEL, INITIAL_TITLE, SUGGESTIONS_CLASS, TARGET_TITLE, input_layout_inventory
from keyboard_nav import GuiThreadInfo, VK_SPACE
from permissions_live import HostedPermissionInput
from smoke import BitmapHeader, Browser, FixtureHandler, SmokeFailure, VK_RETURN, WM_SETTEXT, bind, loopback_fixture, win_error
from wheel_live import Input, MouseInput, WheelInput
from wizard import assert_equal, disposable_workspace


JAPANESE = re.compile(r"[\u3005\u3040-\u30ff\u3400-\u9fff]+")
KANJI = re.compile(r"[\u3400-\u9fff]")
ROMAJI = "kanji"
KANA_PREEDIT = "\u304b\u3093\u3058"
WEB_EVENTS = {"pointerdown", "compositionstart", "compositionupdate", "compositionend", "input"}
VK_DOWN = 0x28
VK_UP = 0x26
VK_LWIN = 0x5B
VK_LCONTROL = 0xA2
VK_LALT = 0xA4
VK_OEM_3 = 0xC0
VK_BACKSPACE = 0x08
INPUT_KEYBOARD = 1
KEYEVENTF_EXTENDEDKEY = 0x01
KEYEVENTF_KEYUP = 0x02
KEYEVENTF_SCANCODE = 0x08
UOI_IO = 6
GA_ROOTOWNER = 3
VISUAL_CANDIDATE_CLASS = "mscandui40.candidate"
LEGACY_CANDIDATE_CLASSES = {"mscanduiwindow_candidate", "mscandui21.candidate", VISUAL_CANDIDATE_CLASS}


def is_converted_kanji(text, selected, preedit):
    return (
        bool(JAPANESE.fullmatch(text) and KANJI.search(text))
        and text not in (preedit, KANA_PREEDIT, ROMAJI)
        and (selected is None or text == selected)
    )


class ImePage(FixtureHandler):
    def do_GET(self):
        request = urlsplit(self.path)
        if request.path == "/smoke/two" and not request.netloc:
            values = tuple(parse_qs(request.query).get("ime", []))
            with self.server.lock:
                self.server.ime_queries[values] += 1
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(self.server.ime_html)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(self.server.ime_html)
        elif request.path in {"/smoke/one", "/smoke/ready/one", "/smoke/ready/two"} and not request.netloc:
            super().do_GET()
        else:
            self.send_error(403)

    def do_CONNECT(self):
        self.send_error(403)

    def do_POST(self):
        length = self.headers.get("Content-Length", "")
        if self.path != "/smoke/ime-observation" or not re.fullmatch(r"[1-9][0-9]{0,2}", length):
            self.send_error(403)
            return
        try:
            observation = json.loads(self.rfile.read(int(length)))
            if (
                not isinstance(observation, dict)
                or set(observation) != {"sequence", "type", "data", "value", "composing"}
                or type(observation["sequence"]) is not int
                or not 1 <= observation["sequence"] <= 100
                or not isinstance(observation["type"], str)
                or observation["type"] not in WEB_EVENTS
                or not all(isinstance(observation[key], str) and len(observation[key]) <= 40
                           for key in ("data", "value"))
                or type(observation["composing"]) is not bool
            ):
                raise ValueError("Unexpected IME observation")
        except (UnicodeError, ValueError):
            self.send_error(400)
            return
        with self.server.lock:
            self.server.ime_events[observation["sequence"]] = observation
        self.send_response(204)
        self.end_headers()


class KeyboardInput(ctypes.Structure):
    _fields_ = [
        ("vk", w.WORD), ("scan", w.WORD), ("flags", w.DWORD),
        ("time", w.DWORD), ("extra", ctypes.c_size_t),
    ]


class InputData(ctypes.Union):
    _fields_ = [("mouse", MouseInput), ("keyboard", KeyboardInput)]


class KeyInput(ctypes.Structure):
    _fields_ = [("kind", w.DWORD), ("data", InputData)]


class HostedInput:
    def __init__(self):
        self.native = WheelInput()
        self.webview = HostedPermissionInput()
        user = self.webview.user
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        thread_id = bind(kernel, "GetCurrentThreadId", w.DWORD)
        thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
        desktop_info = bind(user, "GetUserObjectInformationW", w.BOOL, w.HANDLE,
                            ctypes.c_int, w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD))
        receives_input = w.BOOL()
        desktop = thread_desktop(thread_id())
        if not desktop or not desktop_info(desktop, UOI_IO, ctypes.byref(receives_input),
                                           ctypes.sizeof(receives_input), None) or not receives_input.value:
            raise SmokeFailure("The hosted VM has no active input desktop for this process")
        self.get_layout = bind(user, "GetKeyboardLayout", w.HANDLE, w.DWORD)
        self.get_thread = bind(user, "GetWindowThreadProcessId", w.DWORD, w.HWND, ctypes.POINTER(w.DWORD))
        self.map_key = bind(user, "MapVirtualKeyW", w.UINT, w.UINT, w.UINT)
        self.send_keys = bind(user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(KeyInput), ctypes.c_int)
        self.screen_dc = bind(user, "GetDC", w.HDC, w.HWND)
        self.release_dc = bind(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.copy_screen = bind(
            ctypes.WinDLL("gdi32", use_last_error=True), "BitBlt", w.BOOL,
            w.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
            w.HDC, ctypes.c_int, ctypes.c_int, w.DWORD,
        )

    def focus(self, frame):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if (
            self.native.foreground() != frame or not self.native.gui(0, ctypes.byref(info))
            or info.active != frame or not info.focus or self.native.root(info.focus, 2) != frame
            or info.menu_owner or info.capture or info.move_size
        ):
            return None
        return info.focus

    def locale(self, focus):
        thread = self.get_thread(focus, None)
        return (self.get_layout(thread) or 0) & 0xFFFF if thread else 0

    def send(self, frame, focus, keys):
        if self.focus(frame) != focus:
            raise SmokeFailure("Astra lost the fixture's keyboard focus before SendInput")
        events = []
        for vk, up in keys:
            scan = self.map_key(vk, 4)  # MAPVK_VK_TO_VSC_EX
            if not scan:
                raise SmokeFailure(f"No scan code was available for key {vk:#x}")
            flags = KEYEVENTF_SCANCODE
            if scan >> 8 == 0xE0:
                flags |= KEYEVENTF_EXTENDEDKEY
            if up:
                flags |= KEYEVENTF_KEYUP
            events.append(KeyInput(INPUT_KEYBOARD, InputData(keyboard=KeyboardInput(0, scan & 0xFF, flags, 0, 0))))
        batch = (KeyInput * len(events))(*events)
        if self.send_keys(len(batch), batch, ctypes.sizeof(KeyInput)) != len(batch):
            raise win_error("SendInput keyboard scan codes")

    def key(self, frame, focus, key, *modifiers):
        chord = (*modifiers, key)
        self.send(frame, focus, [(vk, False) for vk in chord] + [(vk, True) for vk in reversed(chord)])

    def type_romaji(self, frame, focus):
        self.send(frame, focus, [(ord(key), up) for key in ROMAJI.upper() for up in (False, True)])

    def click_fixture(self, run):
        _, point = run.wait("an owned WebView2 renderer", lambda: self.webview.target(run.browser, run.frame))
        if self.native.foreground() != run.frame or not self.native.move(point.x, point.y):
            raise SmokeFailure("Could not place the hosted VM pointer in the WebView2 fixture")
        if self.native.root(self.native.hit(point), 2) != run.frame:
            raise SmokeFailure("A different window covers the WebView2 fixture")
        clicks = (Input * 2)(Input(0, MouseInput(0, 0, 0, 0x0002, 0, 0)),
                             Input(0, MouseInput(0, 0, 0, 0x0004, 0, 0)))
        if self.native.send(len(clicks), clicks, ctypes.sizeof(Input)) != len(clicks):
            raise win_error("SendInput WebView2 fixture click")


CANDIDATE_QUERY = r"""
$ErrorActionPreference = 'Stop'
$env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')
Import-Module ([IO.Path]::Combine($env:PSModulePath, 'Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1'))
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
$root = [Windows.Automation.AutomationElement]::RootElement
$children = [Windows.Automation.TreeScope]::Children
$descendants = [Windows.Automation.TreeScope]::Descendants
$bounds = [Windows.Rect]::new(__X__, __Y__, __WIDTH__, __HEIGHT__)
$automationId = [Windows.Automation.AutomationElement]::AutomationIdProperty
$menuId = [Windows.Automation.PropertyCondition]::new($automationId, 'IME_Candidate_Window')
$panelId = [Windows.Automation.PropertyCondition]::new($automationId, 'TEMPLATE_PART_CandidatePanel')
$textId = [Windows.Automation.PropertyCondition]::new($automationId, 'TEMPLATE_PART_CandidateItemText')
$isSelected = [Windows.Automation.PropertyCondition]::new(
    [Windows.Automation.SelectionItemPattern]::IsSelectedProperty, $true)

# Scope the first search to Windows input processes on this desktop's session.
$sessionId = (Get-Process -Id $PID).SessionId
$inputHosts = @(Get-Process -Name TextInputHost, InputApp, ctfmon -ErrorAction SilentlyContinue |
    Where-Object SessionId -eq $sessionId)
$inputWindows = [Collections.Generic.List[string]]::new()
$menus = @(
    if ($inputHosts.Count) {
        $hostIds = @($inputHosts | ForEach-Object Id)
        foreach ($window in $root.FindAll($children, [Windows.Automation.Condition]::TrueCondition)) {
            try {
                if ($window.Current.ProcessId -notin $hostIds) { continue }
                $inputWindows.Add($window.Current.ClassName)
                $window.FindAll($descendants, $menuId)
            } catch [Windows.Automation.ElementNotAvailableException] {}
        }
    }
)
if (-not $menus.Count) {
    # Some providers are reachable from their visible HWND even when a
    # desktop tree search omits that popup.
    $menus = @(foreach ($handle in @(__NATIVE_POPUPS__)) {
        try {
            $popup = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$handle)
            if ($popup.Current.AutomationId -ceq 'IME_Candidate_Window') { $popup }
            else { $popup.FindAll($descendants, $menuId) }
        } catch [Windows.Automation.ElementNotAvailableException] {}
          catch [ArgumentException] {}
    })
}
if (__SEARCH_DESKTOP__ -and -not $menus.Count) {
    $menus = @($root.FindAll($descendants, $menuId))
}

# A legacy Microsoft popup is eligible only if Win32 independently found its
# exact candidate class, visibility, overlap and Astra ownership.
$legacyHandles = @(__LEGACY_POPUPS__)
$legacyMenus = @(foreach ($handle in $legacyHandles) {
    try {
        $popup = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$handle)
        if ($popup.Current.NativeWindowHandle -eq $handle -and
            $popup.Current.AutomationId -cne 'IME_Candidate_Window') { $popup }
    } catch [Windows.Automation.ElementNotAvailableException] {}
      catch [ArgumentException] {}
})
$allMenus = @($menus) + @($legacyMenus)
$seen = [Collections.Generic.HashSet[string]]::new()
$panels = @(foreach ($menu in $allMenus) {
    try {
        $runtimeId = $menu.GetRuntimeId() -join ','
        if ($runtimeId -and -not $seen.Add($runtimeId)) { continue }
        $panel = $menu.FindFirst($descendants, $panelId)
        if (-not $panel) { $panel = $menu }
        $snapshot = [pscustomobject]@{
            automation_id = $menu.Current.AutomationId
            legacy_owned_popup = $legacyHandles -contains $menu.Current.NativeWindowHandle
            native_window = $menu.Current.NativeWindowHandle
            menu_offscreen = $menu.Current.IsOffscreen
            panel_overlaps_astra = $panel.Current.BoundingRectangle.IntersectsWith($bounds)
            selected = $null
            selection_source = $null
            item_offscreen = $null
            item_overlaps_astra = $null
        }

        $marked = $panel.FindAll($descendants, $isSelected)
        $choice = $null
        if ($marked.Count -eq 1) {
            $choice = $marked[0]
            $snapshot.selection_source = 'selection item'
        } elseif ($marked.Count -eq 0) {
            $pattern = $null
            if ($panel.TryGetCurrentPattern([Windows.Automation.SelectionPattern]::Pattern, [ref]$pattern)) {
                $selection = $pattern.Current.GetSelection()
                if ($selection.Count -eq 1) {
                    $choice = $selection[0]
                    $snapshot.selection_source = 'selection container'
                }
            }
        }
        if ($choice) {
            # The row Name can include index and annotation. Prefer its actual
            # candidate text element when the provider exposes one.
            $text = $choice.FindFirst($descendants, $textId)
            $snapshot.selected = if ($text -and $text.Current.Name) { $text.Current.Name } else { $choice.Current.Name }
            $snapshot.item_offscreen = $choice.Current.IsOffscreen
            $snapshot.item_overlaps_astra = $choice.Current.BoundingRectangle.IntersectsWith($bounds)
        }
        $snapshot
    } catch [Windows.Automation.ElementNotAvailableException] {}
})
if ($legacyHandles.Count -and -not @($panels | Where-Object selected).Count) {
    Add-Type -AssemblyName Accessibility
    Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class ImeMsaa {
    [DllImport("oleacc.dll")]
    public static extern int AccessibleObjectFromWindow(IntPtr hwnd, uint id, ref Guid iid,
        [MarshalAs(UnmanagedType.Interface)] out object result);
}
'@
    $iid = [Accessibility.IAccessible].GUID
    $panels += @(foreach ($handle in $legacyHandles) {
        $acc = $null
        if ([ImeMsaa]::AccessibleObjectFromWindow([IntPtr]$handle, 4294967292, [ref]$iid, [ref]$acc) -ne 0 -or -not $acc) {
            continue
        }
        try { $count = [int]$acc.accChildCount } catch { continue }
        if ($count -lt 0 -or $count -gt 32) { continue }
        # Some legacy IMEs undercount by one. Treat an invalid slot as absent.
        $choices = @(for ($child = 1; $child -le $count + 1; ++$child) {
            try {
                $role = [int]$acc.accRole($child)
                $state = [int]$acc.accState($child)
                # List item or push button, selected, neither invisible nor offscreen.
                if ($role -notin 34, 43 -or -not ($state -band 0x2) -or ($state -band 0x18000)) { continue }
                $text = $null
                try { $text = $acc.accValue($child) } catch {}
                if (-not $text) { $text = $acc.accName($child) }
                if ($text) { [string]$text }
            } catch {}
        })
        if ($choices.Count -eq 1) {
            [pscustomobject]@{
                automation_id = ''
                legacy_owned_popup = $true
                native_window = $handle
                menu_offscreen = $false
                panel_overlaps_astra = $true
                selected = $choices[0]
                selection_source = 'MSAA selected state'
                item_offscreen = $false
                item_overlaps_astra = $null
            }
        }
    })
}
[pscustomobject]@{
    input_processes = @($inputHosts | ForEach-Object ProcessName)
    input_window_classes = $inputWindows.ToArray()
    panels = $panels
} | ConvertTo-Json -Depth 3 -Compress
"""


class HostedIme(FeatureRun):
    def __init__(self, args, fixture, profile, inputs):
        super().__init__(args, fixture, profile)
        self.inputs = inputs

    @contextmanager
    def fixture_session(self):
        profile = self.profile / "candidate"
        profile.mkdir()
        output = self.args.out / "candidate"
        output.mkdir()
        url = self.fixture.url("one")
        self.browser = Browser(self.native, self.args.exe, profile, output, restore=False, launch_args=(url,))
        try:
            try:
                # Cold-start the renderer through the launch URL. The address test
                # begins after startup and submits its own real Enter keystrokes.
                self.frame = self.wait("Astra main frame", self.first_frame)
                self.wait("loopback WebView2 page", lambda: self.fixture.beacons("one") > 0, timeout=25)
                self.wait("loopback native title", lambda: self.browser.state(self.frame) == (INITIAL_TITLE, url))
            finally:
                with self.fixture.lock:
                    self.report["startup_fixture"] = {
                        "documents": self.fixture.documents["one"],
                        "ready_beacons": self.fixture.ready["one"],
                    }
            yield
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()

    def suggestions(self):
        return any(self.class_name(hwnd) == SUGGESTIONS_CLASS for hwnd in self.windows())

    def queries(self):
        with self.fixture.lock:
            return dict(self.fixture.ime_queries)

    def events(self, *, after_sequence=0):
        with self.fixture.lock:
            return [
                event for sequence, event in sorted(self.fixture.ime_events.items())
                if sequence > after_sequence
            ]

    def overlapping_popups(self, bounds):
        windows = []

        @self.native.enumerator
        def visit(hwnd, _):
            if hwnd == self.frame or not self.native.visible(hwnd):
                return True
            rect = w.RECT()
            if (
                not self.native.window_rect(hwnd, ctypes.byref(rect))
                or max(rect.left, bounds.left) >= min(rect.right, bounds.right)
                or max(rect.top, bounds.top) >= min(rect.bottom, bounds.bottom)
            ):
                return True
            name = ctypes.create_unicode_buffer(256)
            if not self.native.class_name(hwnd, name, len(name)):
                return True
            owned = self.inputs.native.root(hwnd, GA_ROOTOWNER) == self.frame
            windows.append((hwnd, name.value, owned))
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows candidate popups")
        return windows

    def frame_bounds(self):
        bounds = w.RECT()
        if not self.native.window_rect(self.frame, ctypes.byref(bounds)):
            raise win_error("GetWindowRect Astra")
        return bounds

    def candidate(self, focus, evidence, *, first_conversion=False):
        if self.inputs.focus(self.frame) != focus:
            raise SmokeFailure("Astra lost focus while Windows was displaying a candidate")
        bounds = self.frame_bounds()
        popups = self.overlapping_popups(bounds)
        known_popups = [
            hwnd for hwnd, name, owned in popups
            if owned or name.lower().startswith(("windows.ui.", "textinput", "msctf", "mscandui"))
        ]
        legacy = [hwnd for hwnd, name, owned in popups if owned and name.lower() in LEGACY_CANDIDATE_CLASSES]
        script = CANDIDATE_QUERY
        for key, value in {
            "X": bounds.left, "Y": bounds.top, "WIDTH": bounds.right - bounds.left,
            "HEIGHT": bounds.bottom - bounds.top,
            "NATIVE_POPUPS": ",".join(str(hwnd) for hwnd in known_popups[:16]),
            "LEGACY_POPUPS": ",".join(str(hwnd) for hwnd in legacy[:8]),
            "SEARCH_DESKTOP": "$false" if first_conversion else "$true",
        }.items():
            script = script.replace(f"__{key}__", str(value))
        output = powershell(script)
        if self.inputs.focus(self.frame) != focus:
            raise SmokeFailure("Astra lost focus during the Windows candidate readback")
        probe = json.loads(output)
        probe["overlapping_native_windows"] = [
            {"class": name, "astra_owned": owned} for _, name, owned in popups[:16]
        ]
        evidence["after_first_conversion" if first_conversion else "candidate_probe"] = probe
        live_legacy = {
            hwnd for hwnd, name, owned in self.overlapping_popups(bounds)
            if owned and name.lower() in LEGACY_CANDIDATE_CLASSES
        } if legacy else set()
        matches = [
            item for item in probe["panels"]
            if (item["automation_id"] == "IME_Candidate_Window"
                or item["legacy_owned_popup"] and item["native_window"] in live_legacy)
            and item["menu_offscreen"] is False
            and item["item_offscreen"] is False
            and (item["item_overlaps_astra"] or item["panel_overlaps_astra"])
            and JAPANESE.fullmatch(item["selected"] or "")
        ]
        return matches[0] if len(matches) == 1 else None

    def visual_candidate_window(self):
        popups = [
            hwnd for hwnd, name, owned in self.overlapping_popups(self.frame_bounds())
            if owned and name.lower() == VISUAL_CANDIDATE_CLASS
        ]
        return popups[0] if len(popups) == 1 else None

    def popup_pixels(self, focus, hwnd):
        if self.inputs.focus(self.frame) != focus or self.visual_candidate_window() != hwnd:
            return None
        rect = w.RECT()
        if not self.native.window_rect(hwnd, ctypes.byref(rect)):
            return None
        width, height = rect.right - rect.left, rect.bottom - rect.top
        if not (width > 0 and height > 0 and width * height <= 1_000_000):
            return None
        # Sample the real desktop surface only if the candidate owns an
        # interior screen point. A second check follows the bounded copy.
        points = [w.POINT(rect.left + width // 2, rect.top + height * row // 4) for row in (1, 2, 3)]
        def on_screen():
            return any(self.inputs.native.root(self.inputs.native.hit(point), 2) == hwnd for point in points)

        if not on_screen():
            return None
        screen = self.inputs.screen_dc(None)
        if not screen:
            raise win_error("GetDC IME candidate")
        memory = bitmap = previous = None
        try:
            memory = self.native.create_dc(screen)
            data = ctypes.c_void_p()
            header = BitmapHeader(ctypes.sizeof(BitmapHeader), width, -height, 1, 32)
            if not memory:
                raise win_error("CreateCompatibleDC IME candidate")
            bitmap = self.native.create_dib(memory, ctypes.byref(header), 0, ctypes.byref(data), None, 0)
            if not bitmap or not data:
                raise win_error("CreateDIBSection IME candidate")
            previous = self.native.select_object(memory, bitmap)
            if not previous or previous == ctypes.c_void_p(-1).value:
                previous = None
                raise win_error("SelectObject IME candidate")
            if not self.inputs.copy_screen(memory, 0, 0, width, height, screen, rect.left, rect.top, 0x40CC0020):
                raise win_error("BitBlt IME candidate screen pixels")
            self.native.flush()
            pixels = ctypes.string_at(data, width * height * 4)
        finally:
            if previous:
                self.native.select_object(memory, previous)
            if bitmap:
                self.native.delete_object(bitmap)
            if memory:
                self.native.delete_dc(memory)
            self.inputs.release_dc(None, screen)

        same_rect = w.RECT()
        if (
            self.inputs.focus(self.frame) != focus or self.visual_candidate_window() != hwnd
            or not self.native.window_rect(hwnd, ctypes.byref(same_rect)) or bytes(same_rect) != bytes(rect)
            or not on_screen()
        ):
            return None
        rgb = pixels[0::4] + pixels[1::4] + pixels[2::4]
        return (rect.left, rect.top, width, height), hashlib.sha256(rgb).digest()

    def verify_visual_movement(self, focus, hwnd, evidence):
        def stable(description, accept):
            prior = None

            def sampled():
                nonlocal prior
                sample = self.popup_pixels(focus, hwnd)
                same = sample is not None and sample == prior
                prior = sample
                return sample if same and accept(sample) else None

            return self.wait(description, sampled)

        before = stable("the owned native candidate popup to settle", lambda _: True)
        self.inputs.key(self.frame, focus, VK_DOWN)
        down = stable("Down to change the owned candidate popup pixels",
                      lambda sample: sample[0] == before[0] and sample != before)
        self.inputs.key(self.frame, focus, VK_UP)
        stable("Up to restore the original candidate popup pixels", lambda sample: sample == before)
        self.inputs.key(self.frame, focus, VK_DOWN)
        stable("Down to reproduce the candidate popup change", lambda sample: sample == down)
        evidence["candidate_navigation"] = {
            "source": "visible native popup pixels",
            "window_class": VISUAL_CANDIDATE_CLASS,
            "down_up_down_replayed": True,
            "selected_text_read_before_commit": False,
        }

    def select_candidate(self, focus, evidence):
        self.inputs.key(self.frame, focus, VK_SPACE)
        # The first Space converts the preedit. Observe that stage before the
        # second physical keypress requests the conversion list.
        self.candidate(focus, evidence, first_conversion=True)
        self.inputs.key(self.frame, focus, VK_SPACE)

        def observe():
            row = self.candidate(focus, evidence)
            if row:
                return row, None
            hwnd = self.visual_candidate_window()
            return (None, hwnd) if hwnd else None

        current, visual = self.wait("a Windows conversion candidate list", observe)
        if visual:
            self.verify_visual_movement(focus, visual, evidence)
            return None
        evidence["initial_candidate"] = current
        for _ in range(5):
            self.inputs.key(self.frame, focus, VK_DOWN)

            def changed_selection():
                after = self.candidate(focus, evidence)
                if (
                    after and after["selected"] != current["selected"]
                    and after["automation_id"] == current["automation_id"]
                    and after["legacy_owned_popup"] == current["legacy_owned_popup"]
                ):
                    return after
                return None

            current = self.wait("Windows to move the candidate selection by one row", changed_selection)
            evidence["selected_candidate"] = current
            if KANJI.search(current["selected"]):
                return current["selected"]
        raise SmokeFailure("Windows did not select a Kanji candidate after five Down presses")

    def begin_composition(self, focus, classify, reset):
        for attempt in range(2):
            self.inputs.type_romaji(self.frame, focus)
            mode = self.wait("Windows IME preedit or ASCII mode to appear", classify)
            if mode == "preedit":
                return
            if attempt == 0:
                reset()
                self.inputs.key(self.frame, focus, VK_OEM_3, VK_LALT)
        raise SmokeFailure("Microsoft Japanese IME stayed in ASCII mode after Alt+backquote")

    def focus_japanese(self, focus):
        for _ in range(4):
            if self.inputs.locale(focus) == 0x0411:
                return
            self.inputs.key(self.frame, focus, VK_SPACE, VK_LWIN)
            try:
                self.wait("the Microsoft Japanese input locale on the fixture", lambda: (
                    self.inputs.focus(self.frame) == focus and self.inputs.locale(focus) == 0x0411
                ))
                return
            except SmokeFailure:
                if self.inputs.focus(self.frame) != focus:
                    raise
        raise SmokeFailure("The foreground input locale did not switch to Japanese")

    def exercise_address(self):
        evidence = self.report.setdefault("address", {})
        self.browser.require_owned(self.frame)
        self.inputs.native.activate(self.frame)
        focus = self.wait("the disposable Astra frame to own input focus", lambda: self.inputs.focus(self.frame))
        self.inputs.key(self.frame, focus, ord("L"), VK_LCONTROL)
        edit = self.browser.address(self.frame)
        self.wait("native address focus", lambda: self.inputs.focus(self.frame) == edit)
        self.focus_japanese(edit)
        evidence["locale"] = "0411"
        prefix = self.fixture.url("two") + "?ime="

        def reset_prefix():
            if not self.browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(prefix)):
                raise SmokeFailure("The native edit rejected the ASCII fixture URL prefix")
            self.browser.post(edit, EM_SETSEL, len(prefix), len(prefix))
            self.wait("address suggestions for the ASCII fixture prefix", self.suggestions)

        def classify():
            title, value = self.browser.state(self.frame)
            assert_equal(title, INITIAL_TITLE, "Page title during address preedit")
            if value == prefix + ROMAJI:
                return "ascii"
            suffix = value.removeprefix(prefix)
            if value.startswith(prefix) and (not suffix or JAPANESE.fullmatch(suffix)) and not self.suggestions():
                return "preedit"
            return None

        reset_prefix()
        self.begin_composition(edit, classify, reset_prefix)
        evidence["suggestions_hidden_during_preedit"] = True
        _, draft = self.browser.state(self.frame)
        preedit = draft.removeprefix(prefix) if draft.startswith(prefix) else ""
        if JAPANESE.fullmatch(preedit):
            evidence["native_edit_preedit"] = preedit
        selected = self.select_candidate(edit, evidence)
        assert_equal(self.suggestions(), False, "Astra suggestions while Windows candidates are open")
        assert_equal(self.queries(), {}, "URL requests with an open candidate list")
        self.inputs.key(self.frame, edit, VK_RETURN)

        def committed_address():
            title, value = self.browser.state(self.frame)
            if (
                title == INITIAL_TITLE and value.startswith(prefix)
                and self.inputs.focus(self.frame) == edit and self.suggestions()
                and (selected is not None or self.visual_candidate_window() is None)
            ):
                text = value[len(prefix):]
                if is_converted_kanji(text, selected, preedit):
                    return text
            return None

        committed = self.wait("converted Kanji committed into the native address edit", committed_address)
        assert_equal(self.queries(), {}, "URL requests after the first Enter")
        evidence.update(committed_text=committed, suggestions_restored=True, url_requests_before_submit=0)
        self.inputs.key(self.frame, edit, VK_RETURN)
        self.wait("navigation after a second Enter", lambda: (
            self.fixture.beacons("two") and self.browser.state(self.frame)[0] == TARGET_TITLE
        ))
        assert_equal(self.queries(), {(committed,): 1}, "Separate navigation with the committed address text")
        evidence["submitted_query"] = committed

    def exercise_page(self):
        evidence = self.report.setdefault("webview2", {})
        self.inputs.click_fixture(self)
        self.wait("trusted pointer input on the WebView2 textarea", lambda: any(
            event["type"] == "pointerdown" for event in self.events()
        ))
        chrome = {self.frame, self.browser.address(self.frame)}

        def page_focus():
            focused = self.inputs.focus(self.frame)
            return focused if focused and focused not in chrome else None

        focus = self.wait("owned WebView2 keyboard focus", page_focus)
        self.focus_japanese(focus)
        evidence["locale"] = "0411"
        after_sequence = 0

        def classify():
            events = self.events(after_sequence=after_sequence)
            if any(event["type"] == "compositionupdate" and event["data"] == KANA_PREEDIT for event in events):
                return "preedit"
            if any(event["type"] == "input" and event["value"] == ROMAJI for event in events):
                return "ascii"
            return None

        def reset_ascii():
            nonlocal after_sequence
            self.inputs.key(self.frame, focus, ord("A"), VK_LCONTROL)
            self.inputs.key(self.frame, focus, VK_BACKSPACE)

            def deletion_sequence():
                events = self.events(after_sequence=after_sequence)
                if events and events[-1]["type"] == "input" and events[-1]["value"] == "":
                    return events[-1]["sequence"]
                return None

            # Independently delivered beacon requests may arrive out of order.
            after_sequence = self.wait("deletion of the ASCII mode check", deletion_sequence)

        self.begin_composition(focus, classify, reset_ascii)
        evidence["observed_web_preedit"] = KANA_PREEDIT
        selected = self.select_candidate(focus, evidence)
        requests_before = self.queries()
        self.inputs.key(self.frame, focus, VK_RETURN)

        def trusted_commit():
            events = self.events(after_sequence=after_sequence)
            starts = [event for event in events if event["type"] == "compositionstart"]
            updates = [event for event in events if event["type"] == "compositionupdate"]
            ends = [event for event in events if event["type"] == "compositionend"]
            writes = [event for event in events if event["type"] == "input"]
            if len(starts) == len(ends) == 1 and updates and writes:
                committed = ends[0]["data"]
                if (
                    is_converted_kanji(committed, selected, KANA_PREEDIT)
                    and any(starts[0]["sequence"] < event["sequence"] < ends[0]["sequence"]
                            and event["data"] == KANA_PREEDIT for event in updates)
                    and writes[-1]["value"] == committed
                    and (selected is not None or self.visual_candidate_window() is None)
                ):
                    return committed, events
            return None

        committed, events = self.wait("trusted WebView2 composition and committed textarea value", trusted_commit)
        assert_equal(self.queries(), requests_before, "URL requests during WebView2 candidate commit")
        assert_equal(self.browser.state(self.frame)[0], TARGET_TITLE, "Page after WebView2 candidate commit")
        evidence.update(committed_text=committed, trusted_events=events)


def provision_ime(powershell_path, report):
    script = Path(__file__).with_name("hosted_ime_setup.ps1")
    evidence = report["setup"] = {}
    diagnostics = report["setup_diagnostics"] = {}
    phases = (
        ("BasicTyping", "Japanese Basic Typing", 390),
        ("Register", "Microsoft Japanese IME registration", 45),
    )
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"], ignore_cleanup_errors=True) as temporary:
        for stage, label, timeout in phases:
            report["stage"] = label
            print(f"Checking {label} ({timeout}-second limit).", file=sys.stderr, flush=True)
            stderr_path = Path(temporary) / f"{stage}.stderr"
            stdout_path = Path(temporary) / f"{stage}.stdout"
            try:
                # Files preserve the last checkpoint even if Windows is stuck in servicing.
                with stdout_path.open("wb") as stdout, stderr_path.open("wb") as stderr:
                    subprocess.run(
                        [str(powershell_path), "-NoProfile", "-NonInteractive", "-File",
                         str(script), "-Stage", stage],
                        stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                        timeout=timeout, check=True, creationflags=subprocess.CREATE_NO_WINDOW,
                    )
            except subprocess.CalledProcessError as error:
                raise SmokeFailure(f"{label} failed with PowerShell exit code {error.returncode}") from error
            except subprocess.TimeoutExpired as error:
                raise SmokeFailure(f"{label} exceeded the {timeout}-second limit") from error
            finally:
                try:
                    details = stderr_path.read_text(encoding="utf-8", errors="replace").strip()
                except FileNotFoundError:
                    pass  # The process may have failed before stderr was opened.
                except OSError as error:
                    diagnostics[stage] = f"Could not read PowerShell diagnostics: {error}"
                else:
                    if details:
                        diagnostics[stage] = details[-4000:]
            evidence.update(json.loads(stdout_path.read_text(encoding="utf-8")))


def subprocess_diagnostics(error):
    details = error.stderr or ""
    if isinstance(details, bytes):
        details = details.decode("utf-8", errors="replace")
    return details.strip()[-1200:]


def main():
    workspace = Path(__file__).resolve().parents[1]
    args = argparse.Namespace(exe=workspace / "candidate/astra.exe", out=workspace / "out/desktop/ime", timeout=7)
    powershell_path = require_hosted_candidate(args.exe, scope="ime")
    args.out.mkdir(parents=True, exist_ok=False)
    report = {"sha256": os.environ["ASTRA_BUILD_SHA256"], "status": "failed",
              "scope": "Microsoft Japanese IME on the hosted input desktop", "stage": "active desktop"}
    try:
        inputs = HostedInput()
        provision_ime(powershell_path, report)
        report["stage"] = "inspect available keyboard layouts"
        report["input_layout_inventory"] = input_layout_inventory()
        report["stage"] = "launch a disposable Astra profile and loopback fixture"
        with disposable_workspace() as profile, loopback_fixture() as fixture:
            fixture.ime_queries = Counter()
            fixture.ime_events = {}
            fixture.ime_html = (Path(__file__).parent / "fixtures" / "ime.html").read_bytes()
            fixture.RequestHandlerClass = ImePage
            run = HostedIme(args, fixture, profile, inputs)
            report["checks"] = run.report
            env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                "--disable-background-networking "
                f"--proxy-server=http://127.0.0.1:{fixture.server_port} --proxy-bypass-list=127.0.0.1"
            )
            with patch.dict(os.environ, env, clear=True), run.fixture_session():
                report["stage"] = "native address candidate and navigation"
                run.exercise_address()
                report["stage"] = "WebView2 textarea candidate and trusted composition"
                try:
                    run.exercise_page()
                finally:
                    evidence = run.report["webview2"]
                    if "trusted_events" not in evidence:
                        evidence["partial_fixture_events"] = run.events()
        del report["stage"]
        report["status"] = "passed"
    except subprocess.CalledProcessError as error:
        report["failure"] = subprocess_diagnostics(error) or f"PowerShell returned {error.returncode}"
    except subprocess.TimeoutExpired as error:
        details = subprocess_diagnostics(error)
        report["failure"] = f"{error}: {details}" if details else str(error)
    except (OSError, SmokeFailure, ValueError, subprocess.SubprocessError) as error:
        report["failure"] = str(error)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report))
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
