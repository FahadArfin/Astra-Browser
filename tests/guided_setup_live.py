"""Fresh profile setup, restart and real MV3 injection on an isolated desktop."""
import argparse
import ctypes
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from isolated_checks import check_desktop
from settings_tab import get_settings_control
from extension_panel_live import PanelBrowser
from wizard import BM_CLICK, disposable_workspace, read_session, assert_equal


class Article(BaseHTTPRequestHandler):
    def do_GET(self):
        body = ("<title>Test</title><article><h1>Sample</h1>" + "word " * 260 +
                "</article><script>setInterval(()=>{const n=document.querySelector('[data-astra-reading]');"
                "if(n)document.title=n.textContent},100)</script>").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def run(exe, out, port):
    with disposable_workspace() as work:
        profile = work / "data"
        db = profile / "profiles" / "Default" / "session.sqlite3"
        for launch in range(2):
            b = PanelBrowser(exe, profile, out, port)
            try:
                frame = b.wait("main frame", lambda: next(iter(b.frames()), None))
                if launch == 0:
                    b.click_task(b.dialog("Astra setup"), 124)
                    changed = False
                    for step in (1, 2, 3, 2, 3, 4):
                        page = b.dialog(f"Set up Astra   ·   {step} of 4")
                        if step == 1:
                            b.send(b.control(page, 200), 12, 0, ctypes.create_unicode_buffer("Local test"))
                        if step == 3 and not changed:
                            b.post(b.control(page, 300), BM_CLICK)
                            b.post(b.control(page, 313), BM_CLICK)
                            b.post(b.control(page, 3), BM_CLICK)
                            changed = True
                            continue
                        if step == 4:
                            b.post(b.control(page, 215), BM_CLICK)
                            b.post(b.control(page, 218), BM_CLICK)
                        b.post(b.control(page, 1), BM_CLICK)
                    review = b.dialog("Install and enable this extension?")
                    b.post(review, 273, 1)
                    b.wait("extension consent closes", lambda: not b.owns(review))
                b.wait("home", lambda: b.state(frame) == ("New tab — Astra", ""))
                b.wait("saved preferences", lambda: read_session(db) and
                       read_session(db)[0][(0, 0, 0)].get("profile_label") == "Local test")
                settings = read_session(db)[0][(0, 0, 0)]
                assert_equal([settings[key] for key in ("home_sites", "extensions", "block_ads", "first_run")],
                             [10238, True, True, False], "persistent setup")
                if launch:
                    pane = b.open_settings("Appearance")
                    button = get_settings_control(b, pane, 395, visible=False)
                    b.post(button, BM_CLICK)
                    editor = b.dialog("Home shortcuts")
                    b.post(b.control(editor, 300), BM_CLICK)
                    b.post(b.control(editor, 1), BM_CLICK)
                    b.wait("saved shortcuts", lambda: read_session(db)[0][(0, 0, 0)]["home_sites"] == 10239)
                    b.close_settings(pane)
                    url = f"http://127.0.0.1:{port}/article"
                    b.navigate(frame, url)
                    b.wait("Reading Time content script", lambda: b.state(frame) == ("2 min read — Astra", url))
                    assert_equal(any(b.caption(h) == "Astra setup" for h in b.owned_windows()), False, "setup replay")
                b.post(frame, 16)
                b.process.wait(timeout=6)
            finally:
                b.cleanup()


if __name__ == "__main__":
    check_desktop()
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True)
    with ThreadingHTTPServer(("127.0.0.1", 0), Article) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            run(args.exe, args.out, server.server_port)
        finally:
            server.shutdown()
