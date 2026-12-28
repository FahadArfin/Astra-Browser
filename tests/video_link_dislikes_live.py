"""Check Astra's native YouTube dislike link action without granting consent."""

import ctypes
import sys
from unittest.mock import patch

from video_link_live import (
    BM_CLICK, CLEAN, CLEAN_COPY, DISLIKES_MENU, EDIT_ID, GW_OWNER, IDCANCEL, LinkCheck,
    MENU_ITEM, PAGES, STANDARD_COPY, SmokeFailure, WM_GETTEXT, main,
)


PROMPT = "Return YouTube Dislike"
VIDEO_ID = "8aGhZQkoFbQ"
IDOK = 1


def consent_text(video_id):
    return (
        f"Send the YouTube video ID {video_id} to Return YouTube Dislike (returnyoutubedislikeapi.com) "
        "to look up its estimated dislike count? The service receives the video ID and your network "
        "IP address. This lookup is read-only. The result will appear in this window after the lookup."
    )


class DislikeLinkCheck(LinkCheck):
    def choose(self, frame, path, *, invoke=None):
        menu = super().choose(frame, path, invoke=invoke)
        names = menu["names"]
        expected = path == "/video"
        if names.count(DISLIKES_MENU) != int(expected):
            raise SmokeFailure(f"Unexpected YouTube dislike action for {path}: {names!r}")
        if expected:
            after_copy = next(index + 1 for index, name in enumerate(names) if name in STANDARD_COPY)
            if names[after_copy:after_copy + 3] != [CLEAN_COPY, MENU_ITEM, DISLIKES_MENU]:
                raise SmokeFailure(f"YouTube dislike action was outside the other link actions: {names!r}")
            if DISLIKES_MENU not in menu["actionable"]:
                raise SmokeFailure("The YouTube dislike link action did not support Invoke")
        return menu

    def dislike_dialog(self, frame):
        return next((hwnd for hwnd, name in self.windows({self.browser.process.pid}).items()
                     if name == "#32770" and self.owner(hwnd, GW_OWNER) == frame
                     and self.caption(hwnd) == PROMPT), None)

    def dialog_text(self, dialog):
        edit = self.control(dialog, EDIT_ID)
        self.browser.require_owned(edit)
        if not self.native.visible(edit):
            raise SmokeFailure("The Return YouTube Dislike dialog text was hidden")
        text = ctypes.create_unicode_buffer(2048)
        self.browser.send(edit, WM_GETTEXT, len(text), text)
        return text.value

    def consent(self, frame, video_id, *, approve=False):
        dialog = self.wait("the owner-modal Return YouTube Dislike consent prompt",
                           lambda: self.dislike_dialog(frame))
        self.isolated.window_thread(self.browser, dialog)
        decline = self.control(dialog, IDCANCEL)
        self.browser.require_owned(decline)
        if self.caption(decline) != "No":
            raise SmokeFailure("The Return YouTube Dislike prompt did not expose the No button")

        button = decline
        try:
            text = self.dialog_text(dialog)
            if " ".join(text.split()) != consent_text(video_id):
                raise SmokeFailure(f"Unexpected Return YouTube Dislike consent text: {text!r}")
            if approve:
                confirm = self.control(dialog, IDOK)
                self.browser.require_owned(confirm)
                if self.caption(confirm) != "Yes":
                    raise SmokeFailure("The Return YouTube Dislike prompt did not expose the Yes button")
                button = confirm
        finally:
            self.browser.post(button, BM_CLICK)
            self.wait("the Return YouTube Dislike consent prompt to close", lambda: not self.browser.owns(dialog))

    def run(self, report, clipboard):
        if clipboard:
            raise SmokeFailure("The dislike link check requires the standard isolated desktop mode")

        frame = self.wait("the isolated Astra frame", lambda: next(iter(self.browser.frames()), None))
        self.isolated.window_thread(self.browser, frame)
        self.wait("one native tab in the isolated frame", lambda: self.tab_count(frame) == 1)

        fixture_pages = {
            "/malformed-video": (
                "Astra fixture malformed YouTube link",
                f"{CLEAN}&v=dQw4w9WgXcQ",
            ),
            "/signed": ("Astra fixture signed YouTube link", f"{CLEAN}&signature=fixture"),
        }
        with patch.dict(PAGES, fixture_pages):
            report["ineligible_link_menus"] = {}
            for path in ("/ordinary", "/malformed-video", "/signed"):
                source = self.load(frame, path)
                report["ineligible_link_menus"][path] = self.choose(frame, path)
                self.assert_source(frame, source)

            source = self.load(frame, "/video")
            report["video_link_menu"] = self.choose(frame, "/video", invoke=DISLIKES_MENU)
            self.consent(frame, VIDEO_ID)
            report["consent"] = {"video_id": VIDEO_ID, "declined": True}
            self.assert_source(frame, source)

        if self.fixture.beacons("video_connects"):
            raise SmokeFailure("The link check attempted to open the YouTube video")
        report["source_tab_preserved"] = True

    def assert_source(self, frame, source):
        if self.browser.frames() != [frame] or self.tab_count(frame) != 1 or self.browser.state(frame) != source:
            raise SmokeFailure("The dislike link menu changed the original browser view")


if __name__ == "__main__":
    if any(arg in {"--reddit", "--clipboard", "--clipboard-worker"} for arg in sys.argv[1:]):
        sys.exit("Supply the candidate with --exe and a report directory with --out")
    sys.exit(main(check_class=DislikeLinkCheck))
