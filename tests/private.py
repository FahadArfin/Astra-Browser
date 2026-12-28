"""Check regular and private Astra profiles against one disposable loopback origin.

    python tests/private.py --exe target/release/astra.exe --out out/private

The fixture sets only a synthetic test cookie. No WebView2 databases, external
browser profiles, debugging interfaces or global input are used.
"""

import argparse
from contextlib import closing, contextmanager
import hashlib
import http.server
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

import smoke


def require(condition, message):
    if not condition:
        raise smoke.SmokeFailure(message)


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        fixture = self.server
        label, restore = fixture.visit
        page = f"/{fixture.nonce}/{label}"
        if self.path not in (page, page + "/ready", page + "/failed"):
            self.send_error(404)
            return

        # Compare only the fixture's own synthetic value. Never record headers.
        key = f"astra_test_{fixture.nonce}="
        values = [
            item.strip()[len(key) :]
            for item in self.headers.get("Cookie", "").split(";")
            if item.strip().startswith(key)
        ]
        initial = self.path == page
        expected = [] if initial and not restore else [label]
        if values != expected:
            fixture.failure = f"Unexpected synthetic cookie for {label} on " + (
                "initial request" if initial else "callback"
            )
        if not initial:
            if self.path.endswith("/failed"):
                fixture.failure = f"Unexpected local storage state for {label}"
            self.send_response(204)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            fixture.confirmed.set()
            return

        # Fresh processes must have empty site state. On a restore, verify both
        # stores before any write and do not refresh either value.
        expected_local = json.dumps(label if restore else None)
        body = f"""<!doctype html><title>Profile check</title>
        <script>
        (async () => {{
          const key = "astra-test";
          const label = {json.dumps(label)};
          let ok = false;
          try {{
            if (localStorage.getItem(key) === {expected_local}) {{
              if (!{json.dumps(restore)}) localStorage.setItem(key, label);
              ok = localStorage.getItem(key) === label;
            }}
          }} catch {{}}
          await fetch(location.pathname + (ok ? "/ready" : "/failed"));
          document.title = "Fixture " + label;
        }})();
        </script>""".encode()
        self.send_response(200)
        if not restore:
            self.send_header(
                "Set-Cookie",
                f"{key}{label}; Path=/{fixture.nonce}/; HttpOnly; SameSite=Lax; Max-Age=3600",
            )
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@contextmanager
def fixture_server():
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.nonce = secrets.token_hex(12)
        server.visit = ("", False)
        server.confirmed = threading.Event()
        server.failure = None
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


class ProfileBrowser(smoke.Browser):
    def __init__(self, native, exe, root, name, private, url):
        self.native = native
        command = [
            str(exe),
            "--data-dir",
            str(root),
            "--profile",
            name,
            "--no-first-run",
            "--size",
            "960x640",
        ]
        if private:
            command.append("--private")
        if url:
            command.append(url)
        self.process = subprocess.Popen(
            command,
            cwd=exe.parent,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env={
                k: v
                for k, v in os.environ.items()
                if not k.upper().startswith("WEBVIEW2_")
            },
        )

    def ready(self, server, state, timeout):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.ensure_running()
            require(not server.failure, server.failure)
            frames = self.frames()
            if (
                len(frames) == 1
                and server.confirmed.is_set()
                and self.state(frames[0]) == state
            ):
                return frames[0]
            time.sleep(0.05)
        raise smoke.SmokeFailure(
            f"Timed out waiting for {state[0]} (fixture callback: {server.confirmed.is_set()})"
        )


def session_snapshot(root):
    """Fingerprint only Astra's regular session files, including backup and sidecars."""
    return {
        path.relative_to(root).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in (root / "profiles").glob("*/session*.sqlite3*")
    }


def verify_sqlite(profile, url):
    path = profile / "session.sqlite3"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        require(
            db.execute("PRAGMA quick_check").fetchone() == ("ok",), "Session corrupt"
        )
        require(
            db.execute("SELECT dirty FROM run_state").fetchall() == [(0,)],
            "Dirty session",
        )
        tabs = [
            json.loads(row[0])["url"]
            for row in db.execute("SELECT payload FROM session_rows WHERE kind = 4")
        ]
        require(tabs == [url], "Unexpected tab in the regular profile")


def run(args, root, server, report):
    native = smoke.Native()

    def passed(message):
        report["checks"].append(message)
        print("PASS ", message, flush=True)

    def visit(name, label, private=False, restore=False):
        server.confirmed.clear()
        server.visit = (label, restore)
        url = f"http://127.0.0.1:{server.server_port}/{server.nonce}/{label}"
        caption = f"Fixture {label} — Astra" + (" Private" if private else "")
        browser = ProfileBrowser(
            native, args.exe, root, name, private, None if restore else url
        )
        try:
            frame = browser.ready(server, (caption, url), args.timeout)
            if private:
                # Cross the normal 750 ms save interval before reading live state.
                time.sleep(1)
                browser.ensure_running()
                sessions = list((root / "private").iterdir())
                require(len(sessions) == 1, "Expected one disposable private session")
                session = sessions[0]
                require(
                    (session / "WebView2").is_dir(), "Private engine directory missing"
                )
                require(
                    not list(session.glob("session*")),
                    "Private app session was written",
                )
                require(
                    session_snapshot(root) == baseline,
                    "Live private window changed regular SQL",
                )
            browser.post(frame, smoke.WM_CLOSE)
            require(
                browser.process.wait(timeout=args.timeout) == 0,
                "Unclean Astra shutdown",
            )
        finally:
            browser.cleanup()
        if private:
            require(
                not session.exists(),
                "Private session directory remained after clean exit",
            )
            require(
                not list((root / "private").glob("*")), "Private artifacts remained"
            )
            require(
                session_snapshot(root) == baseline,
                "Private shutdown changed regular SQL",
            )
            passed(
                f"{label} began with empty site state, accepted the synthetic cookie and removed its session folder"
            )
        else:
            verify_sqlite(root / "profiles" / name, url)
            if restore:
                passed(
                    f"{name} restored its tab, cookie and local storage without reseeding"
                )
            else:
                passed(
                    f"{name} began empty and saved its own tab and synthetic site state"
                )

    regular = {"Profile One": "Blue", "Profile Two": "Green"}
    for name, label in regular.items():
        visit(name, label)
    baseline = session_snapshot(root)
    for name in regular:
        for filename in ("session.sqlite3", "session-backups.sqlite3"):
            require(
                f"profiles/{name}/{filename}" in baseline,
                "Regular SQL baseline missing",
            )
    report["session_sha256"] = baseline
    visit("Profile One", "PrivateFirst", private=True)
    visit("Profile One", "PrivateSecond", private=True)
    require(
        {p.name for p in (root / "profiles").iterdir()} == set(regular),
        "Unexpected profile",
    )
    passed(
        "Regular session databases and backups were byte-identical through both private launches"
    )
    for name, label in regular.items():
        visit(name, label, restore=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/private"))
    parser.add_argument("--timeout", type=float, default=25)
    args = parser.parse_args()
    if sys.platform != "win32" or not 0 < args.timeout < float("inf"):
        parser.error("Use Windows and a finite positive timeout")
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "exe": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed",
        "checks": [],
    }
    start = time.monotonic()
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-private-", ignore_cleanup_errors=True
            ) as temp,
            fixture_server() as server,
        ):
            run(args, Path(temp).resolve(), server, report)
        report["status"] = "passed"
    except (
        OSError,
        smoke.SmokeFailure,
        subprocess.SubprocessError,
        sqlite3.Error,
    ) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - start, 2)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
