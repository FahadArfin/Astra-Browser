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


def opener_page(title, popup, *, start_blank=False):
    if start_blank:
        launch = f"""
            const child = window.open('about:blank', 'checkout', 'width=500,height=600');
            setTimeout(() => {{
                if (!child || child.closed) return;
                const form = document.createElement('form');
                form.method = 'POST';
                form.action = {json.dumps(popup)};
                form.target = 'checkout';
                const input = document.createElement('input');
                input.name = 'fixture';
                input.value = 'checkout';
                form.append(input);
                document.body.append(form);
                form.submit();
            }}, 50);"""
    else:
        launch = f"const child = window.open({json.dumps(popup)}, '_blank', 'width=500,height=600');"
    return f"""<title>{title}</title><script>
        {launch}
        addEventListener('message', event => {{
            if (event.origin === location.origin && event.source === child && event.data === 'done')
                document.title = {json.dumps(title + ' callback received')};
        }});
        </script>""".encode()


CALLBACK_PAGE = b"""<title>Popup callback</title><script>
        window.onload = () => {
            if (!opener) { document.title = 'Missing opener'; return; }
            opener.postMessage('done', location.origin);
            window.close();
        };
        </script>"""

UNEXPECTED_PAGE = b"""<title>Unexpected checkout document</title><script>
        navigator.sendBeacon('/unexpected/executed');
        if (opener) opener.postMessage('unexpected', location.origin);
        </script>"""


def blocked_blank_page(title, destination, *, expect_open=False):
    return f"""<title>Blocked checkout test</title><script>
        const child = window.open('', '_blank', 'width=500,height=600');
        let executed = false;
        addEventListener('message', event => {{
            if (event.origin === location.origin && event.source === child && event.data === 'unexpected') {{
                executed = true;
                document.title = 'Unexpected checkout document';
            }}
        }});
        if ({json.dumps(expect_open)} && (!child || child.closed)) {{
            document.title = 'Missing initial checkout popup';
        }} else {{
            if (child && !child.closed) child.location = {json.dumps(destination)};
            const timer = setInterval(() => {{
                if (!child || child.closed) {{
                    if (!executed) document.title = {json.dumps(title)};
                    clearInterval(timer);
                }}
            }}, 50);
        }}
        </script>""".encode()


PAGES = {
    "/": opener_page("Sign-in", "/oauth/authorize"),
    "/oauth/authorize": CALLBACK_PAGE,
    "/store": opener_page("Direct checkout", "/checkout/start"),
    "/checkout/store": opener_page("Blank checkout with POST", "/checkout/submit", start_blank=True),
    "/checkout/reject": blocked_blank_page("Checkout destination blocked", "/unexpected", expect_open=True),
    "/ordinary": blocked_blank_page("Ordinary popup blocked", "/checkout/unexpected"),
    "/unexpected": UNEXPECTED_PAGE,
    "/return": CALLBACK_PAGE,
}


def redirect(self, status):
    self.send_response(status)
    self.send_header("Location", "/return")
    self.send_header("Content-Length", "0")
    self.end_headers()


def serve(self):
    with self.server.lock:
        self.server.documents[self.path] += 1
    if self.path == "/checkout/start":
        redirect(self, 302)
        return

    body = PAGES.get(self.path, b"")
    self.send_response(200 if body else 404)
    self.send_header("Content-Type", "text/html")
    self.send_header("Content-Length", str(len(body)))
    self.end_headers()
    self.wfile.write(body)


def submit(self):
    if self.path == "/unexpected/executed":
        with self.server.lock:
            self.server.ready[self.path] += 1
        self.send_response(204)
        self.end_headers()
        return
    if self.path != "/checkout/submit" or self.headers.get("Content-Length") != "16":
        self.send_error(400)
        return
    if self.rfile.read(16) != b"fixture=checkout":
        self.send_error(400)
        return
    with self.server.lock:
        self.server.documents[self.path] += 1
    redirect(self, 303)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=5)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    with (
        disposable_workspace() as root,
        patch.multiple(FixtureHandler, do_GET=serve, do_POST=submit, create=True),
        loopback_fixture() as server,
    ):
        origin = f"http://127.0.0.1:{server.server_port}"
        profile = root / "profile"
        seed_recent_search(profile)
        db = sqlite3.connect(profile / "profiles/Default/session-backups.sqlite3")
        try:
            with db:
                settings = {"popup_exceptions": [origin], "https_only": True}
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
            cases = [
                ("/", "Sign-in", "Sign-in callback received"),
                ("/store", "Direct checkout", "Direct checkout callback received"),
                ("/checkout/store", "Blank checkout with POST", "Blank checkout with POST callback received"),
                ("/checkout/reject", "Checkout with unrelated first destination", "Checkout destination blocked"),
                ("/ordinary", "Blank popup from an ordinary page", "Ordinary popup blocked"),
            ]
            for path, label, expected in cases:
                opener_url = origin + path
                smoke.browser.navigate(frame, opener_url)

                def returned():
                    title, address = smoke.browser.state(frame)
                    return address == opener_url and title.startswith(expected)

                smoke.wait(f"{label} returned to original tab with {expected!r}", returned)
                smoke.passed(f"{label}: {expected} in the original tab")
            with server.lock:
                assert server.documents["/checkout/submit"] == 1, "Checkout POST was not received once"
                assert not server.ready["/unexpected/executed"], "Rejected checkout document executed"
                assert not server.documents["/checkout/unexpected"], "Ordinary blank popup reached checkout"
                rejected_requests = server.documents["/unexpected"]
            print(f"WebView2 sent {rejected_requests} same-origin GET(s) for the rejected checkout destination")
        finally:
            smoke.browser.cleanup()


if __name__ == "__main__":
    main()
