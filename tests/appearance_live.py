"""Exercise Astra's native appearance settings on an isolated Windows desktop."""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes
from functools import partial
import hashlib
import itertools
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import time
import winreg

from chrome_icon_probe import verify_chrome_icons
from isolated_checks import check_desktop
from local_suggestions import Omnibox, VK_DOWN
from msaa_live import ROLE_LIST_ITEM, ROLE_PAGE_TAB, STATE_SELECTED, client_for
from performance_settings import CB_ERR, CB_SELECTSTRING, SETTINGS_TITLE, START_FRESH, SettingsBrowser
from smoke import (
    PW_RENDERFULLCONTENT, Smoke, SmokeFailure, WM_CLOSE, WM_SETTEXT, bind, loopback_fixture, win_error,
)
from titlebar import BUTTON_HITS, HTCAPTION, TitleBar
from visual import edit_rect, pixel, resize
from wheel_live import IsolatedWheel
from wizard import BM_CLICK, IDOK, assert_equal, disposable_workspace, read_session


THEME_CONTROL = 110
ACCENT_CONTROL = 111
MICA_CONTROL = 112
COMPACT_CONTROL = 115
COLOR_FIELDS = (706, 707, 708)  # Win32 ChooseColor RGB edit controls.
ACCENT = (201, 47, 131)
ACCENT_HEX = "#C92F83"
WM_ENTERSIZEMOVE = 0x0231
WM_EXITSIZEMOVE = 0x0232
GW_OWNER = 4
SPI_GETHIGHCONTRAST = 0x0042
HCF_HIGHCONTRASTON = 1
COLOR_WINDOW = 5
COLOR_WINDOWTEXT = 8
COLOR_HIGHLIGHT = 13
COLOR_HIGHLIGHTTEXT = 14
PW_CLIENTONLY = 1
EM_POSFROMCHAR = 0x00D6
ADDRESS_FONT_PREFIX = "|||"
ADDRESS_FONT_SAMPLES = tuple(glyph * 12 for glyph in "WiMlm08")


class HighContrast(ctypes.Structure):
    _fields_ = [("size", wintypes.UINT), ("flags", wintypes.DWORD),
                ("default_scheme", wintypes.LPWSTR)]


def windows_appearance(user):
    # All Windows appearance reads are observational and use the current session.
    info = HighContrast(size=ctypes.sizeof(HighContrast))
    query = bind(user, "SystemParametersInfoW", wintypes.BOOL, wintypes.UINT,
                 wintypes.UINT, wintypes.LPVOID, wintypes.UINT)
    if not query(SPI_GETHIGHCONTRAST, info.size, ctypes.byref(info), 0):
        raise win_error("SPI_GETHIGHCONTRAST")
    if info.flags & HCF_HIGHCONTRASTON:
        get_color = bind(user, "GetSysColor", wintypes.DWORD, ctypes.c_int)

        def system_rgb(index):
            color = get_color(index)
            return [(color >> shift) & 255 for shift in (0, 8, 16)]

        return {
            "contrast": True,
            "window_rgb": system_rgb(COLOR_WINDOW),
            "window_text_rgb": system_rgb(COLOR_WINDOWTEXT),
            "highlight_rgb": system_rgb(COLOR_HIGHLIGHT),
            "highlight_text_rgb": system_rgb(COLOR_HIGHLIGHTTEXT),
        }
    registry_path = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, registry_path) as registry:
            value, kind = winreg.QueryValueEx(registry, "AppsUseLightTheme")
    except FileNotFoundError:
        value, kind = 1, winreg.REG_DWORD
    theme = "dark" if kind == winreg.REG_DWORD and value == 0 else "light"
    return {"contrast": False, "app_theme": theme}


class AppearanceBrowser(SettingsBrowser):
    def settings(self, isolated):
        self.menu_command("s")
        dialog = self.dialog(SETTINGS_TITLE)
        isolated.window_thread(self, dialog)
        return dialog

    def select_theme(self, dialog, label):
        choice = self.control(dialog, THEME_CONTROL)
        value = ctypes.create_unicode_buffer(label)
        if self.send(choice, CB_SELECTSTRING, CB_ERR, value) == CB_ERR:
            raise SmokeFailure(f"Missing browser theme {label!r}")
        assert_equal(self.mode(choice), label, "Selected browser theme")

    def set_checkbox(self, dialog, control_id, checked):
        control = self.control(dialog, control_id)
        if self.checkbox_state(control) != checked:
            self.post(control, BM_CLICK)
        self.wait(f"appearance checkbox {control_id} to become {checked}",
                  lambda: self.checkbox_state(control) == checked)

    def choose_accent(self, isolated, settings):
        get_owner = bind(isolated.user, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        button = self.control(settings, ACCENT_CONTROL)
        self.post(button, BM_CLICK)

        def color_picker():
            return next((hwnd for hwnd in self.owned_windows()
                         if self.class_of(hwnd) == "#32770" and get_owner(hwnd, GW_OWNER) == settings), None)

        picker = self.wait("the native color picker owned by Astra Settings", color_picker)
        isolated.window_thread(self, picker)
        for control_id, channel in zip(COLOR_FIELDS, ACCENT):
            edit = self.control(picker, control_id)
            assert_equal(self.class_of(edit), "Edit", f"Color field {control_id} class")
            if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(str(channel))):
                raise SmokeFailure(f"Color picker rejected {channel} in field {control_id}")
            assert_equal(self.edit_text(edit), str(channel), f"Color field {control_id} value")
        self.post(self.control(picker, IDOK), BM_CLICK)
        self.wait("native color picker to close", lambda: not self.owns(picker))
        assert_equal(self.edit_text(button).rstrip("\u2026"), ACCENT_HEX, "Selected browser accent")

    def save(self, dialog):
        self.post(self.control(dialog, IDOK), BM_CLICK)
        self.wait("Astra Settings to save", lambda: not self.owns(dialog))


def accent_pixels(capture, dark):
    # Sample the actual tab indicator. The dark palette lifts the user accent
    # 41% toward white, and light mode uses the chosen RGB value directly.
    rgb = [(59 * accent + 41 * 255) // 100 for accent in ACCENT] if dark else ACCENT
    bgr = bytes(reversed(rgb))
    count = 0
    offset = capture.pixels.find(bgr)
    while offset >= 0:
        count += offset % 4 == 0
        offset = capture.pixels.find(bgr, offset + 1)
    return count


def geometry(smoke, title, edit, *, during_resize=False):
    left, top, right, bottom = title.bounds(title.frame)
    origin_x, origin_y = title.screen_point(0, 0)
    if not 0 <= origin_y - top <= title.px(5):
        raise SmokeFailure("The client area does not start in the integrated title bar")
    address = edit_rect(smoke, title.frame, edit)
    address["left"] -= origin_x
    address["top"] -= origin_y
    client_width = title.client_width()
    if not 0 <= address["left"] < address["left"] + address["width"] <= client_width:
        return None  # WM_SIZE can reach the frame before the address layout has settled.
    # The tab-search button sits between the horizontal drag grip and caption buttons.
    gap_x, gap_y = title.screen_point(client_width - title.px(210), title.px(20))
    caption_hits = {name: title.hit(point) for name, point in title.buttons().items()}
    gap_hit = title.hit((gap_x, gap_y))
    # The app suppresses caption targets while its published bounds are stale.
    if not during_resize and (caption_hits != BUTTON_HITS or gap_hit != HTCAPTION):
        return None
    return {
        "window_size": [right - left, bottom - top],
        "client_origin_in_capture": [origin_x - left, origin_y - top],
        "client_width": client_width,
        "address_edit_in_client": address,
        "caption_hits": caption_hits,
        "caption_gap_in_capture": [gap_x - left, gap_y - top],
        "caption_gap_hit": gap_hit,
        "opaque_chrome_in_capture": [origin_x - left + title.px(3), gap_y - top],
        "address_hit": title.verify_address(edit),
    }


def rounded_chrome_pixels(image, title, state, density):
    """Sample the painted silhouettes of the selected tab and address field."""
    px = title.px
    compact = density == "compact"
    origin_x, origin_y = state["client_origin_in_capture"]

    def sample(x, y):
        return pixel(image, origin_x + x, origin_y + y)

    def near(first, second):
        return all(abs(a - b) <= 1 for a, b in zip(first, second))

    toolbar_top = px(34 if compact else 40)
    edit = state["address_edit_in_client"]
    center_x = edit["left"] + edit["width"] // 2
    center_y = edit["top"] + edit["height"] // 2
    surface = sample(center_x, toolbar_top + px(2))
    tray = pixel(image, *state["opaque_chrome_in_capture"])

    # In this wide layout the site info and bookmark buttons flank the edit.
    side = px(30 if compact else 34)
    pad = 0 if compact else px(1)
    left = edit["left"] - px(4) - side
    right = edit["left"] + edit["width"] + px(4) + side
    top = center_y - side // 2 - pad
    bottom = top + side + 2 * pad
    outer_rows = (top + px(3), bottom - 1 - px(3))
    outer_columns = (left + px(2), right - 1 - px(2))
    address = {
        "bounds_in_client": [left, top, right, bottom],
        "toolbar_rgb": surface,
        "corner_rgb": [sample(x, y) for y in outer_rows for x in outer_columns],
        "center_rgb": [sample(center_x, y) for y in outer_rows],
    }
    address["passed"] = (
        all(near(rgb, surface) for rgb in address["corner_rgb"])
        and all(not near(rgb, surface) for rgb in address["center_rgb"])
        and near(*address["center_rgb"])
    )

    # Find the uninterrupted tinted interior above the selected tab's lower
    # border. Both rounded ends and the gap below should expose the tray.
    base_y = toolbar_top - px(6)
    runs = []
    start = 0
    for color, group in itertools.groupby(sample(x, base_y) for x in range(state["client_width"])):
        end = start + sum(1 for _ in group)
        if not near(color, tray):
            runs.append((end - start, start, end - 1, color))
        start = end
    width, left, right, fill = max(runs, default=(0, 0, 0, None))
    tab = {"tray_rgb": tray, "base_fill_width": width, "passed": False}
    if width >= px(80):
        top_y = px(4 if compact else 6)
        center = (left + right) // 2
        tab.update(
            base_span_in_client=[left, right],
            fill_rgb=fill,
            corner_rgb=[sample(left, top_y), sample(right, top_y)],
            top_center_rgb=sample(center, top_y + px(2)),
            gap_rgb=[sample(x, toolbar_top - 1) for x in (left, center, right)],
        )
        tab["passed"] = (
            not near(surface, tray)
            and all(near(rgb, tray) for rgb in tab["corner_rgb"])
            and near(tab["top_center_rgb"], fill)
            and all(near(rgb, tray) for rgb in tab["gap_rgb"])
        )
    return {"address_field": address, "selected_tab": tab}


def reference_address_advances(native, height, family):
    gdi = ctypes.WinDLL("gdi32", use_last_error=True)
    create_font = bind(gdi, "CreateFontW", wintypes.HANDLE, *([ctypes.c_int] * 5),
                       *([wintypes.DWORD] * 8), wintypes.LPCWSTR)
    get_face = bind(gdi, "GetTextFaceW", ctypes.c_int, wintypes.HDC,
                    ctypes.c_int, wintypes.LPWSTR)
    measure = bind(gdi, "GetTextExtentPoint32W", wintypes.BOOL, wintypes.HDC,
                   wintypes.LPCWSTR, ctypes.c_int, ctypes.POINTER(wintypes.SIZE))
    dc = native.create_dc(None)
    if not dc:
        raise win_error("CreateCompatibleDC for address font reference")
    font = previous = None
    try:
        # Normal weight, DEFAULT_CHARSET and CLEARTYPE_QUALITY in physical pixels.
        font = create_font(-height, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, family)
        if not font:
            raise win_error(f"CreateFontW({family})")
        previous = native.select_object(dc, font)
        if not previous or previous == ctypes.c_void_p(-1).value:
            previous = None
            raise win_error(f"SelectObject({family})")
        face = ctypes.create_unicode_buffer(64)
        if not get_face(dc, len(face), face):
            raise win_error(f"GetTextFaceW({family})")

        def width(text):
            size = wintypes.SIZE()
            if not measure(dc, text, len(text), ctypes.byref(size)):
                raise win_error(f"GetTextExtentPoint32W({family})")
            return size.cx

        leading = width(ADDRESS_FONT_PREFIX)
        return {"resolved_face": face.value,
                "advances_px": [width(ADDRESS_FONT_PREFIX + sample) - leading
                                for sample in ADDRESS_FONT_SAMPLES]}
    finally:
        if previous:
            native.select_object(dc, previous)
        if font:
            native.delete_object(font)
        native.delete_dc(dc)


def verify_address_typography(smoke, title, edit, report):
    browser = smoke.browser
    width = edit_rect(smoke, title.frame, edit)["width"]
    original = browser.edit_text(edit)
    check = report["native_address_typography"] = {
        "dpi": title.dpi, "reference_height_px": title.px(14),
        "samples": ADDRESS_FONT_SAMPLES, "observed_advances_px": [],
    }

    def trailing_position(sample):
        # Measure the same trailing glyph with and without the sample so the
        # edit's left inset and the common prefix cancel out.
        content = ADDRESS_FONT_PREFIX + sample
        fixture = content + "|"
        if not browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(fixture)):
            raise SmokeFailure("The native address edit rejected the typography fixture")
        assert_equal(browser.edit_text(edit), fixture, "Native address typography input")
        result = browser.scalar(edit, EM_POSFROMCHAR, len(content))
        if result == -1:
            raise SmokeFailure("Native address edit rejected the trailing glyph index")
        return ctypes.c_short(result & 0xffff).value

    try:
        left = trailing_position("")
        for sample in ADDRESS_FONT_SAMPLES:
            right = trailing_position(sample)
            if not 0 <= left < right < width:
                raise SmokeFailure(f"Typography fixture is clipped in the address edit: {left}, {right}, {width}")
            check["observed_advances_px"].append(right - left)
    finally:
        if not browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(original)):
            raise SmokeFailure("The native address edit could not restore its initial text")

    references = check["references"] = {}
    for family in ("Segoe UI", "Segoe UI Variable Text", "Consolas"):
        sample = reference_address_advances(smoke.native, title.px(14), family)
        error = max(abs(actual - expected) for actual, expected in zip(
            check["observed_advances_px"], sample["advances_px"], strict=True,
        ))
        references[family] = {**sample, "max_error_px": error}
    matches = [
        family for family, sample in references.items()
        if family.startswith("Segoe UI") and sample["resolved_face"].startswith("Segoe UI")
        and sample["max_error_px"] <= 1
    ]
    if not matches or references["Consolas"]["max_error_px"] <= 1:
        raise SmokeFailure(f"Native address advances do not distinguish a Segoe UI reference: {check}")
    check["matching_references"] = matches


def selected_tab_bounds(smoke, title):
    with client_for(smoke, title.frame) as client:
        selected = [
            client.location(child) for child in client.children()
            if client.integer(13, "accRole", child) == ROLE_PAGE_TAB
            and client.integer(14, "accState", child) & STATE_SELECTED
        ]
    assert_equal(len(selected), 1, "Number of selected native tabs")
    screen_x, screen_y, width, height = selected[0]
    frame_x, frame_y, _, _ = title.bounds(title.frame)
    inset = title.px(5)
    left = screen_x - frame_x
    top = screen_y - frame_y
    return (left + inset, top + inset, left + width - inset, top + height - inset)


def measure_contrast_tab(image, area, windows):
    left, top, right, bottom = area
    if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
        raise SmokeFailure(f"Selected tab crop is outside the browser capture: {area}")
    paper = tuple(windows["highlight_rgb"])
    ink = tuple(windows["highlight_text_rgb"])
    counts = Counter(pixel(image, x, y) for y in range(top, bottom) for x in range(left, right))
    total = counts.total()
    background = counts[paper]
    # GDI may antialias the glyphs. Require near-foreground samples in all
    # three channels so that an unrelated hue cannot supply the missing ink.
    foreground = sum(
        count for color, count in counts.items()
        if all(abs(value - target) * 100 <= max(100, abs(target - base) * 17)
               for value, target, base in zip(color, ink, paper))
    )
    distinguishable = (
        paper != tuple(windows["window_rgb"])
        and max(abs(target - base) for target, base in zip(ink, paper)) >= 16
    )
    return {
        "crop": area,
        "highlight_rgb": paper,
        "highlight_text_rgb": ink,
        "dominant_rgb": counts.most_common(1)[0][0],
        "highlight_pixels": background,
        "highlight_text_core_pixels": foreground,
        "total_pixels": total,
        "system_colors_distinguishable": distinguishable,
        "passed": distinguishable and background * 2 > total and foreground >= 3,
    }


def capture(smoke, title, edit, name, theme, windows, *, expect_accent=True,
            during_resize=False, check_rounding=None, check_contrast_tab=False):
    attempts = {}

    def inspect(image, state, flags, tab_area):
        if [image.width, image.height] != state["window_size"]:
            return None
        # The caption grip may expose system material. Sample the solid gutter
        # beside the vertical-tabs button to verify the underlying palette.
        x, y = state["opaque_chrome_in_capture"]
        color = pixel(image, x, y)
        if windows["contrast"]:
            correct = list(color) == windows["window_rgb"]
            accent_count = None
        else:
            correct = max(color) < 80 if theme == "dark" else min(color) > 185
            accent_count = accent_pixels(image, theme == "dark")
            correct = correct and (accent_count >= 12 if expect_accent else accent_count < 12)
        # Two native caption-button centers are sampled away from the window edges.
        left, top, _, _ = title.bounds(title.frame)
        glyph_colors = {}
        for button in ("maximize", "close"):
            cx, cy = title.buttons()[button]
            radius = title.px(7)
            colors = {pixel(image, dx - left, dy - top)
                      for dx in range(cx - radius, cx + radius + 1)
                      for dy in range(cy - radius, cy + radius + 1)}
            glyph_colors[button] = len(colors)
        result = {**state, "requested_palette": theme, "opaque_chrome_rgb": color,
                  "caption_gap_rgb": pixel(image, *state["caption_gap_in_capture"]),
                  "custom_accent_pixels": accent_count, "caption_color_counts": glyph_colors,
                  "print_window_flags": flags}
        if check_rounding and not windows["contrast"]:
            corners = rounded_chrome_pixels(image, title, state, check_rounding)
            result["rounded_chrome"] = corners
            correct = correct and all(control["passed"] for control in corners.values())
        elif check_rounding:
            result["rounded_chrome"] = {"status": "unverified", "reason": "Windows contrast theme is active"}
        if tab_area:
            result["contrast_selected_tab"] = measure_contrast_tab(image, tab_area, windows)
            correct = correct and result["contrast_selected_tab"]["passed"]
        attempts[flags] = image, result
        if correct and all(count >= 2 for count in glyph_colors.values()):
            return image, result
        return None

    def painted():
        state = geometry(smoke, title, edit, during_resize=during_resize)
        if not state:
            return None
        tab_area = selected_tab_bounds(smoke, title) if check_contrast_tab and not during_resize else None
        capture_error = None
        for flags in (PW_RENDERFULLCONTENT, 0):
            try:
                image = smoke.browser.capture(title.frame, flags)
            except OSError as error:
                capture_error = error
                continue
            if result := inspect(image, state, flags, tab_area):
                return result
        if not attempts and capture_error:
            raise capture_error
        return None

    try:
        image, result = smoke.wait(f"native appearance pixels in {name}", painted)
    except SmokeFailure:
        for flags, (image, result) in attempts.items():
            filename = f"attempted-{name}-{flags}"
            image.save(smoke.args.out / f"{filename}.png")
            (smoke.args.out / f"{filename}.json").write_text(
                json.dumps(result, indent=2) + "\n", encoding="utf-8",
            )
        raise
    filename = f"{name}.png"
    image.save(smoke.args.out / filename)
    return {**result, "screenshot": filename}


def verify_contrast_address_hint(smoke, title, edit, windows, report):
    result = report["contrast_address_hint"] = {"status": "unverified"}
    if not windows["contrast"]:
        result["reason"] = "Windows contrast themes are off in this session"
        return

    paper, ink = windows["window_rgb"], windows["window_text_rgb"]
    channel = max(range(3), key=lambda i: abs(ink[i] - paper[i]))
    distance = abs(ink[channel] - paper[channel])
    if distance < 16:
        result["reason"] = "System window colors differ too little for a dimming check"
        return
    direction = 1 if ink[channel] > paper[channel] else -1
    attempts = result["captures"] = {}

    def painted():
        assert_equal(smoke.browser.edit_text(edit), "", "Empty native address edit")
        last_error = None
        for flags in (PW_CLIENTONLY, PW_CLIENTONLY | PW_RENDERFULLCONTENT):
            try:
                image = smoke.browser.capture(edit, flags)
            except OSError as error:
                last_error = error
                continue
            end = min(image.width // 2, title.px(230))
            if end <= title.px(12) or image.height < title.px(12):
                continue
            # Avoid the caret at the left and sample the separate empty region
            # for the background. Test repeated ink pixels to allow for antialiasing.
            counts = Counter(
                pixel(image, x, y)[channel]
                for y in range(image.height // 4, image.height * 3 // 4)
                for x in range(title.px(4), end)
            )
            closest = max(
                ((value - paper[channel]) * direction for value, count in counts.items() if count >= 3),
                default=0,
            )
            background = pixel(image, image.width * 7 // 8, image.height // 2)
            attempts[flags] = {
                "background_rgb": background,
                "channel_toward_expected_ink": round(closest / distance, 3),
            }
            # The original hint blends only 75% of the system ink. Allow
            # a coverage margin for glyph antialiasing and COLORREF rounding.
            if list(background) == paper and closest * 100 >= distance * 83:
                return image, flags
        if not attempts and last_error:
            raise last_error
        return None

    image, flags = smoke.wait("system foreground in the high contrast address hint", painted)
    screenshot = "high-contrast-address-hint.png"
    image.save(smoke.args.out / screenshot)
    result.update(status="verified", screenshot=screenshot, print_window_flags=flags)


def measure_suggestion_row(image, area, paper, ink):
    left, top, right, bottom = area
    if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
        raise SmokeFailure(f"Suggestion row crop is outside the popup capture: {area}")
    paper, ink = tuple(paper), tuple(ink)
    separation = [abs(target - base) for target, base in zip(ink, paper)]
    background = 0
    foreground = [0, 0]
    for y in range(top, bottom):
        for x in range(left, right):
            color = pixel(image, x, y)
            if color == paper:
                background += 1
            elif all(abs(value - target) * 100 <= max(100, distance * 17)
                     for value, target, distance in zip(color, ink, separation)):
                foreground[int(y >= (top + bottom) // 2)] += 1
    total = (right - left) * (bottom - top)
    return {
        "crop": area,
        "expected_fill_rgb": paper,
        "expected_text_rgb": ink,
        "fill_pixels": background,
        "upper_and_lower_text_core_pixels": foreground,
        "total_pixels": total,
        "passed": max(separation) >= 16 and background * 2 > total and min(foreground) >= 3,
    }


def verify_contrast_suggestions(smoke, isolated, title, windows, report):
    if windows["window_rgb"] == windows["highlight_rgb"]:
        raise SmokeFailure("The Windows palette cannot distinguish selected suggestion fill")
    browser = smoke.browser
    omnibox = Omnibox(smoke, title.frame)
    query = "contrast palette fixture"
    origin_x, origin_y, _, _ = omnibox.show(query)
    popup = omnibox.popup()
    if popup is None:
        raise SmokeFailure("The owned Astra suggestions popup closed before capture")
    isolated.window_thread(browser, popup)
    evidence = report["contrast_suggestions"] = {"status": "unverified"}
    with client_for(smoke, popup) as client:
        assert_equal(client.owner(), popup, "Accessible lookup for the suggestions popup")
        row = 1  # The unused phrase has only its search-provider fallback.
        assert_equal(client.integer(13, "accRole", row), ROLE_LIST_ITEM, "Suggestion row role")
        evidence["row"] = client.name(row)
        if not evidence["row"].endswith(query):
            raise SmokeFailure(f"Unexpected fixture suggestion: {evidence['row']!r}")
        x, y, width, height = client.location(row)
        x, y = x - origin_x, y - origin_y
        inset = title.px(4)
        area = x + inset, y + inset, x + width - inset, y + height - inset

        def verify_state(name, selected, paper, ink):
            def painted():
                state = client.integer(14, "accState", row)
                if bool(state & STATE_SELECTED) != selected or not omnibox.focused():
                    return None
                image = browser.capture(popup, PW_CLIENTONLY)
                result = evidence[name] = measure_suggestion_row(image, area, paper, ink)
                return image if result["passed"] else None

            image = smoke.wait(f"contrast suggestion pixels for the {name} row", painted)
            screenshot = f"contrast-suggestions-{name}.png"
            image.save(smoke.args.out / screenshot)
            evidence[name]["screenshot"] = screenshot

        verify_state("unselected", False, windows["window_rgb"], windows["window_text_rgb"])
        browser.key(omnibox.edit, VK_DOWN)
        verify_state("selected", True, windows["highlight_rgb"], windows["highlight_text_rgb"])
    omnibox.dismiss()
    evidence["status"] = "verified"


def exercise(smoke, isolated, database, report):
    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame with a native edit", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    smoke.blank_tab(frame)
    title = TitleBar(smoke, frame)
    edit = browser.address(frame)
    wide = title.px(1000), title.px(680)
    resize(smoke, frame, *wide)

    windows = windows_appearance(isolated.user)
    if smoke.args.require_high_contrast:
        assert_equal(windows, report["windows_appearance"], "Windows contrast palette at startup")
    report["windows_appearance"] = windows
    capture_case = partial(
        capture, smoke, title, edit, windows=windows, check_contrast_tab=smoke.args.require_high_contrast,
    )
    report["dpi"] = title.dpi
    system_theme = windows.get("app_theme", "contrast")
    cases = report["captures"] = {}
    baseline = cases["system_before"] = capture_case(
        "system-before", system_theme,
        expect_accent=False, check_rounding="regular",
    )
    verify_contrast_address_hint(smoke, title, edit, windows, report)
    if smoke.args.require_high_contrast:
        assert_equal(report["contrast_address_hint"]["status"], "verified", "High contrast address hint")
    verify_address_typography(smoke, title, edit, report)

    dialog = browser.settings(isolated)
    assert_equal(browser.mode(browser.control(dialog, THEME_CONTROL)), "Follow system", "Initial theme")
    assert_equal(browser.checkbox_state(browser.control(dialog, COMPACT_CONTROL)), False, "Initial density")
    for theme in ("Light", "Dark"):
        browser.select_theme(dialog, theme)
        browser.save(dialog)
        palette = theme.lower()
        regular = cases[f"{palette}_regular"] = capture_case(
            f"{palette}-regular", palette,
            expect_accent=False, check_rounding="regular",
        )
        assert_equal(regular["address_edit_in_client"]["top"],
                     baseline["address_edit_in_client"]["top"], f"{theme} regular address edit position")
        verify_address_typography(smoke, title, edit, regular)
        dialog = browser.settings(isolated)

    browser.select_theme(dialog, "Light")
    browser.set_checkbox(dialog, MICA_CONTROL, False)
    browser.set_checkbox(dialog, COMPACT_CONTROL, True)
    browser.choose_accent(isolated, dialog)
    browser.save(dialog)

    def compact_layout():
        return edit_rect(smoke, frame, edit)["top"] - title.screen_point(0, 0)[1] < (
            baseline["address_edit_in_client"]["top"] - title.px(5)
        )

    smoke.wait("compact address edit to move up within the client", compact_layout)
    cases["light_compact"] = capture_case("light-compact", "light", check_rounding="compact")
    verify_address_typography(smoke, title, edit, cases["light_compact"])
    verify_chrome_icons(smoke, title, cases["light_compact"], windows, report)

    dialog = browser.settings(isolated)
    browser.select_theme(dialog, "Dark")
    browser.save(dialog)
    cases["dark_compact"] = capture_case("dark-compact", "dark", check_rounding="compact")
    verify_address_typography(smoke, title, edit, cases["dark_compact"])
    verify_chrome_icons(smoke, title, cases["dark_compact"], windows, report)

    dialog = browser.settings(isolated)
    browser.select_theme(dialog, "Follow system")
    browser.save(dialog)
    cases["system_compact"] = capture_case("system-compact", system_theme)
    verify_address_typography(smoke, title, edit, cases["system_compact"])
    widths = [cases["system_compact"]["address_edit_in_client"]["width"]]
    resize_samples = report["live_resize"] = []

    def narrower_address():
        current = edit_rect(smoke, frame, edit)["width"]
        return current if current < widths[-1] else None

    browser.scalar(frame, WM_ENTERSIZEMOVE)
    try:
        # These messages and SetWindowPos use only the disposable browser HWND.
        for width_dip, height_dip in ((850, 630), (650, 570)):
            resize(smoke, frame, title.px(width_dip), title.px(height_dip))
            widths.append(smoke.wait("address edit to narrow during resize", narrower_address))
            resize_samples.append(capture_case(f"resizing-{width_dip}", system_theme, during_resize=True))
    finally:
        browser.scalar(frame, WM_EXITSIZEMOVE)
    resize(smoke, frame, *wide)
    smoke.wait("address edit to recover its original width",
               lambda: edit_rect(smoke, frame, edit)["width"] == widths[0])
    restored = smoke.wait("restored native caption geometry", lambda: geometry(smoke, title, edit))
    assert_equal(restored, {key: cases["system_compact"][key] for key in restored}, "Restored chrome geometry")
    report["restored_geometry"] = restored
    if smoke.args.require_high_contrast:
        verify_contrast_suggestions(smoke, isolated, title, windows, report)

    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")
    saved = read_session(database)
    if not saved or (0, 0, 0) not in saved[0]:
        raise SmokeFailure("The disposable profile has no SQLite settings row")
    settings = saved[0][(0, 0, 0)]
    expected = {"theme": "system", "accent": int(ACCENT_HEX[1:], 16), "compact": True, "mica": False}
    persisted = {key: settings.get(key) for key in expected}
    assert_equal(persisted, expected, "Persisted appearance preferences")
    report["persisted"] = persisted


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--require-high-contrast", action="store_true",
                        help="Require a preconfigured Windows contrast theme and verify the selected tab colors.")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 3
    began = time.monotonic()
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "executable": str(args.exe),
        "sha256": checksum,
        "status": "failed",
        "require_high_contrast": args.require_high_contrast,
        "scope": (
            "One isolated desktop at its current DPI and Windows appearance. When contrast is active, "
            "pixel checks cover the system palette and address hint, and the picker is verified "
            "through its control and SQLite. The strict contrast case also measures the active tab's "
            "system selection colors across Astra themes and with a saved custom accent, plus the "
            "ordinary and keyboard-selected rows of the native suggestions popup. "
            "Address edit character advances are compared with Windows font references at that DPI "
            "in regular and compact density for system, light and dark theme settings. "
            "The resize samples exercise native layout while the sizing state is active. Desktop presentation, "
            "Snap flyout, Mica appearance, cross-monitor transitions, and frame pacing are outside this check."
        ),
    }
    try:
        if args.require_high_contrast:
            windows = report["windows_appearance"] = windows_appearance(isolated.user)
            if not windows["contrast"]:
                raise SmokeFailure("Windows contrast themes are off in this session")
        with disposable_workspace() as workspace, loopback_fixture() as server:
            profile = workspace / "data"
            database = profile / "profiles" / "Default" / "session.sqlite3"
            smoke = Smoke(args, profile, server)
            browser = AppearanceBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, database, report)
            finally:
                browser.cleanup()
        if args.require_high_contrast:
            assert_equal(
                windows_appearance(isolated.user), windows, "Windows contrast palette at the end of the check",
            )
        report["status"] = "passed"
        print("PASS  Native appearance controls, address typography, title bar pixels, compact layout, "
              "and in-progress resize")
    except (OSError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - began, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
