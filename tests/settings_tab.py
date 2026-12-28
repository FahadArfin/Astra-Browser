"""Win32 test drivers for Astra's native Settings tab."""

import ctypes
from ctypes import wintypes

from smoke import SmokeFailure, VK_CONTROL, WM_GETTEXT, bind, win_error


SETTINGS_URL = "astra://settings"
SETTINGS_TITLE = "Astra Browser Settings"
SETTINGS_CATEGORIES = ("Appearance", "Startup", "Performance", "Privacy", "Shortcuts", "Filters")
SETTINGS_CATEGORY_IDS = {
    "Profiles": 710,
    "Passwords": 711,
    "Privacy": 703,
    "Appearance": 700,
    "Startup": 701,
    "Downloads": 712,
    "Accessibility": 713,
    "Performance": 702,
    "Shortcuts": 704,
    "Filters": 705,
    "Extensions": 714,
    "About": 715,
}
SETTINGS_CATEGORY_CAPTIONS = {
    "Passwords": "Passwords and sign-in",
    "Privacy": "Privacy and security",
    "Startup": "Start, home and search",
    "Performance": "System and performance",
    "Shortcuts": "Keyboard shortcuts",
    "Filters": "Content filters",
    "About": "About Astra",
}
SETTINGS_CATEGORY_PICKER = 716
SAVE_CHANGES = 600
RESET_EDITS = 601
SETTINGS_STATUS = 602
SETTINGS_SEARCH = 706
SEARCH_RESULTS = 707
BM_GETCHECK = 0x00F0
BM_CLICK = 0x00F5
WM_COMMAND = 0x0111
CBN_SELCHANGE = 1
CB_GETCURSEL = 0x0147
CB_GETLBTEXT = 0x0148
CB_SELECTSTRING = 0x014D
CB_ERR = ctypes.c_size_t(-1).value
EM_SETSEL = 0x00B1
EM_REPLACESEL = 0x00C2


def find_settings_tab(browser, frame):
    if not browser.owns(frame):
        return None
    pane = None
    while pane := browser.native.find_child(frame, pane, "#32770", SETTINGS_TITLE):
        if browser.owns(pane) and browser.native.visible(pane):
            return pane
    return None


def wait_for_settings_tab(browser, wait, frame):
    pane = wait("the native Settings tab", lambda: find_settings_tab(browser, frame))
    check_enabled = bind(ctypes.WinDLL("user32.dll"), "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)
    if not check_enabled(frame):
        raise SmokeFailure("The Settings tab disabled the Astra frame")
    return pane


def get_settings_control(browser, pane, control_id, *, visible=True):
    if not browser.owns(pane):
        return None
    get_item = bind(ctypes.WinDLL("user32.dll"), "GetDlgItem", wintypes.HWND, wintypes.HWND, ctypes.c_int)
    control = get_item(pane, control_id)
    if control and browser.owns(control) and (not visible or browser.native.visible(control)):
        return control
    return None


def _scalar(browser, window, message, value=0, extra=0):
    browser.require_owned(window)
    result = ctypes.c_size_t()
    if not browser.native.send_timeout(window, message, value, extra, 0x23, 750, ctypes.byref(result)):
        raise win_error("SendMessageTimeoutW")
    return ctypes.c_ssize_t(result.value).value


def control_checked(browser, button):
    return bool(button and _scalar(browser, button, BM_GETCHECK) == 1)


def settings_category_is_current(browser, pane, category):
    if not browser.owns(pane) or not browser.native.visible(pane):
        return False
    button = get_settings_control(browser, pane, SETTINGS_CATEGORY_IDS[category], visible=False)
    if not control_checked(browser, button):
        return False
    picker = get_settings_control(browser, pane, SETTINGS_CATEGORY_PICKER)
    if not picker:
        return True
    index = _scalar(browser, picker, CB_GETCURSEL)
    if index < 0:
        return False
    label = ctypes.create_unicode_buffer(128)
    browser.send(picker, CB_GETLBTEXT, index, label)
    return label.value == SETTINGS_CATEGORY_CAPTIONS.get(category, category)


def select_settings_category(browser, pane, category, wait):
    control_id = SETTINGS_CATEGORY_IDS[category]
    control = wait(f"the {category} Settings navigation", lambda: (
        get_settings_control(browser, pane, control_id)
        or get_settings_control(browser, pane, SETTINGS_CATEGORY_PICKER)
    ))
    expected = SETTINGS_CATEGORY_CAPTIONS.get(category, category)
    if control == get_settings_control(browser, pane, SETTINGS_CATEGORY_PICKER):
        value = ctypes.create_unicode_buffer(expected)
        if browser.send(control, CB_SELECTSTRING, CB_ERR, value) == CB_ERR:
            raise SmokeFailure(f"Missing {category} in the Settings category picker")
        notify_combo_changed(browser, pane, control, SETTINGS_CATEGORY_PICKER)
    else:
        value = ctypes.create_unicode_buffer(128)
        browser.send(control, WM_GETTEXT, len(value), value)
        if value.value != expected:
            raise SmokeFailure(f"Settings button is labeled {value.value!r}, expected {expected!r}")
        # The selected category may already be active. Do not let a queued click clear the next search.
        _scalar(browser, control, BM_CLICK)
    wait(f"{category} Settings selected", lambda: settings_category_is_current(browser, pane, category))


def notify_combo_changed(browser, pane, control, control_id):
    _scalar(browser, pane, WM_COMMAND, (CBN_SELCHANGE << 16) | control_id, control)


def replace_settings_text(browser, control, value):
    # Replace the selection to deliver EN_CHANGE for multiline and single-line edits.
    _scalar(browser, control, EM_SETSEL, 0, -1)
    browser.send(control, EM_REPLACESEL, 1, ctypes.create_unicode_buffer(value))


def settings_status(browser, pane):
    status = get_settings_control(browser, pane, SETTINGS_STATUS, visible=False)
    if not status:
        return ""
    value = ctypes.create_unicode_buffer(512)
    browser.send(status, WM_GETTEXT, len(value), value)
    return value.value


def commit_settings(browser, wait, pane):
    button = wait("the Save changes button", lambda: get_settings_control(browser, pane, SAVE_CHANGES))
    wait("an unsaved Settings edit", lambda: settings_status(browser, pane) == "Unsaved changes")
    browser.post(button, BM_CLICK)
    wait("Settings changes to save", lambda: settings_status(browser, pane) == "Changes saved")


def discard_settings(browser, wait, pane):
    button = wait("the Reset edits button", lambda: get_settings_control(browser, pane, RESET_EDITS))
    wait("an unsaved Settings edit", lambda: settings_status(browser, pane) == "Unsaved changes")
    browser.post(button, BM_CLICK)
    wait("Settings edits to reset", lambda: settings_status(browser, pane) == "Edits reset")


def close_settings_tab(browser, wait, frame, pane):
    if find_settings_tab(browser, frame) != pane:
        raise SmokeFailure("The Settings tab must be selected before it can be closed")
    browser.key(frame, ord("W"), VK_CONTROL)
    wait("the Settings tab to close", lambda: not browser.owns(pane) and browser.owns(frame))
