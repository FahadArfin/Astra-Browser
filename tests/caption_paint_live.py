"""Check the live Astra tab strip across startup, restore and native popup transitions."""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import sys
import time
from types import SimpleNamespace

from chrome_icon_probe import measure_icon
from isolated_desktop import run_on_desktop
from keyboard_nav import GuiThreadInfo, VK_ESCAPE
from msaa_live import ROLE_MENU_BUTTON, ROLE_PAGE_TAB, ROLE_PUSH_BUTTON, STATE_SELECTED, client_for
from site_efficiency import OwnedBrowser, runner
from smoke import BitmapHeader, Capture, WM_CLOSE, bind, loopback_fixture, win_error


WM_SYSCOMMAND, SC_MINIMIZE, SC_RESTORE = 0x0112, 0xF020, 0xF120
WM_CHAR = 0x0102
TDM_CLICK_BUTTON, IDCLOSE = 0x0466, 8
GW_HWNDNEXT, GW_OWNER = 2, 4
SRCCOPY = 0x00CC0020
TIMEOUT = 12
ABOUT_TITLE = "About Astra and updates"
FIXTURE_TITLE = "Astra Fixture One — Astra"


def require_hosted_interface(exe, digest):
    from hosted_display import hosted
    from web_motion_live import require_input_desktop

    root = Path(__file__).resolve().parents[1]
    version = sys.getwindowsversion()
    if (not hosted(os.environ, scope="interface") or version.platform_version[2] != 20348
            or version.product_type != 3 or root != Path(os.environ["GITHUB_WORKSPACE"]).resolve()
            or exe != root / "candidate" / "astra.exe" or digest != os.environ["ASTRA_BUILD_SHA256"]):
        raise RuntimeError("Hosted interface checks require the exact candidate in the Windows desktop workflow")
    require_input_desktop()


def fixture_environment(env, server):
    return {**env, "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS": (
        "--disable-background-networking "
        f"--proxy-server=http://127.0.0.1:{server.server_port} --proxy-bypass-list=127.0.0.1"
    )}


def wait_for_fixture(browser, frame, server, description, *, require_ready=False):
    job = browser.job

    def loaded():
        return (job.owned_title(frame) == FIXTURE_TITLE
                and browser.state(frame) == (FIXTURE_TITLE, server.url("one"))
                and (not require_ready or server.beacons("one")))

    if not runner.wait_for(loaded, TIMEOUT, 0.04):
        with server.lock:
            requests, callbacks = server.documents["one"], server.ready["one"]
        raise RuntimeError(f"Timed out waiting for {description} "
                           f"(fixture requests: {requests}, ready callbacks: {callbacks}, "
                           f"frame title: {job.owned_title(frame)!r})")


class WindowPixels:
    def __init__(self, browser, visible):
        self.browser = browser
        self.visible = visible
        self.api = browser.job.api
        user = ctypes.WinDLL("user32", use_last_error=True)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        self.get_dc = bind(user, "GetDC", w.HDC, w.HWND)
        self.client = bind(user, "GetClientRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT))
        self.screen = bind(user, "ClientToScreen", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.activate = bind(user, "SetForegroundWindow", w.BOOL, w.HWND)
        self.top = bind(user, "GetTopWindow", w.HWND, w.HWND)
        self.at_point = bind(user, "WindowFromPoint", w.HWND, w.POINT)
        self.flush_dwm = bind(ctypes.WinDLL("dwmapi"), "DwmFlush", ctypes.c_long)
        self.release_dc = bind(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.dpi = bind(user, "GetDpiForWindow", w.UINT, w.HWND)
        self.blit = bind(gdi, "BitBlt", w.BOOL, w.HDC, ctypes.c_int, ctypes.c_int,
                         ctypes.c_int, ctypes.c_int, w.HDC, ctypes.c_int, ctypes.c_int, w.DWORD)

    def client_bounds(self, frame):
        origin, rect = w.POINT(), w.RECT()
        self.browser.require_owned(frame)
        if not self.client(frame, ctypes.byref(rect)) or not self.screen(frame, ctypes.byref(origin)):
            raise win_error("Read frame client bounds")
        return origin.x, origin.y, rect.right, rect.bottom

    def ensure_visible(self, frame, origin, width, height, foreground):
        # A desktop read is restricted to the center of the owned tab row.
        # Never include outside borders, DWM corners or the user's applications.
        if not self.visible:
            return
        if self.foreground() not in foreground:
            raise RuntimeError("Foreground left the expected owned Astra windows")
        x, y = origin
        hwnd = self.top(None)
        # Reject even a small overlapping window between the hit-test samples.
        for _ in range(256):
            if not hwnd or hwnd == frame:
                break
            if self.api.visible(hwnd) and not self.api.minimized(hwnd):
                bounds = self.api.bounds(hwnd)
                if not bounds:
                    raise RuntimeError("A visible window's bounds could not be verified")
                left, top, window_width, window_height = bounds
                if (max(left, x) < min(left + window_width, x + width)
                        and max(top, y) < min(top + window_height, y + height)):
                    raise RuntimeError("Another window overlaps the caption capture region")
            hwnd = self.api.get_window(hwnd, GW_HWNDNEXT)
        if hwnd != frame:
            raise RuntimeError("Could not verify the frame's place in the visible window order")
        for dx in (*range(0, width, 24), width - 1):
            for dy in (0, height // 2, height - 1):
                if self.at_point(w.POINT(x + dx, y + dy)) != frame:
                    raise RuntimeError("The disposable tab row is not fully visible")

    def capture(self, frame, width, height, origin, foreground):
        self.browser.require_owned(frame)
        if not 0 < width <= 4096 or not 0 < height <= 240:
            raise RuntimeError("The live caption crop is outside the expected size")
        client_x, client_y, client_width, client_height = self.client_bounds(frame)
        local_x, local_y = origin[0] - client_x, origin[1] - client_y
        if not (0 <= local_x <= client_width - width and 0 <= local_y <= client_height - height):
            raise RuntimeError("The live caption crop escaped the owned frame client")
        dc_owner = None if self.visible else frame
        if self.visible and self.flush_dwm() < 0:
            raise RuntimeError("DWM did not synchronize the display")
        self.ensure_visible(frame, origin, width, height, foreground)
        source = self.get_dc(dc_owner)
        if not source:
            raise win_error("GetDC")
        native = self.browser.native
        dc = bitmap = previous = None
        try:
            dc = native.create_dc(source)
            if not dc:
                raise win_error("CreateCompatibleDC")
            pixels = ctypes.c_void_p()
            header = BitmapHeader(ctypes.sizeof(BitmapHeader), width, -height, 1, 32)
            bitmap = native.create_dib(dc, ctypes.byref(header), 0, ctypes.byref(pixels), None, 0)
            if not bitmap or not pixels:
                raise win_error("CreateDIBSection")
            previous = native.select_object(dc, bitmap)
            if not previous or previous == ctypes.c_void_p(-1).value:
                previous = None
                raise win_error("SelectObject")
            x, y = origin if self.visible else (local_x, local_y)
            if not self.blit(dc, 0, 0, width, height, source, x, y, SRCCOPY) or not native.flush():
                raise win_error("Read live window pixels")
            self.ensure_visible(frame, origin, width, height, foreground)
            return Capture(width, height, ctypes.string_at(pixels, width * height * 4))
        finally:
            if previous:
                native.select_object(dc, previous)
            if bitmap:
                native.delete_object(bitmap)
            if dc:
                native.delete_dc(dc)
            self.release_dc(dc_owner, source)


def tab_regions(browser, frame, origin):
    def in_capture(location):
        x, y, width, height = location
        left, top = x - origin[0], y - origin[1]
        return left, top, left + width, top + height

    with client_for(SimpleNamespace(browser=browser), frame) as client:
        children = client.children()
        selected = [child for child in children if client.integer(13, "accRole", child) == ROLE_PAGE_TAB
                    and client.integer(14, "accState", child) & STATE_SELECTED]
        if len(selected) != 1:
            raise RuntimeError("The Astra caption did not expose one selected tab")
        tab = in_capture(client.location(selected[0]))
        close = [in_capture(client.location(child)) for child in children
                 if client.integer(13, "accRole", child) == ROLE_PUSH_BUTTON
                 and client.name(child).startswith("Close ")]
        close = [rect for rect in close if tab[0] <= rect[0] and rect[2] <= tab[2]
                 and tab[1] <= rect[1] and rect[3] <= tab[3]]
        if len(close) != 1:
            raise RuntimeError("The selected tab did not expose one close control")
        return tab, close[0]


def analyze(image, tab, close, px):
    left, top, right, bottom = tab
    if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
        raise RuntimeError("The selected tab bounds are outside the caption capture")
    colors = Counter()
    blue_rows = 0
    minimum_run = px(36)
    for y in range(top + px(3), bottom - px(4)):
        run = longest_run = 0
        for x in range(left + px(4), right - px(4)):
            offset = 4 * (y * image.width + x)
            b, g, r = image.pixels[offset:offset + 3]
            colors[r, g, b] += 1
            # The classic active-caption fill or gradient covers a broad
            # strip. Astra's blue accent is confined to small marks here.
            active = b - r >= 48 and b - g >= 20
            # The inactive Windows caption is a much paler blue gradient.
            # Standard light-mode tab fill and the tray stay below this delta.
            inactive = 165 <= r <= 224 and b - r >= 23 and b - g >= 10 and g > r
            run = run + 1 if active or inactive else 0
            longest_run = max(longest_run, run)
        blue_rows += longest_run >= minimum_run
    x0, y0, x1, y1 = close
    x, y = (x0 + x1) // 2, (y0 + y1) // 2
    radius = min(px(12), (x1 - x0 - 2) // 2, (y1 - y0 - 2) // 2)
    icon = measure_icon(image, (x - radius, y - radius, x + radius, y + radius), "cross", px)
    overlay = blue_rows >= px(3)
    return {
        "classic_blue_overlay": overlay,
        "blue_rows": blue_rows,
        "tab_colors": colors.most_common(6),
        "close_glyph": icon["status"],
    }


def observe(browser, pixels, frame, out, name, *, guard=None, foreground=None):
    foreground = (frame,) if foreground is None else foreground
    if pixels.visible:
        wait_for("the expected disposable foreground window", lambda: pixels.foreground() in foreground)
        if guard is None:
            # Preserve the original startup, title-change and restore timing.
            time.sleep(0.30)
    bounds = pixels.client_bounds(frame)
    dpi = pixels.dpi(frame)
    if not dpi:
        raise win_error("GetDpiForWindow")

    def px(dip):
        return (dip * dpi + 48) // 96

    x, y, width, _ = bounds
    side_inset = px(12) if pixels.visible else 0
    top_inset = px(2) if pixels.visible else 0
    origin = x + side_inset, y + top_inset
    tab, close = tab_regions(browser, frame, origin)
    width -= 2 * side_inset
    if guard is not None:
        # During a popup transition only the selected tab is relevant. Exclude
        # nearby transparent caption areas and other chrome from these samples.
        left, top, right, bottom = tab
        origin = origin[0] + left, origin[1] + top
        width, height = right - left, bottom - top
        tab = (0, 0, width, height)
        close = (close[0] - left, close[1] - top, close[2] - left, close[3] - top)
    samples = []
    for index in range(5):
        if bounds != pixels.client_bounds(frame) or (guard is not None and not guard()):
            raise RuntimeError(f"Astra left the expected window state during {name}")
        image = pixels.capture(frame, width, tab[3], origin, foreground)
        if guard is not None and not guard():
            raise RuntimeError(f"Astra left the expected window state during {name}")
        samples.append(analyze(image, tab, close, px))
        if index == 0 or samples[-1]["classic_blue_overlay"]:
            image.save(out / f"{name}-{index}.png")
        time.sleep(0.06)
    overlay = any(sample["classic_blue_overlay"] for sample in samples)
    painted = any(sample["close_glyph"] == "passed" for sample in samples)
    return {"dpi": dpi, "tab": tab, "samples": samples,
            "status": "overlay" if overlay else "passed" if painted else "unverified_pixels"}


def wait_for(description, check):
    result = runner.wait_for(check, TIMEOUT, 0.02)
    if not result:
        raise RuntimeError(f"Timed out waiting for {description}")
    return result


class PopupTransitions:
    def __init__(self, browser, frame):
        self.browser, self.frame = browser, frame
        self.api = browser.job.api
        self.thread = self.api.window_pid(frame, None)
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.gui = bind(user, "GetGUIThreadInfo", w.BOOL, w.DWORD, ctypes.POINTER(GuiThreadInfo))
        self.enabled = bind(user, "IsWindowEnabled", w.BOOL, w.HWND)

    def popup(self, window_class, title="Bookmarks"):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if window_class == "#32768" and (
            not self.gui(self.thread, ctypes.byref(info)) or info.menu_owner != self.frame
        ):
            return None
        found = []

        @self.api.callback
        def visit(hwnd, _):
            if (self.api.visible(hwnd) and self.api.window_pid(hwnd, None) == self.thread
                    and self.api.class_name(hwnd) == window_class):
                found.append(hwnd)
            return True

        if not self.api.enum_windows(visit, 0):
            raise win_error("Enumerate Astra's UI thread windows")
        for hwnd in found:
            if not self.browser.owns(hwnd):
                continue
            if window_class == "#32768" or (
                self.api.get_window(hwnd, GW_OWNER) == self.frame
                and (title is None or self.api.title(hwnd) == title)
            ):
                return hwnd
        return None

    def menu(self):
        with client_for(SimpleNamespace(browser=self.browser), self.frame) as client:
            menu = client.find(client.children(), "Astra menu", ROLE_MENU_BUTTON, prefix=True)
            client.invoke(menu)
        return wait_for("Astra's frame-owned native menu", lambda: self.popup("#32768"))

    def active_window(self):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if self.gui(self.thread, ctypes.byref(info)):
            return info.active
        return None

    def returned(self):
        self.browser.require_owned(self.frame)
        return (self.enabled(self.frame) and self.active_window() in (None, self.frame)
                and not self.popup("#32768") and not self.popup("#32770", None))


def observe_popup_transitions(browser, pixels, frame, out, phases):
    popup = PopupTransitions(browser, frame)
    menu = popup.menu()
    phases["menu_open"] = observe(browser, pixels, frame, out, "menu-open",
                                  guard=lambda: popup.popup("#32768") == menu,
                                  foreground=(frame, menu))
    browser.stroke(menu, VK_ESCAPE, True)
    wait_for("the frame to return from its menu", popup.returned)
    phases["menu_return"] = observe(browser, pixels, frame, out, "menu-return", guard=popup.returned)

    browser.post(popup.menu(), WM_CHAR, ord("b"), 1)  # &Bookmarks
    bookmarks = wait_for("the frame-owned Bookmarks flyout", lambda: popup.popup("#32770"))
    # The private desktop may retain the frame as the thread's active window.
    active_bookmarks = (bookmarks,) if pixels.visible else (None, frame, bookmarks)

    def flyout_is_active():
        return (popup.enabled(frame) and popup.active_window() in active_bookmarks
                and popup.popup("#32770") == bookmarks)

    wait_for("Bookmarks to activate with its frame enabled", flyout_is_active)
    phases["bookmarks_open"] = observe(browser, pixels, frame, out, "bookmarks-open",
                                       guard=flyout_is_active, foreground=(bookmarks,))
    phases["bookmarks_open"]["owner_enabled"] = True
    phases["bookmarks_open"]["gui_thread_reports_active_flyout"] = popup.active_window() == bookmarks
    browser.post(bookmarks, WM_CLOSE)
    wait_for("the frame to return from Bookmarks", popup.returned)
    phases["bookmarks_return"] = observe(browser, pixels, frame, out, "bookmarks-return", guard=popup.returned)

    browser.post(popup.menu(), WM_CHAR, ord("a"), 1)  # &About Astra
    dialog = wait_for("the frame-owned About dialog", lambda: popup.popup("#32770", ABOUT_TITLE))

    def modal_is_active():
        return (not popup.enabled(frame) and popup.active_window() in (None, dialog)
                and popup.popup("#32770", ABOUT_TITLE) == dialog)

    wait_for("the modal to disable and deactivate its owner", modal_is_active)
    phases["dialog_active"] = observe(browser, pixels, frame, out, "dialog-active",
                                      guard=modal_is_active, foreground=(dialog,))
    phases["dialog_active"]["title"] = ABOUT_TITLE
    phases["dialog_active"]["owner_disabled"] = True
    phases["dialog_active"]["gui_thread_reports_active_dialog"] = popup.active_window() == dialog
    browser.post(dialog, TDM_CLICK_BUTTON, IDCLOSE)
    wait_for("the frame to return from its modal", popup.returned)
    phases["dialog_return"] = observe(browser, pixels, frame, out, "dialog-return", guard=popup.returned)
    phases["dialog_return"]["owner_enabled"] = True
    phases["dialog_return"]["gui_thread_reports_active_frame"] = popup.active_window() == frame


def run(exe, out, desktop, report):
    profile = runner.disposable_profile()
    try:
        candidate = runner.Browser("Astra", exe, report["sha256"][:16])
        runner.verify_profile_policy(candidate)
        with loopback_fixture() as server:
            argv, env = runner.browser_command(candidate, profile, (), "fresh")
            with runner.Job(runner.Windows(), argv, fixture_environment(env, server), desktop=desktop) as job:
                frame = wait_for("the owned Astra frame", lambda: job.main_window("Astra"))
                browser = OwnedBrowser(job, frame)
                pixels = WindowPixels(browser, desktop is None)
                if report["desktop"] == "hosted_input" and pixels.foreground() != frame:
                    browser.require_owned(frame)
                    pixels.activate(frame)
                phases = report["phases"] = {}
                phases["startup"] = observe(browser, pixels, frame, out, "startup")

                job.astra_navigate(frame, server.url("one"))
                wait_for_fixture(browser, frame, server, "the fixture title")
                phases["title_change"] = observe(browser, pixels, frame, out, "title-change")

                if not job.post_owned(frame, WM_SYSCOMMAND, SC_MINIMIZE):
                    raise RuntimeError("Could not minimize the owned frame")
                wait_for("the owned frame to minimize", lambda: job.api.minimized(frame))
                if not job.post_owned(frame, WM_SYSCOMMAND, SC_RESTORE):
                    raise RuntimeError("Could not restore the owned frame")
                wait_for("the owned frame to restore",
                         lambda: not job.api.minimized(frame) and job.main_window("Astra") == frame)
                phases["activation"] = observe(browser, pixels, frame, out, "activation")
                observe_popup_transitions(browser, pixels, frame, out, phases)
                report["graceful_exit"] = job.graceful_exit("Astra")
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--visible-display", action="store_true",
                       help="Read only the owned tab strip on an unattended Windows desktop")
    modes.add_argument("--hosted-display", action="store_true",
                       help="Use the input desktop of the verified GitHub Actions candidate VM")
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or exe.name.lower() != "astra.exe" or not exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    args.out.mkdir(parents=True, exist_ok=False)
    with exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
                  "capture": "GetDC/BitBlt", "desktop": "isolated_non_input", "status": "inconclusive"}
    try:
        if args.hosted_display:
            require_hosted_interface(exe, report["sha256"])
        if args.visible_display or args.hosted_display:
            report.update(capture="DwmFlush and guarded tab strip read",
                          desktop="hosted_input" if args.hosted_display else "visible")
            run(exe, args.out, None, report)
        else:
            run_on_desktop(lambda desktop: run(exe, args.out, desktop, report))
    except (OSError, RuntimeError) as error:
        report["error"] = str(error)
    statuses = {phase["status"] for phase in report.get("phases", {}).values()}
    if "overlay" in statuses:
        report["status"] = "failed_caption_overlay"
    elif (statuses == {"passed"} and "error" not in report
          and report.get("graceful_exit") and report.get("profile_removed")):
        report["status"] = "passed"
    result = args.out / "report.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(result, report["status"])
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
