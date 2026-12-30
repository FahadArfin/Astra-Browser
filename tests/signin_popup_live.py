"""Exercise sign-in and checkout popup handoffs with loopback fixtures."""
import argparse
import json
import os
import sqlite3
from pathlib import Path
from unittest.mock import patch

from local_suggestions import seed_recent_search
from smoke import FixtureHandler, Smoke, loopback_fixture
from wizard import disposable_workspace


def opener_page(title, popup):
    return f"""<title>{title}</title><script>
        const child = window.open('{popup}', '_blank', 'width=500,height=600');
        addEventListener('message', event => {{
            if (event.origin === location.origin && event.source === child && event.data === 'done')
                document.title = 'Callback received';
        }});
        </script>""".encode()


CALLBACK_PAGE = b"""<title>Popup callback</title><script>
        window.onload = () => {
            if (!opener) { document.title = 'Missing opener'; return; }
            opener.postMessage('done', location.origin);
            window.close();
        };
        </script>"""

PAGES = {
    "/": opener_page("Sign-in test", "/oauth/authorize"),
    "/oauth/authorize": CALLBACK_PAGE,
    "/store": opener_page("Checkout test", "/checkout/start"),
    "/payment/return": CALLBACK_PAGE,
}


def serve(self):
    if self.path == "/checkout/start":
        self.send_response(302)
        self.send_header("Location", "/payment/return")
        self.send_header("Content-Length", "0")
        self.end_headers()
        return

    body = PAGES.get(self.path, b"")
    self.send_response(200 if body else 404)
    self.send_header("Content-Type", "text/html")
    self.send_header("Content-Length", str(len(body)))
    self.end_headers()
    self.wfile.write(body)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=5)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    with disposable_workspace() as root, patch.object(FixtureHandler, "do_GET", serve), loopback_fixture() as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        profile = root / "profile"
        seed_recent_search(profile)
        db = sqlite3.connect(profile / "profiles/Default/session-backups.sqlite3")
        try:
            with db:
                settings = {"popup_exceptions": [origin]}
                db.execute("UPDATE snapshots SET payload=?", (json.dumps({"settings": settings}),))
        finally:
            db.close()
        smoke = Smoke(args, profile, server)
        with patch.dict(os.environ, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=(
            f"--disable-background-networking --proxy-server={origin}"
        )):
            smoke.start(False)
        try:
            frame, = smoke.wait("one frame", lambda: smoke.window_count(1))
            smoke.blank_tab(frame)
            for path, label in [("/", "Sign-in"), ("/store", "Checkout")]:
                opener_url = origin + path
                smoke.browser.navigate(frame, opener_url)

                def returned():
                    title, address = smoke.browser.state(frame)
                    return address == opener_url and title.startswith("Callback received")

                smoke.wait(f"{label} message and return to original tab", returned)
                smoke.passed(f"{label} retained the exact opener, returned a message and closed")
        finally:
            smoke.browser.cleanup()


if __name__ == "__main__":
    main()
