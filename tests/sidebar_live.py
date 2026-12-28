"""Check favorite access and sidebar persistence on an isolated Windows desktop."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from hosted_gestures import loopback_webview, verify_candidate
from isolated_checks import check_desktop
from msaa_live import Pointer, STATE_PRESSED, require
from smoke import Browser, SmokeFailure
from tabflows import TabFlows, loopback_tabs
from tabs_live import (
    LB_GETCOUNT, LB_GETTEXT, LB_GETTEXTLEN, LB_SETCURSEL, WM_COMMAND, TabsLive,
)


FAVORITE = "Loopback favorite"
SESSION = "sidebar"
TOGGLE = "Keep tab sidebar collapsed"


class SidebarLive(TabsLive):
    # Both pages use the scripted fixture's readiness and document revisions.
    active = TabFlows.active

    def choose_row(self, title, expected):
        dialog = self.dialog(title)
        results = self.native.find_child(dialog, None, "ListBox", None)
        require(results, f"{title!r} has no list of choices")
        count = self.browser.send(results, LB_GETCOUNT, 0, ctypes.c_int())
        require(0 < count < 64, f"Unexpected number of choices in {title!r}: {count}")
        rows = []
        for index in range(count):
            length = self.browser.send(results, LB_GETTEXTLEN, index, ctypes.c_int())
            require(0 < length < 1024, f"Unexpected choice length in {title!r}: {length}")
            buffer = ctypes.create_unicode_buffer(length + 1)
            require(
                self.browser.send(results, LB_GETTEXT, index, buffer) == length,
                f"Could not read a choice in {title!r}",
            )
            rows.append(buffer.value)
        require(rows.count(expected) == 1, f"Expected {expected!r} in {title!r}, found {rows}")
        selected = rows.index(expected)
        require(
            self.browser.send(results, LB_SETCURSEL, selected, ctypes.c_int()) == selected,
            f"Could not select {expected!r} in {title!r}",
        )
        self.browser.post(dialog, WM_COMMAND, 1)  # IDOK

    def save_favorite(self):
        self.invoke("Bookmark this page")
        self.submit("New bookmark", FAVORITE)
        self.choose_row("Save bookmark to", "Bookmarks")
        self.wait(
            "the bookmark folder picker to close",
            lambda: not self.window("#32770", title="Save bookmark to"),
        )

    def sidebar_size(self, *, collapsed):
        for name, (_, state) in self.layout().items():
            if name.startswith(TOGGLE) and bool(state & STATE_PRESSED) == collapsed:
                return self.tab_rect(2)[2:]
        return None

    def configure_sidebar(self):
        self.invoke("Vertical tabs")
        expanded = self.wait(
            "the expanded vertical sidebar", lambda: self.sidebar_size(collapsed=False)
        )
        self.menu("v", "c")  # &View, &Compact mode

        def compact_size():
            size = self.sidebar_size(collapsed=False)
            return size if size and size[0] < expanded[0] and size[1] < expanded[1] else None

        compact = self.wait("a narrower sidebar with shorter tabs", compact_size)
        self.invoke(TOGGLE)
        collapsed = self.wait(
            "the collapsed compact sidebar", lambda: self.sidebar_size(collapsed=True)
        )
        require(
            collapsed[0] < compact[0] // 2 and collapsed[1] == compact[1],
            f"The compact sidebar did not collapse as expected: {compact} to {collapsed}",
        )
        return expanded, compact, collapsed

    def run(self):
        with self.session(SESSION, (1,)):
            favorite_before = self.server.observed(1)
            self.save_favorite()
            self.browser.navigate(self.frame, self.server.url(2))
            before_restart = self.active(2)
            expanded, compact, collapsed = self.configure_sidebar()

        require(self.browser.process.returncode == 0, "Astra did not close cleanly before restart")
        self.browser = Browser(
            self.native, self.args.exe, self.profile, self.args.out / SESSION, restore=True
        )
        try:
            self.frame = self.wait("the restarted Astra frame", self.first_frame)
            self.active(2, after=before_restart)
            restored = self.wait(
                "the restored collapsed sidebar", lambda: self.sidebar_size(collapsed=True)
            )
            require(restored == collapsed, f"Restarted tab size changed: {collapsed} to {restored}")
            self.invoke(TOGGLE)
            self.wait(
                "the restored compact expanded geometry",
                lambda: self.sidebar_size(collapsed=False) == compact,
            )
            self.passed("Configurable sidebar", {
                "expanded_tab_px": expanded,
                "compact_tab_px": compact,
                "restored_collapsed_tab_px": restored,
            })

            self.invoke("Bookmarks")
            self.choose_row("Bookmarks", f"{FAVORITE}  ·  {self.server.url(1)}")
            self.choose_row(f"{FAVORITE}  ·  {self.server.url(1)}", "Open in new tab")
            opened = self.active(1, after=favorite_before)
            self.wait_order((2, 1))
            self.passed("Quick access to favorite websites", {
                "bookmark": FAVORITE,
                "url": self.server.url(1),
                "document_revision": opened.document,
            })
        finally:
            self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--hosted-display", action="store_true")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or ctypes.sizeof(Pointer) != 8 or not args.exe.is_file():
        parser.error("Provide an Astra executable and run with 64-bit Python on Windows")
    args.timeout = 5
    args.out.mkdir(parents=True, exist_ok=False)
    with args.exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest()}
    if args.hosted_display:
        verify_candidate(args.exe, report["sha256"])
        report["desktop"] = "hosted_input"
    else:
        check_desktop()
    with (
        tempfile.TemporaryDirectory(prefix="astra-sidebar-live-", ignore_cleanup_errors=True) as root,
        loopback_tabs() as server,
        loopback_webview(server, args.hosted_display),
    ):
        suite = SidebarLive(args, Path(root).resolve(), server)
        report.update(status="failed", checks=suite.checks)
        try:
            suite.run()
            report["status"] = "passed"
        except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
            report["failure"] = str(error)
            print(f"FAIL  {error}", file=sys.stderr, flush=True)
        finally:
            if args.hosted_display:
                with server.lock:
                    report["fixture"] = {"requests": sum(server.documents.values()), "ready": len(server.ready)}
            (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
