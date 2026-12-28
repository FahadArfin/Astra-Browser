"""Drive the native Site information flyout in live feature checks."""

import ctypes

from features import GW_OWNER
from smoke import SmokeFailure, WM_GETTEXT


SITE_INFORMATION = "Site information"
MORE_SITE_INFORMATION = "More site information"
COOKIES_AND_SITE_DATA = "Cookies and site data"
BM_CLICK = 0x00F5


def site_panel(run, title=SITE_INFORMATION):
    return run.dialog(title)


def named_controls(run, panel, kind):
    if run.class_name(panel) != "#32770" or run.get_window(panel, GW_OWNER) != run.frame:
        raise SmokeFailure("The Site information flyout is not owned by the fixture frame")
    control = None
    while control := run.child(panel, kind, control):
        if run.native.visible(control):
            text = ctypes.create_unicode_buffer(1024)
            run.browser.send(control, WM_GETTEXT, len(text), text)
            yield control, text.value


def site_buttons(run, panel):
    return [name for _, name in named_controls(run, panel, "Button")]


def site_button(run, panel, label):
    controls = list(named_controls(run, panel, "Button"))
    matches = [control for control, name in controls if name == label]
    if len(matches) != 1:
        raise SmokeFailure(f"Expected one visible {label!r} button, got {[name for _, name in controls]!r}")
    return matches[0]


def click_site_action(run, panel, label):
    run.browser.post(site_button(run, panel, label), BM_CLICK)


def open_site_subpanel(run, panel, label, title):
    click_site_action(run, panel, label)
    return site_panel(run, title)


def open_blocked_certificate_action(run, title):
    panel = site_panel(run)
    if title not in site_buttons(run, panel):
        panel = open_site_subpanel(run, panel, "More", MORE_SITE_INFORMATION)
    click_site_action(run, panel, title)
