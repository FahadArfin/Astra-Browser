"""Check native WebView2 link clicks on an isolated Windows desktop."""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import tempfile
from unittest.mock import patch

from smoke import SmokeFailure, VK_CONTROL, win_error
from tabflows import (
    FixtureHandler,
    MK_LBUTTON,
    MK_MBUTTON,
    TabFlows,
    WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    WM_MBUTTONDOWN,
    WM_MBUTTONUP,
    WM_MOUSEMOVE,
    fixture_html,
    loopback_tabs,
    mouse_coordinates,
)
from wheel_live import IsolatedWheel


SOURCE = 11
DESTINATION = 12
SOURCE_PATH = f"/tabflows/page/{SOURCE:02d}"
DESTINATION_PATH = f"/tabflows/page/{DESTINATION:02d}"
LINK = f"""
<a id="destination" href="{DESTINATION_PATH}"
   style="position:fixed;inset:25%;display:grid;place-items:center;background:white">
  <span>Open the fixture destination</span>
</a>
<script>
  // Page-generated mouse events must not be able to create background tabs.
  const synthetic = document.createElement("a");
  synthetic.href = "/tabflows/page/20";
  document.body.append(synthetic);
  synthetic.dispatchEvent(new MouseEvent("auxclick", {{button: 1, bubbles: true, cancelable: true}}));
  synthetic.remove();
  document.querySelector("#destination").addEventListener("mousedown", event => {{
    if (event.isTrusted && (event.button === 0 || event.button === 1)) {{
      navigator.sendBeacon(`/link-click/${{event.button}}`);
    }}
  }});
</script>
"""


class LinkFixture(FixtureHandler):
    def do_GET(self):
        if self.path not in (SOURCE_PATH, DESTINATION_PATH):
            super().do_GET()
            return
        page = SOURCE if self.path == SOURCE_PATH else DESTINATION
        with self.server.lock:
            self.server.documents[page] += 1
            revision = self.server.documents[page]
        # The second document exercises rebinding and an explicit new-window target.
        link = LINK if page == SOURCE else LINK.replace(
            f'href="{DESTINATION_PATH}"', 'target="_blank" href="/tabflows/page/13"'
        )
        html = fixture_html(page, revision).replace("</body>", link + "</body>")
        self.respond("text/html; charset=utf-8", html, "no-store")

    def do_POST(self):
        if self.path not in {"/link-click/0", "/link-click/1"}:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.link_clicks[int(self.path[-1])] += 1
        self.send_response(204)
        self.end_headers()


def click_link(suite, desktop, button, down, up, flags):
    target, point = suite.wait(
        "the isolated WebView2 render widget", lambda: desktop.target(suite.browser, suite.frame)
    )
    local = wintypes.POINT(point.x, point.y)
    if not desktop.to_client(target, ctypes.byref(local)):
        raise win_error("ScreenToClient for the link")
    coordinates = mouse_coordinates((local.x, local.y))

    def click_count():
        with suite.server.lock:
            return suite.server.link_clicks[button]

    before = click_count()
    for message, state in ((WM_MOUSEMOVE, 0), (down, flags), (up, 0)):
        if not suite.native.post_message(target, message, state, coordinates):
            raise win_error("PostMessageW for the WebView2 link")
    suite.wait("a trusted mouse event on the page link", lambda: click_count() > before)


def middle_click(suite, desktop):
    with suite.session("middle-link", (SOURCE,)):
        original = suite.browser.state(suite.frame)
        click_link(suite, desktop, 1, WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON)
        suite.wait_order((SOURCE, DESTINATION))
        suite.wait("background document requested before switching", lambda: suite.server.documents[DESTINATION])
        current = suite.browser.state(suite.frame)
        if suite.browser.frames() != [suite.frame] or current != original:
            raise SmokeFailure(f"Expected original tab {original}, got {current}")
        suite.selected_by(ord("2"), DESTINATION, VK_CONTROL)
        suite.selected_by(ord("1"), SOURCE, VK_CONTROL)
        if suite.server.documents[20]:
            raise SmokeFailure("An untrusted middle-click loaded a destination")
    return "A trusted middle-click opened the link in a second tab and kept the original selected."


def primary_click(suite, desktop):
    with suite.session("primary-link", (SOURCE,)):
        click_link(suite, desktop, 0, WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON)
        suite.active(DESTINATION)
        suite.wait_order((DESTINATION,))
        if suite.browser.frames() != [suite.frame]:
            raise SmokeFailure("The primary click opened an extra window")
        click_link(suite, desktop, 1, WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON)
        suite.wait_order((DESTINATION, 13))
        suite.wait("the second document's target in the background", lambda: suite.server.documents[13])
        suite.active(DESTINATION)
        suite.selected_by(ord("2"), 13, VK_CONTROL)
    return "Primary click navigated in place, then middle-click on target=_blank stayed in the background."


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=7)
    args = parser.parse_args()
    args.exe = args.exe.resolve(strict=True)
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    desktop = IsolatedWheel()
    with (
        tempfile.TemporaryDirectory(prefix="astra-middle-link-", ignore_cleanup_errors=True) as root,
        loopback_tabs() as server,
        patch.dict(os.environ, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=(
            "--disable-background-networking --proxy-server=http://127.0.0.1:9"
        )),
    ):
        server.link_clicks = Counter()
        server.RequestHandlerClass = LinkFixture
        suite = TabFlows(args, Path(root), server)
        suite.native = desktop.native()
        suite.record("middle-click opens a background tab", lambda: middle_click(suite, desktop))
        suite.record("primary click navigates the original tab", lambda: primary_click(suite, desktop))

    report = args.out / "results.json"
    report.write_text(json.dumps(suite.checks, indent=2) + "\n", encoding="utf-8")
    return int(any(check["status"] == "failed" for check in suite.checks.values()))


if __name__ == "__main__":
    raise SystemExit(main())
