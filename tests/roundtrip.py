"""Export a Chromium workspace with the companion and import it through Astra's wizard.

    python -m pip install playwright
    python -m playwright install chromium
    python tests/roundtrip.py --exe target/release/astra.exe --out out/roundtrip

Requires a Windows desktop, Python 3.11+, and the WebView2 Evergreen Runtime.
Both browsers use disposable profiles and synthetic loopback pages. This check
covers windows, tabs, groups, and opt-in search engine, home page, and default zoom.
The source stays open and makes loopback requests during Astra's preview and
after the import, before either browser closes. The test also checks the source
windows after export and after import, and the exported file after import.
Use --source-browser chrome or --source-browser edge through isolated_checks.py
to exercise the corresponding installed browser and its built-in extension loader.
For Edge, use a disposable, unjoined Windows guest with a local test account,
no connected accounts, and guest networking disabled. Set
ASTRA_EDGE_OFFLINE_GUEST=1 only in the guest process running this test.
On a fresh GitHub-hosted Windows runner, use tests/hosted_edge.ps1.
The regular Edge fixture checks three web tabs. The separate native New Tab
fixture requires ASTRA_EDGE_NATIVE_NEW_TAB=1 and checks a fourth, internal tab.
"""

import argparse
from collections import Counter
from contextlib import ExitStack, closing, contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
from math import isclose
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from types import SimpleNamespace
from urllib.parse import urlsplit

from isolated_checks import check_desktop
from roundtrip_installed import install_companion, verify_disposable_profile
from smoke import SmokeFailure, bind
from web_motion_live import HOSTED_INPUT_DESKTOP, ISOLATED_DESKTOP, require_no_startup_error
from wizard import (
    BM_CLICK,
    CHOOSE_FILE,
    COMMIT,
    IDOK,
    REVIEW_TITLE,
    SEARCH_ENGINE,
    SELECT_TITLE,
    WORKSPACE,
    WizardBrowser,
    assert_equal,
    disposable_workspace,
    read_session,
    run_server,
    SOURCE_FIXTURE_TITLE,
    RESTORED_FIXTURE_TITLE,
    HOME_PAGE,
    DEFAULT_ZOOM,
)


COMPANION = Path(__file__).resolve().parents[1] / "extensions" / "companion"
FIXTURE_PATHS = ("imported/0", "imported/1", "imported/2")
SOURCE_PREVIEW_PATH = "/imported/96"
SOURCE_IMPORTED_PATH = "/imported/97"
HOME_PATH = "imported/99"
UNSELECTED_WINDOW_PATH = "imported/98"
GROUP_TITLE = "Round-trip reading"
TEST_SEARCH_ENGINE = "DuckDuckGo"
TEST_DEFAULT_ZOOM = 1.25


def set_chrome_zoom(page, factor):
    page.goto("chrome://settings/appearance")
    page.locator("#zoomLevel").select_option(value=str(factor))


CHROME = SimpleNamespace(
    CHANNEL="chrome",
    LABEL="Google Chrome",
    EXTENSIONS_URL="chrome://extensions/",
    VERSION_URL="chrome://version/",
    DEVELOPER_TOGGLE="extensions-toolbar #devMode",
    LOAD_UNPACKED="extensions-toolbar #loadUnpacked",
    set_default_zoom=set_chrome_zoom,
)


def installed_source(browser):
    if browser == "chrome":
        return CHROME
    if browser == "edge":
        import roundtrip_edge
        return roundtrip_edge
    return None


def source_fixture_tabs(worker, urls):
    return worker.evaluate(
        """async urls => {
            const tabs = await chrome.tabs.query({});
            const matches = urls.map(url => tabs.filter(tab => tab.url === url));
            if (matches.some(candidates => candidates.length !== 1)) {
                throw new Error('Expected one tab per fixture page');
            }
            const fixture = matches.map(([tab]) => tab);
            const windowId = fixture[0].windowId;
            if (fixture.some(tab => tab.windowId !== windowId)) {
                throw new Error('Expected three fixture pages in one Chromium window');
            }
            return {window_id: windowId, tab_ids: fixture.map(tab => tab.id)};
        }""",
        urls,
    )


def prepare_source_workspace(worker, tab_ids):
    worker.evaluate(
        """async ({tabIds: [first, second, third], title}) => {
            await chrome.tabs.update(first, {active: true, pinned: true});
            const groupId = await chrome.tabs.group({tabIds: [second, third]});
            await chrome.tabs.update(third, {muted: true});
            await chrome.tabGroups.update(groupId, {title, color: 'purple', collapsed: true});
        }""",
        {"tabIds": tab_ids, "title": GROUP_TITLE},
    )


def source_workspace_state(extension_context, window_ids):
    """Read the disposable fixture's tab and group state through browser APIs."""
    # The companion's popup takes foreground focus during a normal export.
    return extension_context.evaluate(
        """async (windowIds) => Promise.all(windowIds.map(async (windowId) => {
            const [browserWindow, groups] = await Promise.all([
                chrome.windows.get(windowId, {populate: true}),
                chrome.tabGroups.query({windowId}),
            ]);
            return {
                type: browserWindow.type,
                bounds: [browserWindow.left, browserWindow.top, browserWindow.width, browserWindow.height],
                state: browserWindow.state,
                tabs: browserWindow.tabs.map(({id, index, url, active, pinned, groupId, mutedInfo}) => ({
                    id, index, url, active, pinned, groupId, muted: mutedInfo?.muted ?? false,
                })).sort((left, right) => left.index - right.index),
                groups: groups.map(({id, title, color, collapsed}) => ({id, title, color, collapsed}))
                    .sort((left, right) => left.id - right.id),
            };
        }))""",
        window_ids,
    )


def report_stage(browser, stage):
    if browser == "edge":
        print(f"ASTRA_EDGE_STAGE {stage}", flush=True)


def open_source_window(worker, url, timeout_ms):
    return worker.evaluate(
        """async ({url, timeout}) => {
            const {id} = await chrome.windows.create({url, type: 'normal', focused: false});
            const deadline = performance.now() + timeout;
            do {
                const tabs = await chrome.tabs.query({windowId: id});
                if (tabs.length === 1 && tabs[0].url === url && tabs[0].status === 'complete') {
                    return id;
                }
                await new Promise(resolve => setTimeout(resolve, 50));
            } while (performance.now() < deadline);
            throw new Error('The source window did not finish loading its fixture tab');
        }""",
        {"url": url, "timeout": timeout_ms},
    )


def wait_for_export_page(context, source_page, export_url, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        matches = [candidate for candidate in context.pages if candidate.url == export_url]
        if len(matches) > 1:
            raise SmokeFailure("More than one page matched the companion export window")
        if matches:
            matches[0].wait_for_load_state("domcontentloaded")
            return matches[0]
        # Let Playwright process page and navigation events while waiting for this exact URL.
        source_page.wait_for_timeout(50)
    raise SmokeFailure("The companion export window did not finish opening")


@contextmanager
def export_from_running_source(profile, destination, fixture_urls, home_url, port, timeout,
                               browser, secondary_url, source, set_zoom, hosted_input):
    report_stage(browser, "launch_preflight")
    edge_options = source.launch_options() if browser == "edge" else {}
    if hosted_input:
        source.require_hosted_input_desktop()
    elif source:
        if "ASTRA_DIAGNOSTIC_DESKTOP" not in os.environ:
            raise SmokeFailure("Run installed-browser fixtures through tests/isolated_checks.py")
        check_desktop()
    try:
        from playwright.sync_api import Error as PlaywrightError, sync_playwright
    except ImportError as error:
        raise SmokeFailure(
            "Run python -m pip install playwright and python -m playwright install chromium"
        ) from error

    timeout_ms = timeout * 1000
    try:
        with sync_playwright() as playwright:
            launch = (
                {
                    "channel": source.CHANNEL,
                    "headless": False,
                    "ignore_default_args": ["--disable-extensions"],
                    "args": ["--lang=en-US"],
                    **edge_options,
                }
                if source else {
                    "channel": "chromium",
                    "executable_path": os.environ.get("ASTRA_TEST_CHROMIUM") or None,
                    "headless": True,
                    "args": [f"--disable-extensions-except={COMPANION}",
                             f"--load-extension={COMPANION}"],
                }
            )
            report_stage(browser, "installed_browser_launch")
            context = playwright.chromium.launch_persistent_context(
                profile,
                chromium_sandbox=True,
                accept_downloads=True,
                proxy={"server": f"http://127.0.0.1:{port}", "bypass": "127.0.0.1"},
                timeout=timeout_ms,
                **launch,
            )
            with closing(context):
                context.set_default_timeout(timeout_ms)
                page = context.pages[0] if context.pages else context.new_page()
                installed_version = None
                install_type = None
                brands = None
                if source:
                    report_stage(browser, "disposable_profile")
                    installed_version = verify_disposable_profile(page, source, profile)
                    report_stage(browser, "extension_install")
                    install_companion(page, source, COMPANION, timeout)
                    for extra in context.pages:
                        if extra != page:
                            extra.close()

                def is_companion(worker):
                    return worker.url.startswith("chrome-extension://") and worker.url.endswith("/background.js")

                report_stage(browser, "extension_worker")
                worker = next((item for item in context.service_workers if is_companion(item)), None)
                if worker is None:
                    worker = context.wait_for_event("serviceworker", predicate=is_companion)
                manifest = worker.evaluate("() => chrome.runtime.getManifest()")
                assert_equal(manifest["manifest_version"], 3, "Loaded companion manifest version")
                assert_equal(manifest["name"], "Astra Migration Companion", "Loaded extension name")
                if source:
                    install_type = worker.evaluate("async () => (await chrome.management.getSelf()).installType")
                    assert_equal(install_type, "development", "Installed companion load type")

                report_stage(browser, "primary_window")
                if set_zoom:
                    set_zoom(page, TEST_DEFAULT_ZOOM)
                for index, url in enumerate(fixture_urls):
                    if index > 0:
                        page = context.new_page()
                    response = page.goto(url)
                    assert_equal(response.status if response else None, 200, "Chromium fixture response")

                user_agent = page.evaluate("navigator.userAgent")
                if source:
                    brands = page.evaluate("navigator.userAgentData.brands.map(({brand}) => brand)")
                    if source.LABEL not in brands:
                        raise SmokeFailure(f"Expected {source.LABEL} browser identity, found {brands!r}")
                fixture = source_fixture_tabs(worker, fixture_urls)
                window_id = fixture["window_id"]
                native_tab = None
                if browser == "edge" and os.environ.get("ASTRA_EDGE_NATIVE_NEW_TAB") == "1":
                    report_stage(browser, "native_tab")
                    # Finish the pinned, muted and collapsed workspace after the native probe.
                    native_tab = source.open_native_tab(worker, window_id, len(fixture_urls), timeout_ms)
                    print(f"ASTRA_EDGE_NATIVE_STATUS {native_tab['status']}", flush=True)
                    if default_status := native_tab.get("default_status"):
                        print(f"ASTRA_EDGE_DEFAULT_NATIVE_STATUS {default_status}", flush=True)
                    if native_tab["status"] != "observed":
                        raise SmokeFailure("The stock Edge New Tab page was unavailable for transfer")
                    report_stage(browser, "native_tab_fixture_identity")
                    if source_fixture_tabs(worker, fixture_urls) != fixture:
                        raise SmokeFailure("The native Edge probe changed the identity of a fixture tab")
                report_stage(browser, "configure_workspace")
                prepare_source_workspace(worker, fixture["tab_ids"])
                unselected_id = None
                if secondary_url:
                    report_stage(browser, "secondary_window")
                    unselected_id = open_source_window(worker, secondary_url, timeout_ms)
                    if not isinstance(unselected_id, int) or unselected_id == window_id:
                        raise SmokeFailure("The unselected fixture did not open in a distinct browser window")
                fixture_window_ids = [window_id] if unselected_id is None else [window_id, unselected_id]
                original_workspace = source_workspace_state(worker, fixture_window_ids)
                if unselected_id is not None:
                    selected, unselected = original_workspace
                    if (selected["type"] != "normal" or unselected["type"] != "normal"
                            or [tab["url"] for tab in unselected["tabs"]] != [secondary_url]):
                        raise SmokeFailure("The two fixture windows did not have their expected identities")
                if browser == "edge":
                    report_stage(browser, "source_tab_identity")
                    expected = list(zip(fixture["tab_ids"], fixture_urls, strict=True))
                    if native_tab is not None:
                        expected.append((native_tab["tab_id"], native_tab["address"]))
                    assert_equal([(tab["id"], tab["url"]) for tab in original_workspace[0]["tabs"]],
                                 expected, "Selected Edge source tab identities before export")
                origin = worker.url.removesuffix("/background.js")
                export_url = f"{origin}/export.html#{window_id}"

                # Open the production export page in its own window, as the toolbar action does.
                report_stage(browser, "export_window")
                worker.evaluate(
                    "url => chrome.windows.create({url, type: 'popup', width: 440, height: 650})",
                    export_url,
                )
                dialog = wait_for_export_page(context, page, export_url, timeout)
                report_stage(browser, "export_selection")
                dialog.locator("#profile-name").fill("Astra test profile")
                dialog.locator("#window-scope").select_option(value="selected")
                choices = dialog.locator("#window-choices input")
                window = dialog.locator(f'#window-choices input[value="{window_id}"]')
                offered_window_count = 2 if secondary_url else 1
                # The export page lists windows asynchronously after the scope changes.
                choices.nth(offered_window_count - 1).wait_for(state="visible")
                assert_equal(choices.count(), offered_window_count, "Offered source windows")
                assert_equal(window.is_checked(), True, "Selected source window")
                if secondary_url:
                    unselected = dialog.locator(f'#window-choices input[value="{unselected_id}"]')
                    assert_equal(unselected.is_checked(), True, "Initially selected second source window")
                    unselected.uncheck()
                search = dialog.locator("#search-engine")
                assert_equal(search.input_value(), "", "Initial companion search engine selection")
                search.select_option(value=TEST_SEARCH_ENGINE)
                home = dialog.locator("#home-page")
                assert_equal(home.input_value(), "", "Initial companion home page")
                home.fill(home_url)
                zoom = dialog.locator("#default-zoom")
                assert_equal(zoom.is_checked(), False, "Initial companion default zoom selection")
                if set_zoom:
                    zoom.check()
                report_stage(browser, "export_download")
                with dialog.expect_download() as started:
                    dialog.get_by_role("button", name="Download export", exact=True).click()
                download = started.value
                if not download.url.startswith(f"blob:{origin}/"):
                    raise SmokeFailure("The download did not come from the loaded companion")
                export_source = "edge" if browser == "edge" else "chrome"
                if not re.fullmatch(rf"astra-{export_source}-[\dTZ-]+\.json", download.suggested_filename):
                    raise SmokeFailure("The companion provided an unexpected download name")
                download.save_as(destination)

                def verify_source_workspace():
                    if source_workspace_state(dialog, fixture_window_ids) != original_workspace:
                        raise SmokeFailure("The source fixture's window, tab, or group state changed")

                report_stage(browser, "workspace_after_export")
                verify_source_workspace()
                metadata = {
                    "source_browser": browser,
                    "installed_browser_version": installed_version,
                    "source_user_agent": user_agent,
                    "source_user_agent_brands": brands,
                    "companion_version": manifest["version"],
                    "companion_install_type": install_type,
                    "suggested_filename": download.suggested_filename,
                    "offered_source_windows": offered_window_count,
                    "source_workspace_unchanged_after_export": True,
                    **({
                        "native_edge_tab_status": native_tab["status"] if native_tab else "not_requested",
                        "native_edge_default_tab_status": native_tab["default_status"] if native_tab else None,
                        "native_edge_source_address": native_tab["address"] if native_tab else None,
                        "native_edge_open_method": native_tab["method"] if native_tab else None,
                    } if browser == "edge" else {}),
                }
                yield metadata, page, verify_source_workspace
    except PlaywrightError as error:
        raise SmokeFailure(f"{browser} companion round trip failed: {error}") from error


def request_from_source(page, server, fixture_url, probe_path, timeout):
    assert_equal(page.url, fixture_url, "Source tab still open on its fixture page")
    assert_equal(server.counts().get(probe_path, 0), 0, "Source probe requests before fetch")
    status = page.evaluate(
        """async ({path, timeoutMs}) => {
            const response = await fetch(path, {cache: 'no-store', signal: AbortSignal.timeout(timeoutMs)});
            return response.status;
        }""",
        {"path": probe_path, "timeoutMs": max(1, int(timeout * 1000))},
    )
    assert_equal(status, 200, "Running source tab fetched its probe")
    assert_equal(server.counts().get(probe_path, 0), 1, "Source probe requests after fetch")


def verify_zoom(value, description):
    if not isinstance(value, (float, int)) or not isclose(value, TEST_DEFAULT_ZOOM):
        raise SmokeFailure(f"{description} mismatch. Expected {TEST_DEFAULT_ZOOM}, found {value!r}")


def verify_export(path, urls, home_url, browser, include_zoom, native_blank=False):
    data = json.loads(path.read_bytes())
    assert_equal((data["version"], data["source"]), (1, "edge" if browser == "edge" else "chrome"),
                 "Companion JSON format")
    assert_equal(data.get("profileName"), "Astra test profile", "Exported profile label")
    assert_equal(data.get("searchEngine"), TEST_SEARCH_ENGINE, "Exported search engine")
    assert_equal(data.get("homePage"), home_url, "Exported home page")
    if include_zoom:
        verify_zoom(data.get("defaultZoomFactor"), "Exported default zoom")
    else:
        assert_equal(data.get("defaultZoomFactor"), None, "Unselected default zoom")
    assert_equal(len(data["windows"]), 1, "Exported window count")
    assert_equal([data[key] for key in ("bookmarks", "history", "extensions")], [[], [], []],
                 "Default export categories")
    window = data["windows"][0]
    assert_equal(window["focused"], True, "Exported source focus")
    if len(window.get("bounds", [])) != 4 or min(window["bounds"][2:]) <= 0:
        raise SmokeFailure("The export did not contain valid source window bounds")

    tabs = window["tabs"]
    trailing_flags = [False] if native_blank else []
    assert_equal([tab["url"] for tab in tabs], urls + (["about:blank"] if native_blank else []),
                 "Exported address order")
    assert_equal([tab["active"] for tab in tabs], [True, False, False] + trailing_flags,
                 "Exported active state")
    assert_equal([tab["pinned"] for tab in tabs], [True, False, False] + trailing_flags,
                 "Exported pinned state")
    assert_equal([tab["muted"] for tab in tabs], [False, False, True] + trailing_flags,
                 "Exported muted state")
    expected_titles = [SOURCE_FIXTURE_TITLE] * len(urls) + ([""] if native_blank else [])
    assert_equal([tab["title"] for tab in tabs], expected_titles, "Exported titles")
    assert_equal(len(window["groups"]), 1, "Exported group count")
    group = window["groups"][0]
    assert_equal((group["title"], group["color"], group["collapsed"]),
                 (GROUP_TITLE, "purple", True), "Exported group metadata")
    expected_groups = [-1, group["id"], group["id"]] + ([-1] if native_blank else [])
    assert_equal([tab["groupId"] for tab in tabs], expected_groups, "Exported group membership")
    return window


def verify_session(rows, checkpoint, exported_window, *, expect_rendered_title=False):
    exported_tabs = exported_window["tabs"]
    urls = [tab["url"] for tab in exported_tabs if tab["url"] != "about:blank"]
    imported = [
        (owner, tab) for (kind, owner, _), tab in sorted(rows.items())
        if kind == 4 and tab["url"] in urls
    ]
    assert_equal([tab["url"] for _, tab in imported], urls, "Persisted imported address order")
    owners = {owner for owner, _ in imported}
    assert_equal(len(owners), 1, "Persisted imported window count")
    owner = owners.pop()
    tabs = [tab for (kind, window, _), tab in sorted(rows.items()) if kind == 4 and window == owner]
    stored_urls = ["" if tab["url"] == "about:blank" else tab["url"] for tab in exported_tabs]
    assert_equal([tab["url"] for tab in tabs], stored_urls, "Persisted imported window contents")
    header = rows[(3, 0, owner)]
    assert_equal(header["active"], tabs[0]["id"], "Persisted imported active tab")
    bounds = header.get("bounds")
    if not bounds or len(bounds) != 4 or min(bounds[2:]) <= 0:
        raise SmokeFailure("The imported window did not persist valid geometry")
    for key in ("pinned", "muted"):
        assert_equal([tab[key] for tab in tabs], [tab[key] for tab in exported_tabs],
                     f"Persisted imported {key}")
    for tab, exported in zip(tabs, exported_tabs):
        if expect_rendered_title and tab["id"] == header["active"] and tab["title"] == RESTORED_FIXTURE_TITLE:
            continue
        assert_equal(tab["title"], exported["title"], "Persisted imported title")

    groups = [group for (kind, window, _), group in rows.items() if kind == 5 and window == owner]
    assert_equal(len(groups), 1, "Persisted imported group count")
    assert_equal((groups[0]["name"], groups[0]["color"], groups[0]["collapsed"]),
                 (GROUP_TITLE, "#9D39F3", True), "Persisted imported group metadata")
    memberships = [None if tab["groupId"] == -1 else groups[0]["id"] for tab in exported_tabs]
    assert_equal([tab["group"] for tab in tabs], memberships, "Persisted imported group membership")
    if checkpoint is None:
        raise SmokeFailure("The import did not persist a rollback checkpoint")
    return bounds


def astra_load_failure(astra, frame, expected_url, profile, native_error):
    if native_error is not None:
        message = str(native_error).removeprefix("Astra reported a native startup error: ")
        if message.startswith(("WebView2 startup failed", "WebView2 could not start")):
            return "environment_startup_failed"
        if message.startswith(("WebView2 tab setup failed", "Unable to create this tab.")):
            return "controller_setup_failed"
        if message == "Could not open this address.":
            return "navigation_call_failed"
        return "other_native_error"
    if astra.process.poll() is not None:
        return "astra_exited"
    if frame is None:
        return "active_frame_not_found"
    if not astra.owns(frame):
        return "active_frame_disappeared"
    is_iconic = bind(ctypes.WinDLL("user32.dll"), "IsIconic", wintypes.BOOL, wintypes.HWND)
    if is_iconic(frame):
        return "active_frame_minimized"
    if not astra.native.visible(frame):
        return "active_frame_hidden"
    state = astra.state(frame)
    if state is None or state[1] != expected_url:
        return "active_address_changed"
    if state[0] == "View unavailable. Reload to retry. — Astra":
        return "view_unavailable"
    if state[0] == "Tab unavailable — press F5 to retry — Astra":
        return "controller_setup_failed"
    if not (profile / "profiles" / "Default" / "WebView2").is_dir():
        return "webview_data_directory_missing"
    return "no_terminal_ui_state"


def report_astra_load_failure(browser, astra, frame, url, profile, native_error, server, source_visits):
    if browser != "edge":
        return
    # Report only fixed enums. Raw window titles and native dialog text stay in scratch.
    try:
        status = astra_load_failure(astra, frame, url, profile, native_error)
    except (OSError, SmokeFailure):
        status = "ui_probe_failed"
    requests = Counter(server.counts()) - source_visits
    requests.pop(SOURCE_PREVIEW_PATH, None)
    if set(requests) - {urlsplit(url).path}:
        request_status = "unexpected_fixture_request"
    elif requests:
        request_status = "active_fixture_request"
    else:
        request_status = "no_fixture_request"
    print(f"ASTRA_EDGE_ASTRA_STATUS {status} {request_status}", flush=True)


def run(exe, out, timeout, observe, browser="chromium", *, hosted_input=False):
    report_stage(browser, "fixture_workspace")
    installed = installed_source(browser)
    set_zoom = getattr(installed, "set_default_zoom", None) if installed else set_chrome_zoom
    include_zoom = set_zoom is not None
    with disposable_workspace() as workspace, run_server() as server, ExitStack() as source_lifetime:
        urls = [server.url(path) for path in FIXTURE_PATHS]
        home_url = server.url(HOME_PATH)
        secondary_url = server.url(UNSELECTED_WINDOW_PATH) if installed else None
        export = out / "companion-export.json"
        source, source_page, verify_source_workspace = source_lifetime.enter_context(export_from_running_source(
            workspace / browser, export, urls, home_url, server.server_port, timeout,
            browser, secondary_url, installed, set_zoom, hosted_input,
        ))
        report_stage(browser, "export_contents")
        original_export_sha256 = sha256(export)
        native_edge_tab = bool(source.get("native_edge_source_address"))
        window = verify_export(export, urls, home_url, browser, include_zoom, native_edge_tab)
        if browser == "edge":
            print("ASTRA_EDGE_CHECKPOINT source_group_pin_verified", flush=True)
        source_visits = Counter(server.counts())
        expected_paths = {urlsplit(url).path for url in urls}
        if secondary_url:
            expected_paths.add(urlsplit(secondary_url).path)
        assert_equal(set(source_visits), expected_paths, "Pages requested by the source browser")
        tab_count = len(window["tabs"])
        print(f"PASS  {browser} downloaded a companion export for three loopback tabs and preferences",
              flush=True)

        active_path = urlsplit(urls[0]).path
        expect_rendered_title = browser == "edge"
        if expect_rendered_title:
            # The source export retains its original title. A distinct response
            # title ties an Astra-owned frame to this later document load.
            server.expect_restored_documents({active_path})

        report_stage(browser, "astra_startup")
        profile = workspace / "astra"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        # Evergreen WebView2 can need extra time for its first view on a clean VM.
        astra_timeout = max(timeout, 25) if browser == "edge" else timeout
        astra = WizardBrowser(exe, profile, out, server.server_port, astra_timeout)
        try:
            welcome = astra.dialog("Astra setup")
            original, baseline_checkpoint = astra.wait("the original SQLite session", lambda: read_session(database))
            assert_equal(baseline_checkpoint, None, "Initial import checkpoint")
            if original[(0, 0, 0)]["search"] == TEST_SEARCH_ENGINE:
                raise SmokeFailure("The round-trip provider must differ from the initial Astra setting")
            initial_settings = original[(0, 0, 0)]
            if initial_settings["home"] == home_url:
                raise SmokeFailure("The round-trip home page must differ from the initial Astra setting")
            if include_zoom and isclose(initial_settings["default_zoom"], TEST_DEFAULT_ZOOM):
                raise SmokeFailure("The round-trip zoom must differ from the initial Astra setting")
            report_stage(browser, "astra_preview")
            astra.click_task(welcome, CHOOSE_FILE)
            astra.choose_export(export)
            select = astra.dialog(SELECT_TITLE)
            request_from_source(source_page, server, urls[-1], SOURCE_PREVIEW_PATH, timeout)
            brand = installed.LABEL if installed else CHROME.LABEL
            expected_source = f"Source: {brand} · Astra test profile"
            labels = [astra.edit_text(child) for child in astra.owned_windows(select)
                      if astra.class_of(child).lower() == "static"]
            if not any(expected_source in label.splitlines() for label in labels):
                raise SmokeFailure("The Astra preview did not identify the expected source browser and profile")
            workspace_label = astra.category(select, WORKSPACE, initially_checked=True)
            assert_equal(astra.edit_text(workspace_label).replace("&", ""),
                         f"Workspace · {tab_count} tabs, 1 windows, 1 groups", "Astra workspace preview")
            home = urlsplit(home_url)
            preferences = [
                (SEARCH_ENGINE, "search engine", TEST_SEARCH_ENGINE),
                (HOME_PAGE, "home page", f"{home.scheme}://{home.netloc}"),
            ]
            imported_report = [
                f"Window 1 · {tab_count} tabs, 1 group, 1 pinned, 1 muted",
                f"Default search engine · {TEST_SEARCH_ENGINE} · Applied",
                "Home page · Applied",
            ]
            if include_zoom:
                preferences.append((DEFAULT_ZOOM, "default zoom", f"{TEST_DEFAULT_ZOOM:.0%}"))
                imported_report.append(f"Default zoom · {TEST_DEFAULT_ZOOM:.0%} · Applied")
            for control_id, description, value in preferences:
                checkbox = astra.category(select, control_id, initially_checked=False)
                if value not in astra.edit_text(checkbox).replace("&", ""):
                    raise SmokeFailure(f"The wizard did not show the exported {description}")
                astra.click_checkbox(select, control_id, initially_checked=False)
            astra.post(astra.control(select, IDOK), BM_CLICK)
            report_stage(browser, "astra_restore")
            astra.click_task(astra.dialog(REVIEW_TITLE), COMMIT)
            report_stage(browser, "astra_report")
            astra.verify_report(imported_report, ["Astra test profile", GROUP_TITLE, home_url, *urls])

            def committed_session():
                session = read_session(database)
                return session if session and session[1] else None

            report_stage(browser, "astra_session")
            rows, checkpoint = astra.wait("the imported SQLite session", committed_session)
            bounds = verify_session(rows, checkpoint, window, expect_rendered_title=expect_rendered_title)
            if browser == "edge":
                print("ASTRA_EDGE_CHECKPOINT destination_group_pin_verified", flush=True)
            if secondary_url and any(tab["url"] == secondary_url for (kind, _, _), tab in rows.items() if kind == 4):
                raise SmokeFailure("The unselected source window reached Astra's session")
            imported_settings = rows[(0, 0, 0)]
            imported_search_engine = imported_settings["search"]
            assert_equal(imported_search_engine, TEST_SEARCH_ENGINE, "Persisted imported search engine")
            imported_home_page = imported_settings.get("home")
            imported_default_zoom = imported_settings.get("default_zoom")
            assert_equal(imported_home_page, home_url, "Persisted imported home page")
            if include_zoom:
                verify_zoom(imported_default_zoom, "Persisted imported default zoom")
            else:
                assert_equal(imported_default_zoom, initial_settings["default_zoom"], "Unselected Astra zoom")

            def imported_frame():
                for frame in astra.frames():
                    if (state := astra.state(frame)) and state[1] == urls[0]:
                        return frame
                return None

            frame = None

            def active_document_loaded():
                nonlocal frame
                current_frame = imported_frame()
                if current_frame is None:
                    return False
                if frame is None:
                    report_stage(browser, "astra_active_tab")
                frame = current_frame
                if server.counts().get(active_path, 0) <= source_visits[active_path]:
                    return False
                return not expect_rendered_title or astra.caption(frame) == f"{RESTORED_FIXTURE_TITLE} — Astra"

            try:
                report_stage(browser, "astra_active_frame")
                astra.wait("the imported window to load its active tab", active_document_loaded)
            except SmokeFailure:
                try:
                    require_no_startup_error(astra)
                except SmokeFailure as native_error:
                    report_stage(browser, "astra_runtime_error")
                    report_astra_load_failure(
                        browser, astra, frame, urls[0], profile, native_error, server, source_visits,
                    )
                    raise
                report_astra_load_failure(
                    browser, astra, frame, urls[0], profile, None, server, source_visits,
                )
                raise
            time.sleep(observe)
            report_stage(browser, "source_after_import")
            request_from_source(source_page, server, urls[-1], SOURCE_IMPORTED_PATH, timeout)
            report_stage(browser, "workspace_after_import")
            verify_source_workspace()
            astra.ensure_running()
            source_visits.update((SOURCE_PREVIEW_PATH, SOURCE_IMPORTED_PATH))
            astra_visits = Counter(server.counts()) - source_visits
            assert_equal(set(astra_visits), {active_path}, "Pages requested by Astra after import")
        finally:
            astra.cleanup()

        report_stage(browser, "source_shutdown")
        source_lifetime.close()
        if browser == "edge":
            report_stage(browser, "unsigned_profile")
            installed.verify_hosted_profile(workspace / browser)

        report_stage(browser, "export_integrity")
        if sha256(export) != original_export_sha256:
            raise SmokeFailure("Astra changed the source export file during import")
        if hosted_input:
            installed.require_hosted_input_desktop()
        print("PASS  Astra saved the export and loaded only the active tab while the source stayed open",
              flush=True)
        return {
            **source,
            "export": export.name,
            "export_sha256": original_export_sha256,
            "source_workspace_unchanged_after_import": True,
            "source_export_bytes_unchanged_after_import": True,
            "tabs": tab_count,
            **({
                "native_edge_tab_transferred": native_edge_tab,
                "desktop": HOSTED_INPUT_DESKTOP if hosted_input else ISOLATED_DESKTOP,
            } if browser == "edge" else {}),
            "source_profile_label": "Astra test profile",
            "selected_source_windows": 1,
            "source_window_bounds": window["bounds"],
            "imported_window_bounds": bounds,
            "imported_search_engine": imported_search_engine,
            "imported_home_page": imported_home_page,
            "imported_default_zoom_factor": imported_default_zoom,
            "source_remained_open_during_import": True,
            "source_request_during_preview": SOURCE_PREVIEW_PATH,
            "source_request_after_import": SOURCE_IMPORTED_PATH,
            "source_requests_by_path": dict(source_visits),
            **({"chromium_requests_by_path": dict(source_visits)} if browser == "chromium" else {}),
            "imported_preference_categories": [description for _, description, _ in preferences],
            "astra_requests_by_path": dict(astra_visits),
            **({"astra_active_document_verified": True} if expect_rendered_title else {}),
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
    parser.add_argument("--source-browser", choices=("chromium", "chrome", "edge"), default="chromium")
    parser.add_argument("--hosted-edge-input", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.hosted_edge_input and args.source_browser != "edge":
        parser.error("The hosted input desktop is available only for the Edge round trip")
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
        result = run(exe, out, args.timeout, args.observe_seconds, args.source_browser,
                     hosted_input=args.hosted_edge_input)
        report = {"executable": str(exe), "sha256": sha256(exe), **result}
        (out / "roundtrip-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    except (OSError, SmokeFailure, subprocess.TimeoutExpired, ValueError) as error:
        parser.exit(1, f"FAIL  {error}\n")


if __name__ == "__main__":
    main()
