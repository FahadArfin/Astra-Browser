"""Verify Astra's image zoom shortcuts on a loaded image in a disposable profile."""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
import threading
from urllib.parse import urlsplit

from performance_settings import START_FRESH, SettingsBrowser
from smoke import SmokeFailure
from wizard import disposable_workspace


VK_MENU = 0x12
VK_OEM_PLUS = 0xBB
VK_OEM_MINUS = 0xBD
TITLE = "Astra image zoom "
SVG = b'<svg xmlns="http://www.w3.org/2000/svg" width="240" height="150"><rect width="240" height="150" fill="teal"/></svg>'
PAGE = b"""<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">
<img id="large" src="/image.svg" width="240" height="150" style="zoom : 1.25 !important ; outline: 2px solid teal">
<img id="small" src="/image.svg" width="60" height="40">
<script>
const large = document.getElementById('large');
const small = document.getElementById('small');
const original = large.getAttribute('style');
const instance = crypto.randomUUID();
function publish() {
    if (large.naturalWidth !== 240 || small.naturalWidth !== 240) return;
    const bounds = large.getBoundingClientRect();
    document.title = 'Astra image zoom ' + JSON.stringify({
        instance, width: bounds.width, height: bounds.height,
        natural: [large.naturalWidth, large.naturalHeight],
        small: small.getBoundingClientRect().width,
        exact: large.getAttribute('style') === original,
        priority: large.style.getPropertyPriority('zoom'),
        outline: large.style.getPropertyValue('outline'),
    });
}
const observer = new MutationObserver(publish);
for (const image of [large, small]) {
    observer.observe(image, {attributes: true, attributeFilter: ['style']});
}
window.addEventListener('load', publish, {once: true});
</script>"""


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlsplit(self.path)
        if url.netloc and url.netloc != f"127.0.0.1:{self.server.server_port}":
            self.send_error(404)
            return
        if url.path == "/":
            body, kind = PAGE, "text/html; charset=utf-8"
        elif url.path == "/image.svg":
            body, kind = SVG, "image/svg+xml"
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


@contextmanager
def fixture():
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/", server.server_port
        finally:
            server.shutdown()
            thread.join()


def run(exe, out, timeout, checks):
    with disposable_workspace() as workspace, fixture() as (url, port):
        browser = SettingsBrowser(exe, workspace / "data", out, port, timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.wait(
                "the Astra frame",
                lambda: next(
                    (window for window in browser.frames() if browser.address(window)),
                    None,
                ),
            )
            browser.navigate(frame, url)

            def observed():
                for dialog in browser.owned_windows():
                    if browser.class_of(dialog) == "#32770":
                        raise SmokeFailure(
                            f"Unexpected dialog: {browser.caption(dialog)!r}"
                        )
                title, address = browser.state(frame)
                if (
                    address == url
                    and title.startswith(TITLE)
                    and title.endswith(" — Astra")
                ):
                    return json.loads(
                        title.removesuffix(" — Astra").removeprefix(TITLE)
                    )
                return None

            baseline = browser.wait("the loaded fixture image", observed)
            if baseline["natural"] != [240, 150] or not baseline["exact"]:
                raise SmokeFailure(f"Unexpected fixture baseline: {baseline!r}")
            if abs(baseline["width"] - 300) > 1 or abs(baseline["height"] - 187.5) > 1:
                raise SmokeFailure(f"Original 125% zoom did not render: {baseline!r}")
            if baseline["priority"] != "important" or not baseline["outline"]:
                raise SmokeFailure(f"Missing fixture inline styles: {baseline!r}")
            checks["baseline"] = baseline

            def dimensions(factor, exact):
                current = observed()
                if not current:
                    return None
                if current["instance"] != baseline["instance"]:
                    raise SmokeFailure("An image zoom shortcut reloaded the fixture")
                if any(
                    current[key] != baseline[key]
                    for key in ("natural", "small", "priority", "outline")
                ):
                    raise SmokeFailure(
                        f"Image zoom changed unrelated image styles: {current!r}"
                    )
                if current["exact"] != exact:
                    return None
                if any(
                    abs(current[key] - baseline[key] * factor) > 1
                    for key in ("width", "height")
                ):
                    return None
                return current

            for label, key, scale, exact in (
                ("Alt+Plus", VK_OEM_PLUS, 1.25, False),
                ("Alt+Minus back to original", VK_OEM_MINUS, 1.0, True),
                ("Alt+Minus", VK_OEM_MINUS, 0.8, False),
                ("Alt+0", ord("0"), 1.0, True),
            ):
                browser.key(frame, key, VK_MENU)
                checks[label] = browser.wait(
                    f"rendered dimensions after {label}",
                    lambda: dimensions(scale, exact),
                )
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=12)
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if (
        sys.platform != "win32"
        or not exe.is_file()
        or not 0 < args.timeout < float("inf")
    ):
        parser.error("Provide a Windows Astra executable and a finite positive timeout")
    out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as binary:
        sha256 = hashlib.file_digest(binary, "sha256").hexdigest()
    checks = {}
    report = {"executable": str(exe), "sha256": sha256, "checks": checks}
    try:
        run(exe, out, args.timeout, checks)
    except (OSError, SmokeFailure, ValueError, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr)
    else:
        report["status"] = "passed"
        print(
            "PASS  Image zoom shortcuts resized the visible image and restored its original styles."
        )
    (out / "image-zoom-result.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
