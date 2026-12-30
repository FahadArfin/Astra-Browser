"""Check manual floating playback in an isolated, non-input Astra desktop."""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes
import hashlib
import http.server
import json
from pathlib import Path
import tempfile
import threading
import time

import smoke
from auto_float import AutoFloat, Fixture
from isolated_checks import check_desktop
from lifecycle import require
from msaa_live import click_main_menu
from wheel_live import IsolatedWheel


WM_CHAR = 0x0102
GWL_STYLE = -16
WS_THICKFRAME = 0x00040000
SWP_NOMOVE = 0x0002
SWP_NOZORDER = 0x0004
SWP_NOACTIVATE = 0x0010
SWP_ASYNCWINDOWPOS = 0x4000


class ManualFloat(AutoFloat):
    def __init__(self, args, profile, server, isolated):
        super().__init__(args, profile, server, isolated)
        user = isolated.user
        bind = smoke.bind
        self.foreground_window = bind(user, "GetForegroundWindow", wintypes.HWND)
        self.window_style = bind(
            user, "GetWindowLongW", wintypes.LONG, wintypes.HWND, ctypes.c_int
        )
        self.set_window_pos = bind(
            user, "SetWindowPos", wintypes.BOOL, wintypes.HWND, wintypes.HWND,
            ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.UINT,
        )

    def confirm_background(self, *windows):
        for window in windows:
            self.browser.require_owned(window)
            self.isolated.window_thread(self.browser, window)
        require(
            self.foreground_window() not in windows,
            "An Astra fixture window became foreground",
        )

    def popup(self, exclude=None):
        menus = []
        native = self.browser.native

        @native.enumerator
        def visit(window, _):
            if window != exclude and self.browser.owns(window) and native.visible(window):
                name = ctypes.create_unicode_buffer(32)
                if native.class_name(window, name, len(name)) and name.value == "#32768":
                    menus.append(window)
            return True

        native.enum_windows(visit, 0)
        return menus[0] if menus else None

    def float_from_menu(self):
        click_main_menu(self.browser, self.main)
        menu = self.wait("the owned Astra menu", self.popup)
        self.confirm_background(self.main, menu)
        self.browser.post(menu, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait("the owned Tools submenu", lambda: self.popup(menu))
        self.confirm_background(self.main, tools)
        self.browser.post(tools, WM_CHAR, ord("f"), 1)  # &Float tab above other windows

    def bounds(self, window):
        self.browser.require_owned(window)
        rect = wintypes.RECT()
        if not self.browser.native.window_rect(window, ctypes.byref(rect)):
            raise smoke.win_error("GetWindowRect")
        return rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top

    def resize(self, window):
        self.confirm_background(self.main, window)
        require(
            self.window_style(window, GWL_STYLE) & WS_THICKFRAME,
            "The floating window has no resizable frame",
        )
        left, top, width, height = self.bounds(window)
        target = left, top, width * 7 // 8, height * 7 // 8
        flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE
        if not self.set_window_pos(window, None, 0, 0, *target[2:], flags):
            raise smoke.win_error("SetWindowPos")
        self.wait("the floating window to resize", lambda: self.bounds(window) == target)
        return {"before": [left, top, width, height], "after": list(target)}

    def latest_frame(self):
        with self.server.lock:
            samples = [
                path.split("/")[-4:]
                for path in self.server.ready
                if path.startswith("/off/frame/")
            ]
        if not samples:
            return None
        require(len({sample[0] for sample in samples}) == 1, "The video document changed")
        document, frames, ready, quality = max(samples, key=lambda sample: int(sample[1]))
        return {
            "document": document,
            "presented_frames": int(frames),
            "ready_state": int(ready),
            "quality_total_frames": int(quality),
        }

    def playback(self, label):
        baseline = self.latest_frame() or {"presented_frames": 0, "quality_total_frames": 0}

        def advanced():
            sample = self.latest_frame()
            if sample and sample["ready_state"] >= 2 and all(
                sample[key] >= baseline[key] + 3
                for key in ("presented_frames", "quality_total_frames")
            ):
                return sample
            return None

        return self.wait(f"visible playing video frames {label}", advanced)

    def exercise(self, result):
        self.launch()
        browser, main = self.browser, self.main
        base = f"http://127.0.0.1:{self.server.server_port}/off/"
        alternate = "Alternate destination \u2014 Astra", base + "alternate"
        destination = "Destination \u2014 Astra", base + "other"
        playing = "Floating video \u2014 Astra", base + "video"
        browser.navigate(main, alternate[1])
        self.wait("the first tab", lambda: browser.state(main) == alternate)
        browser.key(main, ord("T"), smoke.VK_CONTROL)
        self.blank_tab(main)
        browser.navigate(main, destination[1])
        self.wait("the second tab", lambda: browser.state(main) == destination)
        browser.key(main, ord("T"), smoke.VK_CONTROL)
        self.blank_tab(main)
        browser.navigate(main, playing[1])
        self.wait("the playing tab", lambda: browser.state(main) == playing)
        result["before_float"] = self.playback("in the original window")

        self.confirm_background(main)
        require(browser.frames() == [main] and not self.topmost(main), "Unexpected initial window")
        self.float_from_menu()
        frames = self.wait("the detached Astra frame", lambda: self.window_count(2))
        (floating,) = (frame for frame in frames if frame != main)
        self.wait(
            "the topmost floating player and the original browser tab",
            lambda: browser.state(floating) == playing
            and self.topmost(floating)
            and browser.state(main) == destination
            and not self.topmost(main),
        )
        self.confirm_background(main, floating)
        result["floating_topmost"] = True
        result["while_floating"] = self.playback("in the floating window")
        browser.key(main, ord("1"), smoke.VK_CONTROL)
        self.wait("the alternate source tab to be selected", lambda: browser.state(main) == alternate)
        result["after_additional_switch"] = self.playback("with another source tab selected")
        require(
            set(browser.frames()) == {main, floating}
            and browser.state(floating) == playing
            and self.topmost(floating),
            "Switching source tabs changed the floating player",
        )
        browser.key(main, ord("2"), smoke.VK_CONTROL)
        self.wait("the second source tab to be selected", lambda: browser.state(main) == destination)

        result["resize_window_pixels"] = self.resize(floating)
        result["after_resize"] = self.playback("after resizing the floating window")
        require(
            browser.state(floating) == playing and self.topmost(floating),
            "Resizing changed the floating player or its topmost style",
        )
        self.confirm_background(main, floating)

        browser.post(floating, smoke.WM_CLOSE)
        self.wait(
            "the floating window to close with the source tab still selected",
            lambda: not browser.owns(floating)
            and browser.frames() == [main]
            and browser.state(main) == destination,
        )
        browser.key(main, ord("3"), smoke.VK_CONTROL)
        self.wait("the returned tab to be selected", lambda: browser.state(main) == playing)
        result["after_return"] = self.playback("after returning to the original window")
        self.confirm_background(main)
        require(not self.topmost(main), "Returning the player changed the original window's style")
        with self.server.lock:
            result["video_requests"] = self.server.ready["/off/video"]
        require(result["video_requests"] == 1, "The video page was requested again")
        result["non_input_desktop"] = True
        self.close()
        self.passed(
            "Tools menu float kept playing through source tab switches and resizing, then returned"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    # Refuse to send even window-targeted input outside the isolated runner.
    isolated = IsolatedWheel()
    check_desktop()
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 5
    start = time.monotonic()
    report = {
        "exe": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed",
        "evidence_scope": "manual_float_on_non_input_desktop",
    }
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-pip-", ignore_cleanup_errors=True) as temp,
            http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server,
        ):
            server.ready = Counter()
            server.lock = threading.Lock()
            test = ManualFloat(args, Path(temp) / "profile", server, isolated)
            worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            worker.start()
            try:
                test.exercise(report)
                report["status"] = "passed"
            finally:
                if test.browser:
                    test.browser.cleanup()
                server.shutdown()
                worker.join()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - start, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
