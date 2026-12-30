"""Check that tab close requires an uninterrupted middle-click on the same tab."""

import argparse
import json
from pathlib import Path
import tempfile

from tabflows import MK_MBUTTON, TabFlows, WM_MBUTTONDOWN, WM_MBUTTONUP, loopback_tabs


WM_RBUTTONDBLCLK = 0x0206
MK_RBUTTON = 0x0002


def check_tabs(suite):
    with suite.session("middle-click", (11, 12, 13)):
        first = suite.slot(0, 3)
        second = suite.slot(1, 3)

        suite.mouse(WM_MBUTTONDOWN, first, MK_MBUTTON)
        suite.mouse(WM_MBUTTONUP, second)

        suite.mouse(WM_MBUTTONDOWN, first, MK_MBUTTON)
        suite.mouse(WM_RBUTTONDBLCLK, first, MK_MBUTTON | MK_RBUTTON)
        suite.mouse(WM_MBUTTONUP, first)

        suite.mouse(WM_MBUTTONDOWN, second, MK_MBUTTON)
        suite.mouse(WM_MBUTTONUP, second)

        suite.wait_order((11, 13))
        suite.active(13)
    return "Only the uninterrupted middle-click closed a tab. The active tab stayed selected."


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    args.exe = args.exe.resolve(strict=True)
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="astra-middle-click-", ignore_cleanup_errors=True) as root:
        with loopback_tabs() as server:
            suite = TabFlows(args, Path(root), server)
            suite.record("middle-click capture and release", lambda: check_tabs(suite))

    report = args.out / "results.json"
    report.write_text(json.dumps(suite.checks, indent=2) + "\n", encoding="utf-8")
    return int(any(check["status"] == "failed" for check in suite.checks.values()))


if __name__ == "__main__":
    raise SystemExit(main())
