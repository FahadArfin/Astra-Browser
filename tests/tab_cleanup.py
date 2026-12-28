"""Exercise Astra's native Duplicate tab, Close tabs to the right and Close other tabs commands."""

import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from smoke import SmokeFailure
from tabflows import (
    TabFlows,
    VK_ESCAPE,
    WM_CHAR,
    WM_CONTEXTMENU,
    loopback_tabs,
    mouse_coordinates,
)


class TabCleanup(TabFlows):
    def choose(self, label, mnemonic, index, count):
        screen = self.to_screen(self.slot(index, count))
        self.browser.post(
            self.frame,
            WM_CONTEXTMENU,
            self.frame,
            mouse_coordinates((screen.x, screen.y)),
        )
        menu = self.wait(f"the owned tab context menu for {label}", self.popup)
        try:
            self.browser.post(menu, WM_CHAR, ord(mnemonic), 1)
            self.wait(
                f"the tab context menu to dismiss after {label}",
                lambda: not self.popup(),
            )
        finally:
            if self.browser.owns(menu) and self.native.visible(menu):
                self.browser.key(menu, VK_ESCAPE)

    def snapshot(self):
        database = self.profile / "profiles" / "Default" / "session.sqlite3"
        if not database.is_file():
            return None
        with closing(
            sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=0.25)
        ) as db:
            rows = db.execute(
                "SELECT kind, payload FROM session_rows "
                "WHERE owner = 0 AND kind IN (3, 4) ORDER BY kind, position"
            )
            windows, tabs = [], []
            for kind, payload in rows:
                row = json.loads(payload)
                if kind == 3:
                    windows.append(row)
                else:
                    tabs.append({"id": row["id"], "url": row["url"]})
        native = self.browser.state(self.frame)
        if len(windows) != 1 or native is None:
            return None
        title, address = native
        return {
            "tabs": tabs,
            "active_id": windows[0]["active"],
            "title": title,
            "address": address,
        }

    def expect(self, label, pages, selected):
        urls = [self.server.url(page) for page in pages]

        def matching():
            state = self.snapshot()
            if not state:
                return None
            tabs = state["tabs"]
            if [tab["url"] for tab in tabs] != urls:
                return None
            if (state["active_id"], state["address"]) != (
                tabs[selected]["id"],
                urls[selected],
            ):
                return None
            if not state["title"].startswith(f"Astra Tab Flow {pages[selected]:02d} r"):
                return None
            return state

        return self.wait(
            f"{label} to show tab order {pages} and active index {selected}",
            matching,
            diagnostic=self.snapshot,
        )

    def passed(self, label, state):
        self.checks[label] = {"status": "passed", "detail": state}
        print(f"PASS  {label}", flush=True)

    def run(self):
        with self.session("tab-cleanup", (1, 2, 3, 4)):
            initial = self.expect("initial setup", (1, 2, 3, 4), 3)
            before = self.server.observed(2)
            self.choose("Duplicate tab", "d", 1, 4)
            loaded = self.active(2, after=before)
            duplicated = self.expect("Duplicate tab", (1, 2, 2, 3, 4), 2)
            tabs = duplicated["tabs"]
            original_ids = {tab["id"] for tab in initial["tabs"]}
            if tabs[:2] + tabs[3:] != initial["tabs"] or tabs[2]["id"] in original_ids:
                raise SmokeFailure(
                    f"Duplicate tab did not preserve the original tabs and assign a new ID: {duplicated}"
                )
            self.passed(
                "Duplicate tab",
                {
                    "before": initial,
                    "after": duplicated,
                    "loaded_document_revision": loaded.document,
                },
            )

            self.choose("Close tabs to the right", "i", 2, 5)
            trimmed = self.expect("Close tabs to the right", (1, 2, 2), 2)
            if trimmed["tabs"] != tabs[:3]:
                raise SmokeFailure(
                    f"Close tabs to the right changed a retained tab: {trimmed}"
                )
            self.passed(
                "Close tabs to the right", {"before": duplicated, "after": trimmed}
            )

            self.choose("Close other tabs", "o", 1, 3)
            remaining = self.expect("Close other tabs", (2,), 0)
            if remaining["tabs"] != [tabs[1]]:
                raise SmokeFailure(
                    f"Close other tabs did not retain the original context tab: {remaining}"
                )
            self.passed("Close other tabs", {"before": trimmed, "after": remaining})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/tab-cleanup"))
    parser.add_argument("--timeout", type=float, default=10)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)

    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
    }
    with (
        tempfile.TemporaryDirectory(
            prefix="astra-tab-cleanup-", ignore_cleanup_errors=True
        ) as root,
        loopback_tabs() as server,
    ):
        suite = TabCleanup(args, Path(root).resolve(), server)
        report.update(status="passed", checks=suite.checks)
        try:
            suite.run()
        except (
            OSError,
            SmokeFailure,
            sqlite3.Error,
            subprocess.SubprocessError,
        ) as error:
            report.update(status="failed", failure=str(error))
            print(f"FAIL  {error}", file=sys.stderr, flush=True)

    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
