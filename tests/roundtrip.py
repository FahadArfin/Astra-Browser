"""Export a Chromium workspace with the companion and import it through Astra's wizard.

    python -m pip install playwright
    python -m playwright install chromium
    python tests/roundtrip.py --exe target/release/astra.exe --out out/roundtrip

Requires a Windows desktop, Python 3.11+, and the WebView2 Evergreen Runtime.
Both browsers use disposable profiles and synthetic loopback pages. This check
covers windows, tabs, groups, and opt-in search engine, home page, and default zoom.
"""

import argparse
from collections import Counter
from contextlib import closing
import hashlib
import json
from math import isclose
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from urllib.parse import urlsplit

from smoke import SmokeFailure
from wizard import (
    BM_CLICK,
    CHOOSE_FILE,
    COMMIT,
    IDOK,
    REVIEW_TITLE,
    SEARCH_ENGINE,
    SELECT_TITLE,
    WizardBrowser,
    assert_equal,
    disposable_workspace,
    read_session,
    run_server,
    HOME_PAGE,
    DEFAULT_ZOOM,
)


COMPANION = Path(__file__).resolve().parents[1] / "extensions" / "companion"
FIXTURE_PATHS = ("imported/0", "imported/1", "imported/2")
HOME_PATH = "imported/99"
GROUP_TITLE = "Round-trip reading"
TEST_SEARCH_ENGINE = "DuckDuckGo"
TEST_DEFAULT_ZOOM = 1.25


def load_companion_fixture(worker, urls):
    return worker.evaluate(
        """async ({urls, title}) => {
            const tabs = await chrome.tabs.query({});
            const [first, second, third] = urls.map(url => tabs.find(tab => tab.url === url));
            if (!first || !second || !third ||
                second.windowId !== first.windowId || third.windowId !== first.windowId) {
                throw new Error('Expected three fixture pages in one Chromium window');
            }
            await chrome.tabs.update(first.id, {active: true, pinned: true});
            const groupId = await chrome.tabs.group({tabIds: [second.id, third.id]});
            await chrome.tabs.update(third.id, {muted: true});
            await chrome.tabGroups.update(groupId, {title, color: 'purple', collapsed: true});
            return first.windowId;
        }""",
        {"urls": urls, "title": GROUP_TITLE},
    )


def download_export(profile, destination, fixture_urls, home_url, port, timeout):
    try:
        from playwright.sync_api import Error as PlaywrightError, sync_playwright
    except ImportError as error:
        raise SmokeFailure(
            "Run python -m pip install playwright and python -m playwright install chromium"
        ) from error

    timeout_ms = timeout * 1000
    try:
        with sync_playwright() as playwright:
            context = playwright.chromium.launch_persistent_context(
                profile,
                channel="chromium",
                executable_path=os.environ.get("ASTRA_TEST_CHROMIUM") or None,
                headless=True,
                accept_downloads=True,
                proxy={"server": f"http://127.0.0.1:{port}", "bypass": "127.0.0.1"},
                args=[f"--disable-extensions-except={COMPANION}", f"--load-extension={COMPANION}"],
                timeout=timeout_ms,
            )
            with closing(context):
                context.set_default_timeout(timeout_ms)

                def is_companion(worker):
                    return worker.url.startswith("chrome-extension://") and worker.url.endswith("/background.js")

                worker = next((item for item in context.service_workers if is_companion(item)), None)
                if worker is None:
                    worker = context.wait_for_event("serviceworker", predicate=is_companion)
                manifest = worker.evaluate("() => chrome.runtime.getManifest()")
                assert_equal(manifest["manifest_version"], 3, "Loaded companion manifest version")
                assert_equal(manifest["name"], "Astra Migration Companion", "Loaded extension name")

                page = context.pages[0] if context.pages else context.new_page()
                page.goto("chrome://settings/appearance")
                page.locator("#zoomLevel").select_option(value=str(TEST_DEFAULT_ZOOM))
                for index, url in enumerate(fixture_urls):
                    if index > 0:
                        page = context.new_page()
                    response = page.goto(url)
                    assert_equal(response.status if response else None, 200, "Chromium fixture response")

                user_agent = page.evaluate("navigator.userAgent")
                window_id = load_companion_fixture(worker, fixture_urls)
                origin = worker.url.removesuffix("/background.js")
                export_url = f"{origin}/export.html#{window_id}"

                # Open the production export page in its own window, as the toolbar action does.
                with context.expect_page() as popup:
                    worker.evaluate(
                        "url => chrome.windows.create({url, type: 'popup', width: 440, height: 650})",
                        export_url,
                    )
                dialog = popup.value
                dialog.wait_for_url(export_url)
                dialog.locator("#profile-name").fill("Astra test profile")
                dialog.locator("#window-scope").select_option(value="selected")
                window = dialog.locator(f'#window-choices input[value="{window_id}"]')
                assert_equal(window.is_checked(), True, "Selected source window")
                search = dialog.locator("#search-engine")
                assert_equal(search.input_value(), "", "Initial companion search engine selection")
                search.select_option(value=TEST_SEARCH_ENGINE)
                home = dialog.locator("#home-page")
                assert_equal(home.input_value(), "", "Initial companion home page")
                home.fill(home_url)
                zoom = dialog.locator("#default-zoom")
                assert_equal(zoom.is_checked(), False, "Initial companion default zoom selection")
                zoom.check()
                with dialog.expect_download() as started:
                    dialog.get_by_role("button", name="Download export", exact=True).click()
                download = started.value
                if not download.url.startswith(f"blob:{origin}/"):
                    raise SmokeFailure("The download did not come from the loaded companion")
                if not re.fullmatch(r"astra-chrome-[\dTZ-]+\.json", download.suggested_filename):
                    raise SmokeFailure("The companion provided an unexpected download name")
                download.save_as(destination)
                return {
                    "source_user_agent": user_agent,
                    "companion_version": manifest["version"],
                    "suggested_filename": download.suggested_filename,
                }
    except PlaywrightError as error:
        raise SmokeFailure(f"Chromium companion export failed: {error}") from error


def verify_zoom(value, description):
    if not isinstance(value, (float, int)) or not isclose(value, TEST_DEFAULT_ZOOM):
        raise SmokeFailure(f"{description} mismatch. Expected {TEST_DEFAULT_ZOOM}, found {value!r}")


def verify_export(path, urls, home_url):
    data = json.loads(path.read_bytes())
    assert_equal((data["version"], data["source"]), (1, "chrome"), "Companion JSON format")
    assert_equal(data.get("profileName"), "Astra test profile", "Exported profile label")
    assert_equal(data.get("searchEngine"), TEST_SEARCH_ENGINE, "Exported search engine")
    assert_equal(data.get("homePage"), home_url, "Exported home page")
    verify_zoom(data.get("defaultZoomFactor"), "Exported default zoom")
    assert_equal(len(data["windows"]), 1, "Exported window count")
    assert_equal([data[key] for key in ("bookmarks", "history", "extensions")], [[], [], []],
                 "Default export categories")
    window = data["windows"][0]
    assert_equal(window["focused"], True, "Exported source focus")
    if len(window.get("bounds", [])) != 4 or min(window["bounds"][2:]) <= 0:
        raise SmokeFailure("The export did not contain valid source window bounds")

    tabs = window["tabs"]
    assert_equal([tab["url"] for tab in tabs], urls, "Exported address order")
    assert_equal([tab["active"] for tab in tabs], [True, False, False], "Exported active state")
    assert_equal([tab["pinned"] for tab in tabs], [True, False, False], "Exported pinned state")
    assert_equal([tab["muted"] for tab in tabs], [False, False, True], "Exported muted state")
    assert_equal([tab["title"] for tab in tabs], ["Astra import fixture"] * len(urls), "Exported titles")
    assert_equal(len(window["groups"]), 1, "Exported group count")
    group = window["groups"][0]
    assert_equal((group["title"], group["color"], group["collapsed"]),
                 (GROUP_TITLE, "purple", True), "Exported group metadata")
    assert_equal([tab["groupId"] for tab in tabs], [-1, group["id"], group["id"]],
                 "Exported group membership")
    return window


def verify_session(rows, checkpoint, exported_window):
    exported_tabs = exported_window["tabs"]
    urls = [tab["url"] for tab in exported_tabs]
    imported = [
        (owner, tab) for (kind, owner, _), tab in sorted(rows.items())
        if kind == 4 and tab["url"] in urls
    ]
    assert_equal([tab["url"] for _, tab in imported], urls, "Persisted imported address order")
    owners = {owner for owner, _ in imported}
    assert_equal(len(owners), 1, "Persisted imported window count")
    owner = owners.pop()
    tabs = [tab for (kind, window, _), tab in sorted(rows.items()) if kind == 4 and window == owner]
    assert_equal([tab["url"] for tab in tabs], urls, "Persisted imported window contents")
    header = rows[(3, 0, owner)]
    assert_equal(header["active"], tabs[0]["id"], "Persisted imported active tab")
    bounds = header.get("bounds")
    if not bounds or len(bounds) != 4 or min(bounds[2:]) <= 0:
        raise SmokeFailure("The imported window did not persist valid geometry")
    for key in ("pinned", "muted", "title"):
        assert_equal([tab[key] for tab in tabs], [tab[key] for tab in exported_tabs],
                     f"Persisted imported {key}")

    groups = [group for (kind, window, _), group in rows.items() if kind == 5 and window == owner]
    assert_equal(len(groups), 1, "Persisted imported group count")
    assert_equal((groups[0]["name"], groups[0]["color"], groups[0]["collapsed"]),
                 (GROUP_TITLE, "#9D39F3", True), "Persisted imported group metadata")
    assert_equal([tab["group"] for tab in tabs], [None, groups[0]["id"], groups[0]["id"]],
                 "Persisted imported group membership")
    if checkpoint is None:
        raise SmokeFailure("The import did not persist a rollback checkpoint")
    return bounds


def run(exe, out, timeout, observe):
    with disposable_workspace() as workspace, run_server() as server:
        urls = [server.url(path) for path in FIXTURE_PATHS]
        home_url = server.url(HOME_PATH)
        export = out / "companion-export.json"
        source = download_export(workspace / "chromium", export, urls, home_url, server.server_port, timeout)
        window = verify_export(export, urls, home_url)
        chromium_visits = Counter(server.counts())
        expected_paths = {urlsplit(url).path for url in urls}
        assert_equal(set(chromium_visits), expected_paths, "Pages requested by Chromium")
        print("PASS  Chromium downloaded a companion export for three loopback tabs and preferences", flush=True)

        profile = workspace / "astra"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = WizardBrowser(exe, profile, out, server.server_port, timeout)
        try:
            welcome = browser.dialog("Astra setup")
            original, _ = browser.wait("the original SQLite session", lambda: read_session(database))
            if original[(0, 0, 0)]["search"] == TEST_SEARCH_ENGINE:
                raise SmokeFailure("The round-trip provider must differ from the initial Astra setting")
            initial_settings = original[(0, 0, 0)]
            if initial_settings["home"] == home_url or isclose(initial_settings["default_zoom"], TEST_DEFAULT_ZOOM):
                raise SmokeFailure("The round-trip home page and zoom must differ from the initial Astra settings")
            browser.click_task(welcome, CHOOSE_FILE)
            browser.choose_export(export)
            select = browser.dialog(SELECT_TITLE)
            home = urlsplit(home_url)
            preferences = (
                (SEARCH_ENGINE, "search engine", TEST_SEARCH_ENGINE),
                (HOME_PAGE, "home page", f"{home.scheme}://{home.netloc}"),
                (DEFAULT_ZOOM, "default zoom", f"{TEST_DEFAULT_ZOOM:.0%}"),
            )
            for control_id, description, value in preferences:
                checkbox = browser.category(select, control_id, initially_checked=False)
                if value not in browser.edit_text(checkbox).replace("&", ""):
                    raise SmokeFailure(f"The wizard did not show the exported {description}")
                browser.click_checkbox(select, control_id, initially_checked=False)
            browser.post(browser.control(select, IDOK), BM_CLICK)
            browser.click_task(browser.dialog(REVIEW_TITLE), COMMIT)
            browser.verify_report(
                [
                    "Window 1 · 3 tabs, 1 group, 1 pinned, 1 muted",
                    f"Default search engine · {TEST_SEARCH_ENGINE} · Applied",
                    f"Default zoom · {TEST_DEFAULT_ZOOM:.0%} · Applied",
                    "Home page · Applied",
                ],
                ["Astra test profile", GROUP_TITLE, home_url, *urls],
            )

            active_path = urlsplit(urls[0]).path
            browser.wait("Astra to fetch the imported active tab",
                         lambda: server.counts().get(active_path, 0) > chromium_visits[active_path])
            rows, checkpoint = browser.wait("the imported SQLite session", lambda: read_session(database))
            bounds = verify_session(rows, checkpoint, window)
            imported_search_engine = rows[(0, 0, 0)]["search"]
            assert_equal(imported_search_engine, TEST_SEARCH_ENGINE, "Persisted imported search engine")
            imported_settings = rows[(0, 0, 0)]
            imported_home_page = imported_settings.get("home")
            imported_default_zoom = imported_settings.get("default_zoom")
            assert_equal(imported_home_page, home_url, "Persisted imported home page")
            verify_zoom(imported_default_zoom, "Persisted imported default zoom")
            time.sleep(observe)
            astra_visits = Counter(server.counts()) - chromium_visits
            assert_equal(set(astra_visits), {active_path}, "Pages requested by Astra after import")
        finally:
            browser.cleanup()

        print("PASS  Astra saved the tab layout and opted-in preferences, and loaded only the active tab",
              flush=True)
        return {
            **source,
            "export": export.name,
            "export_sha256": sha256(export),
            "tabs": len(urls),
            "source_profile_label": "Astra test profile",
            "selected_source_windows": 1,
            "source_window_bounds": window["bounds"],
            "imported_window_bounds": bounds,
            "imported_search_engine": imported_search_engine,
            "imported_home_page": imported_home_page,
            "imported_default_zoom_factor": imported_default_zoom,
            "chromium_requests_by_path": dict(chromium_visits),
            "astra_requests_by_path": dict(astra_visits),
            "observation_seconds": observe,
            "session_verified": True,
        }


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=35)
    parser.add_argument("--observe-seconds", type=float, default=5)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("This test requires an interactive Windows desktop")
    if not args.exe.is_file():
        parser.error("The specified Astra executable does not exist")
    if args.timeout <= 0 or args.observe_seconds <= 0:
        parser.error("Timeout and observation interval must be positive")

    exe = args.exe.resolve()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    try:
        result = run(exe, out, args.timeout, args.observe_seconds)
        report = {"executable": str(exe), "sha256": sha256(exe), **result}
        (out / "roundtrip-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    except (OSError, SmokeFailure, subprocess.TimeoutExpired, ValueError) as error:
        parser.exit(1, f"FAIL  {error}\n")


if __name__ == "__main__":
    main()
