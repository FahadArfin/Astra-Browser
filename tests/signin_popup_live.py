"""Exercise popup handoff on loopback without accounts, tokens or external sites."""
import argparse
import json
import os
import sqlite3
from pathlib import Path
from unittest.mock import patch

from local_suggestions import seed_recent_search
from smoke import FixtureHandler, Smoke, loopback_fixture
from wizard import disposable_workspace

PAGES = {
    "/": b"""<title>Sign-in test</title><script>
        const child = window.open('/oauth/authorize', '_blank', 'width=500,height=600');
        addEventListener('message', event => {
            if (event.origin === location.origin && event.source === child && event.data === 'done')
                document.title = 'Callback received';
        });
        </script>""",
    "/oauth/authorize": b"""<title>Sign in</title><script>
        window.onload = () => {
            if (!opener) { document.title = 'Missing opener'; return; }
            opener.postMessage('done', location.origin);
            window.close();
        };
        </script>""",
}


def serve(self):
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
            smoke.browser.navigate(frame, origin + "/")

            def returned():
                title, address = smoke.browser.state(frame)
                return address == origin + "/" and title.startswith("Callback received")

            smoke.wait("verified popup message and return to original tab", returned)
            smoke.passed("Sign-in retained the exact opener, returned a message and closed")
        finally:
            smoke.browser.cleanup()


if __name__ == "__main__":
    main()
