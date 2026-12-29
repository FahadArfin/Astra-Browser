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
from statistics import median
import subprocess
import sys
import time
import winreg

from chrome_icon_probe import verify_chrome_icons
from isolated_checks import check_desktop
from keyboard_nav import VK_TAB
from local_suggestions import Omnibox, VK_DOWN
from msaa_live import ROLE_LIST_ITEM, ROLE_PAGE_TAB, STATE_SELECTED, client_for
from performance_settings import CB_ERR, CB_SELECTSTRING, START_FRESH, SettingsBrowser
from settings_tab import (
    SETTINGS_CATEGORY_IDS, SETTINGS_CATEGORY_PICKER, SETTINGS_SEARCH, find_settings_tab,
    get_settings_control, notify_combo_changed, settings_status, wait_for_settings_tab,
)
from smoke import (
    PW_RENDERFULLCONTENT, VK_CONTROL, Smoke, SmokeFailure, WM_CLOSE, WM_SETTEXT, bind, loopback_fixture, win_error,
)
from titlebar import BUTTON_HITS, HTCAPTION, TitleBar
from visual import edit_rect, pixel, resize
from wheel_live import IsolatedWheel
from wizard import BM_CLICK, IDOK, assert_equal, disposable_workspace, read_session


THEME_CONTROL = 110
ACCENT_CONTROL = 111
MICA_CONTROL = 112
COMPACT_CONTROL = 115
VERTICAL_CONTROL = 113
BACKGROUND_CONTROL = 123
BACKGROUND_PREVIEW = 169
ACCENT_PRESETS = (*range(170, 175), *range(180, 189))
ROSE_PRESET = 172
ROSE_HEX = "#D64480"
THEME_PREVIEW = 832
THEME_CHOICES = {"Follow system": (166, "System"), "Light": (167, "Light"), "Dark": (168, "Dark")}
BACKGROUNDS = {
    "Match browser theme": "auto", "Alpine night": "night", "Alpine dawn": "dawn", "Solid color": "plain",
}
FINAL_BACKGROUND = "Alpine dawn"
COLOR_FIELDS = (706, 707, 708)  # Win32 ChooseColor RGB edit controls.
ACCENT = (201, 47, 131)
ACCENT_HEX = "#C92F83"
WM_ENTERSIZEMOVE = 0x0231
WM_EXITSIZEMOVE = 0x0232
GA_ROOT = 2
GA_ROOTOWNER = 3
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
        dialog = self.open_settings("Appearance")
        isolated.window_thread(self, dialog)
        return dialog

    def theme_controls(self, dialog, contrast):
        choices = {label: get_settings_control(self, dialog, identifier)
                   for label, (identifier, _) in THEME_CHOICES.items()}
        combo = get_settings_control(self, dialog, THEME_CONTROL)
        preview = get_settings_control(self, dialog, THEME_PREVIEW)
        if contrast:
            if not combo or preview or any(choices.values()):
                raise SmokeFailure("Expected the theme combo in Windows contrast mode")
            return combo
        if combo or not preview or not all(choices.values()):
            raise SmokeFailure("Expected the preview and three visible browser theme choices")
        for label, control in choices.items():
            self.require_radio(control, THEME_CHOICES[label][1])
        return choices

    def require_radio(self, control, label):
        style = bind(ctypes.WinDLL("user32.dll"), "GetWindowLongW", ctypes.c_long, wintypes.HWND, ctypes.c_int)
        assert_equal(self.class_of(control), "Button", f"{label} control class")
        assert_equal(style(control, -16) & 0xF, 9, f"{label} native auto radio button style")
        assert_equal(self.edit_text(control), label, f"{label} radio button caption")

    def selected_theme(self, controls):
        if not isinstance(controls, dict):
            return self.mode(controls)
        checked = [label for label, button in controls.items() if self.checkbox_state(button)]
        return checked[0] if len(checked) == 1 else None

    def select_combo(self, dialog, identifier, label):
        choice = self.control(dialog, identifier)
        value = ctypes.create_unicode_buffer(label)
        if self.send(choice, CB_SELECTSTRING, CB_ERR, value) == CB_ERR:
            raise SmokeFailure(f"Missing appearance choice {label!r} in control {identifier}")
        assert_equal(self.mode(choice), label, f"Selected appearance choice in control {identifier}")
        notify_combo_changed(self, dialog, choice, identifier)

    def select_theme(self, dialog, label, contrast):
        controls = self.theme_controls(dialog, contrast)
        if isinstance(controls, dict):
            self.post(controls[label], BM_CLICK)
        else:
            self.select_combo(dialog, THEME_CONTROL, label)
        self.wait(f"{label} browser theme to apply live", lambda: (
            self.selected_theme(controls) == label and settings_status(self, dialog) == "Changes saved"
        ))

    def background_control(self, pane, isolated):
        self.search_settings(pane, "new tab background", "New tab background  ·  Appearance")
        combo = self.control(pane, BACKGROUND_CONTROL)
        self.wait_for_setting_focus(combo)
        self.require_in_settings_viewport(pane, isolated, combo)
        return combo

    def require_in_settings_viewport(self, pane, isolated, control):
        rect, client, origin = wintypes.RECT(), wintypes.RECT(), wintypes.POINT()
        if (not self.native.window_rect(control, ctypes.byref(rect))
                or not isolated.client_rect(pane, ctypes.byref(client))
                or not isolated.to_screen(pane, ctypes.byref(origin))):
            raise win_error("Measure the visible Settings control")
        if not (origin.x <= rect.left < rect.right <= origin.x + client.right
                and origin.y <= rect.top < rect.bottom <= origin.y + client.bottom):
            raise SmokeFailure(f"Settings did not reveal the whole control {self.control_id(control)}")

    def set_checkbox(self, dialog, control_id, checked):
        control = self.control(dialog, control_id)
        if self.checkbox_state(control) != checked:
            self.post(control, BM_CLICK)
            self.wait(f"appearance checkbox {control_id} to apply live", lambda: (
                self.checkbox_state(control) == checked and settings_status(self, dialog) == "Changes saved"
            ))

    def select_accent_preset(self, pane, contrast, database):
        radios = {identifier: get_settings_control(self, pane, identifier) for identifier in ACCENT_PRESETS}
        if contrast:
            assert_equal(any(radios.values()), False, "Accent swatches visible in Windows contrast mode")
            return {"presentation": "custom picker"}
        if not all(radios.values()):
            raise SmokeFailure(f"Expected {len(ACCENT_PRESETS)} visible accent swatches")
        self.require_radio(radios[ROSE_PRESET], "Rose")
        custom = self.control(pane, ACCENT_CONTROL)
        self.post(radios[ROSE_PRESET], BM_CLICK)

        def saved_rose():
            saved = read_session(database)
            return saved and saved[0].get((0, 0, 0), {}).get("accent") == int(ROSE_HEX[1:], 16)

        self.wait("the Rose accent swatch to apply live", lambda: (
            [key for key, radio in radios.items() if self.checkbox_state(radio)] == [ROSE_PRESET]
            and self.edit_text(custom).rstrip("\u2026") == ROSE_HEX
            and settings_status(self, pane) == "Changes saved"
            and saved_rose()
        ))
        return {"presentation": "native radio", "selected": "Rose", "live_accent": ROSE_HEX}

    def choose_accent(self, isolated, settings):
        get_ancestor = bind(isolated.user, "GetAncestor", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        root = get_ancestor(settings, GA_ROOT)
        if root not in self.frames():
            raise SmokeFailure("The accent control is outside the Astra frame")
        button = self.control(settings, ACCENT_CONTROL)
        existing_windows = set(self.owned_windows())
        self.post(button, BM_CLICK)

        def color_picker():
            # Win32 assigns a child-owned common dialog to its top-level root.
            return next((hwnd for hwnd in self.owned_windows()
                         if hwnd not in existing_windows and self.class_of(hwnd) == "#32770"
                         and get_ancestor(hwnd, GA_ROOTOWNER) == root), None)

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
        self.wait("browser accent to apply live", lambda: settings_status(self, settings) == "Changes saved")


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
        # Normal weight, DEFAULT_CHARSET and ANTIALIASED_QUALITY in physical pixels.
        font = create_font(-height, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 4, 0, family)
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


def verify_appearance_layout(smoke, isolated, title, original_size, contrast):
    browser, frame = smoke.browser, title.frame
    pane = browser.settings(isolated)
    mica = browser.control(pane, MICA_CONTROL)
    vertical = browser.control(pane, VERTICAL_CONTROL)
    search = browser.control(pane, SETTINGS_SEARCH)
    sidebar = get_settings_control(browser, pane, SETTINGS_CATEGORY_IDS["Appearance"], visible=False)
    picker = get_settings_control(browser, pane, SETTINGS_CATEGORY_PICKER, visible=False)
    if not sidebar or not picker:
        raise SmokeFailure("Appearance requires desktop and compact category navigation")
    preview = None if contrast else browser.control(pane, THEME_PREVIEW)
    theme_choices = [] if contrast else [browser.control(pane, identifier) for identifier, _ in THEME_CHOICES.values()]

    def reading(compact):
        left, top, right, bottom = title.bounds(pane)

        def bounds(control):
            x1, y1, x2, y2 = title.bounds(control)
            return (x1 - left, y1 - top, x2 - left, y2 - top)

        chrome, tabs, field = bounds(mica), bounds(vertical), bounds(search)
        navigation = bounds(picker if compact else sidebar)
        column_left = navigation[0] if compact else field[0]
        width = field[2] - column_left
        if compact:
            navigation_fits = (
                navigation[2] <= field[0] and abs(navigation[1] - field[1]) <= 2
                or navigation[0] == field[0] and navigation[1] < field[1]
            )
        else:
            navigation_fits = navigation[2] < field[0]
        if not (
            abs(chrome[0] - tabs[0]) <= 2 and abs(chrome[2] - tabs[2]) <= 2
            and (chrome[3] <= tabs[1] or tabs[3] <= chrome[1])
            and column_left < chrome[0] < chrome[2] <= field[2] <= right - left
            and title.px(300) <= width <= title.px(810) + 2
            and browser.native.visible(picker) == compact and browser.native.visible(sidebar) != compact
            and navigation_fits
        ):
            return None
        result = {"pane_size": (right - left, bottom - top), "column_width": width, "navigation": navigation,
                  "search": field, "chrome_checkbox": chrome, "tabs_checkbox": tabs}
        if preview:
            artwork = bounds(preview)
            buttons = [bounds(control) for control in theme_choices]
            if not (
                all(browser.native.visible(control) for control in (preview, *theme_choices))
                and column_left < artwork[0] < artwork[2] < field[2] and artwork[1] >= field[3]
                and abs(width - (artwork[2] - artwork[0]) - title.px(48)) <= title.px(12)
                and all(abs(x2 - x1 - title.px(100)) <= 1 and y2 - y1 == title.px(40)
                        for x1, y1, x2, y2 in buttons)
                and len({(y1, y2) for _, y1, _, y2 in buttons}) == 1
                and all(first[2] <= second[0] for first, second in zip(buttons, buttons[1:]))
            ):
                return None
            result.update(theme_preview=artwork, theme_choices=buttons)
        return result

    try:
        desktop = smoke.wait("one Appearance column beside the desktop sidebar", lambda: reading(False))
        try:
            resize(smoke, frame, min(title.px(650), original_size[0] * 2 // 3), original_size[1])
            narrow = smoke.wait("one Appearance column with the compact category picker", lambda: reading(True))
        finally:
            resize(smoke, frame, *original_size)
        smoke.wait("the restored desktop Appearance layout", lambda: reading(False) == desktop)
        if narrow["column_width"] >= desktop["column_width"]:
            raise SmokeFailure("The Appearance column did not narrow after resizing")
        return {"desktop": desktop, "narrow": narrow}
    finally:
        browser.close_settings(pane)


def capture_background(smoke, title, windows, stage, expected, result):
    browser, frame = smoke.browser, title.frame
    smoke.blank_tab(frame)

    def painted():
        client_left, client_top, client_right, client_bottom = title.client_bounds()
        window_left, window_top, _, _ = title.bounds(frame)
        page_top = client_top + title.px(105)
        points = [(client_left - window_left + (client_right - client_left) * x // 100,
                   page_top - window_top + (client_bottom - page_top) * y // 100)
                  for y in (23, 38, 54, 71) for x in (4, 8, 92, 96)]
        for flags in (PW_RENDERFULLCONTENT, 0):
            try:
                image = browser.capture(frame, flags)
            except OSError as error:
                result["capture_error"] = str(error)
                continue
            if not all(0 <= x < image.width and 0 <= y < image.height for x, y in points):
                continue
            samples = [pixel(image, x, y) for x, y in points]
            luma = median(sum(rgb) / 3 for rgb in samples)
            unique = len(set(samples))
            result["last_sample"] = {"rgb": samples, "unique_colors": unique, "median_brightness": luma}
            if windows["contrast"]:
                correct = set(samples) == {tuple(windows["window_rgb"])}
            elif expected == "plain":
                correct = unique == 1 and (8 <= luma < 100 if windows["app_theme"] == "dark" else luma > 185)
            else:
                correct = unique >= 8 and (luma < 105 if expected == "night" else luma > 150)
            if correct:
                return image
        return None

    image = smoke.wait(f"the {stage} new tab background to paint", painted)
    screenshot = f"background-{stage}.png"
    image.save(smoke.args.out / screenshot)
    result["screenshot"] = screenshot


def preview_background(smoke, isolated, title, pane, windows, result):
    browser, frame = smoke.browser, title.frame
    combo = browser.control(pane, BACKGROUND_CONTROL)
    button = browser.control(pane, BACKGROUND_PREVIEW)
    browser.key(combo, VK_TAB)
    browser.wait_for_setting_focus(button)
    browser.require_in_settings_viewport(pane, isolated, button)
    assert_equal(browser.edit_text(button), "Preview in new tab", "Wallpaper preview button")

    def tab_count():
        with client_for(smoke, frame) as client:
            return sum(client.integer(13, "accRole", child) == ROLE_PAGE_TAB for child in client.children())

    before = tab_count()
    browser.post(button, BM_CLICK)
    smoke.blank_tab(frame)
    smoke.wait("the new preview tab alongside Settings", lambda: (
        tab_count() == before + 1 and browser.owns(pane) and find_settings_tab(browser, frame) is None
    ))
    capture_background(smoke, title, windows, "night", "night", result)
    browser.key(frame, ord("W"), VK_CONTROL)
    assert_equal(wait_for_settings_tab(browser, browser.wait, frame), pane, "Settings pane after closing the preview")
    assert_equal(tab_count(), before, "Tab count after closing the preview")
    assert_equal(browser.mode(combo), result["choice"], "Selected background on return to Settings")
    result["preview_returned_to_settings"] = True


def verify_backgrounds(smoke, isolated, title, windows, results):
    browser = smoke.browser
    pane = browser.settings(isolated)
    assert_equal(browser.mode(browser.background_control(pane, isolated)), "Match browser theme",
                 "Default new tab background")
    for label in ("Alpine night", "Solid color", "Match browser theme", FINAL_BACKGROUND):
        value = BACKGROUNDS[label]
        browser.select_combo(pane, BACKGROUND_CONTROL, label)
        browser.wait(f"{label} background to apply live", lambda: settings_status(browser, pane) == "Changes saved")
        expected = value if value != "auto" else ("night" if windows.get("app_theme") == "dark" else "dawn")
        result = results[value] = {"choice": label, "expected_palette": "contrast" if windows["contrast"] else expected}
        if value == "night":
            preview_background(smoke, isolated, title, pane, windows, result)
        browser.close_settings(pane)
        if value != "night":
            capture_background(smoke, title, windows, value, expected, result)
        if label != FINAL_BACKGROUND:
            pane = browser.settings(isolated)
            browser.background_control(pane, isolated)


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
    left, top, right, bottom = title.bounds(frame)
    wide = min(title.px(1000), right - left), min(title.px(680), bottom - top)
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
    controls = browser.theme_controls(dialog, windows["contrast"])
    assert_equal(browser.selected_theme(controls), "Follow system", "Initial theme")
    report["theme_control"] = "segmented theme radios" if isinstance(controls, dict) else "contrast theme list"
    assert_equal(browser.checkbox_state(browser.control(dialog, COMPACT_CONTROL)), False, "Initial density")
    for theme in ("Light", "Dark"):
        browser.select_theme(dialog, theme, windows["contrast"])
        browser.close_settings(dialog)
        palette = theme.lower()
        regular = cases[f"{palette}_regular"] = capture_case(
            f"{palette}-regular", palette,
            expect_accent=False, check_rounding="regular",
        )
        assert_equal(regular["address_edit_in_client"]["top"],
                     baseline["address_edit_in_client"]["top"], f"{theme} regular address edit position")
        verify_address_typography(smoke, title, edit, regular)
        dialog = browser.settings(isolated)

    browser.select_theme(dialog, "Light", windows["contrast"])
    browser.set_checkbox(dialog, MICA_CONTROL, False)
    browser.set_checkbox(dialog, COMPACT_CONTROL, True)
    report["accent_preset"] = browser.select_accent_preset(dialog, windows["contrast"], database)
    browser.choose_accent(isolated, dialog)

    def compact_layout():
        return edit_rect(smoke, frame, edit)["top"] - title.screen_point(0, 0)[1] < (
            baseline["address_edit_in_client"]["top"] - title.px(5)
        )

    smoke.wait("compact address edit to move up within the client", compact_layout)
    browser.close_settings(dialog)
    cases["light_compact"] = capture_case("light-compact", "light", check_rounding="compact")
    verify_address_typography(smoke, title, edit, cases["light_compact"])
    verify_chrome_icons(smoke, title, cases["light_compact"], windows, report)

    dialog = browser.settings(isolated)
    browser.select_theme(dialog, "Dark", windows["contrast"])
    browser.close_settings(dialog)
    cases["dark_compact"] = capture_case("dark-compact", "dark", check_rounding="compact")
    verify_address_typography(smoke, title, edit, cases["dark_compact"])
    verify_chrome_icons(smoke, title, cases["dark_compact"], windows, report)

    dialog = browser.settings(isolated)
    browser.select_theme(dialog, "Follow system", windows["contrast"])
    browser.close_settings(dialog)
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
            width = min(title.px(width_dip), wide[0] * width_dip // 1000)
            resize(smoke, frame, width, min(title.px(height_dip), wide[1]))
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
    report["appearance_layout"] = verify_appearance_layout(smoke, isolated, title, wide, windows["contrast"])
    backgrounds = report["backgrounds"] = {}
    verify_backgrounds(smoke, isolated, title, windows, backgrounds)
    if smoke.args.require_high_contrast:
        verify_contrast_suggestions(smoke, isolated, title, windows, report)

    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")
    saved = read_session(database)
    if not saved or (0, 0, 0) not in saved[0]:
        raise SmokeFailure("The disposable profile has no SQLite settings row")
    settings = saved[0][(0, 0, 0)]
    expected = {"theme": "system", "accent": int(ACCENT_HEX[1:], 16), "compact": True, "mica": False,
                "new_tab_background": BACKGROUNDS[FINAL_BACKGROUND]}
    persisted = {key: settings.get(key) for key in expected}
    assert_equal(persisted, expected, "Persisted appearance preferences")
    report["persisted"] = persisted


def verify_restored_background(smoke, isolated, report):
    browser = smoke.browser
    (frame,) = smoke.wait("the relaunched Astra frame", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    title = TitleBar(smoke, frame)
    result = report["restored_background"] = {"choice": FINAL_BACKGROUND}
    capture_background(smoke, title, report["windows_appearance"], "restored", BACKGROUNDS[FINAL_BACKGROUND], result)
    pane = browser.settings(isolated)
    theme = browser.selected_theme(browser.theme_controls(pane, report["windows_appearance"]["contrast"]))
    accent = browser.edit_text(browser.control(pane, ACCENT_CONTROL)).rstrip("\u2026")
    assert_equal(theme, "Follow system", "Browser theme after relaunch")
    assert_equal(accent, ACCENT_HEX, "Browser accent after relaunch")
    report["restored_appearance"] = {"theme": theme, "accent": accent}
    assert_equal(browser.mode(browser.background_control(pane, isolated)), FINAL_BACKGROUND,
                 "New tab background after relaunch")
    browser.close_settings(pane)
    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra relaunch clean exit")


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
            "The Appearance controls switch themes and background choices live, and the chosen "
            "background is checked in SQLite, the reopened control, and the painted new tab after restart. "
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
            restart_out = args.out / "restart"
            restart_out.mkdir()
            browser = AppearanceBrowser(args.exe, profile, restart_out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                verify_restored_background(smoke, isolated, report)
            finally:
                browser.cleanup()
        if args.require_high_contrast:
            assert_equal(
                windows_appearance(isolated.user), windows, "Windows contrast palette at the end of the check",
            )
        report["status"] = "passed"
        print("PASS  Native appearance, background repaint and relaunch, address typography, "
              "title bar pixels, compact layout, and in-progress resize")
    except (OSError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - began, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
