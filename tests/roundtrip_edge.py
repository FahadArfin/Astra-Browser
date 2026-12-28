"""Microsoft Edge configuration for the installed-browser round-trip fixture."""

import json
import os
from pathlib import Path
import re
import winreg

from smoke import SmokeFailure


CHANNEL = "msedge"
LABEL = "Microsoft Edge"
EXTENSIONS_URL = "edge://extensions/"
VERSION_URL = "edge://version/"

# Edge ships different extensions manager layouts across releases and rollouts.
DEVELOPER_TOGGLE = (
    "#dev-mode-switch:visible, #dev-switch:visible, "
    "label[for='developer-mode']:visible, #devMode:visible"
)
LOAD_UNPACKED = (
    "[data-action='load-unpacked']:visible, fluent-button[title='Load unpacked']:visible, "
    "#dev-mode-buttons button[title='Load unpacked']:visible, #loadUnpacked:visible"
)

HOSTED_EXECUTABLE = "ASTRA_EDGE_HOSTED_EXECUTABLE"
PROFILE_DIRECTORY = "Default"
POLICIES = {
    "BrowserSignin": 0,
    "ImplicitSignInEnabled": 0,
    "NonRemovableProfileEnabled": 0,
    "SyncDisabled": 1,
    "HideFirstRunExperience": 1,
}


def require_hosted_input_desktop():
    from hosted_display import hosted
    from web_motion_live import require_input_desktop

    if (not hosted(os.environ, scope="edge-input")
            or not os.environ.get(HOSTED_EXECUTABLE)
            or os.environ.get("ASTRA_EDGE_NATIVE_NEW_TAB") != "0"):
        raise SmokeFailure("The input desktop requires the dedicated hosted Edge workflow job")
    require_input_desktop()


def launch_options():
    if HOSTED_EXECUTABLE not in os.environ:
        if os.environ.get("ASTRA_EDGE_OFFLINE_GUEST") != "1":
            raise SmokeFailure(
                "Use the hosted Edge launcher on a GitHub-hosted Windows runner, "
                "or attest to a disposable offline Windows guest with a local test account "
                "and no connected accounts using ASTRA_EDGE_OFFLINE_GUEST=1."
            )
        return {}

    if (os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_OS") != "Windows"
            or not re.fullmatch(r"[0-9]+", os.environ.get("GITHUB_RUN_ID", ""))):
        raise SmokeFailure("Hosted Edge requires a GitHub-hosted Windows runner")

    executable = Path(os.environ[HOSTED_EXECUTABLE]).resolve(strict=True)
    installed_paths = {
        (Path(os.environ[name]) / "Microsoft/Edge/Application/msedge.exe").resolve()
        for name in ("ProgramFiles(x86)", "ProgramFiles", "ProgramW6432")
        if os.environ.get(name)
    }
    if executable not in installed_paths or not executable.is_file():
        raise SmokeFailure("Hosted Edge executable was outside the installed application directory")

    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Policies\Microsoft\Edge",
                            access=winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as policy:
            for name, value in POLICIES.items():
                if winreg.QueryValueEx(policy, name) != (value, winreg.REG_DWORD):
                    raise SmokeFailure("Hosted Edge sign-in and sync policies were not in effect")
    except OSError as error:
        raise SmokeFailure("Hosted Edge sign-in and sync policies could not be verified") from error

    return {
        "executable_path": executable,
        "args": ["--lang=en-US", "--disable-quic",
                 "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1"],
    }


def verify_hosted_profile(profile):
    """Read only the fixture's newly generated profile after the browser exits."""
    if HOSTED_EXECUTABLE not in os.environ:
        return
    preferences = json.loads((profile / PROFILE_DIRECTORY / "Preferences").read_text(encoding="utf-8"))
    state = json.loads((profile / "Local State").read_text(encoding="utf-8"))
    default = state["profile"]["info_cache"][PROFILE_DIRECTORY]
    if preferences.get("account_info") or any(default.get(name) for name in (
        "user_name", "gaia_id", "is_consented_primary_account", "edge_account_id",
    )):
        raise SmokeFailure("The hosted test's disposable Edge profile contained account state")
    print("PASS  hosted Edge fixture profile had no signed-in account", flush=True)


def open_native_tab(worker, window_id, index, timeout_ms):
    """Try the stock New Tab page in the dedicated diagnostic workspace."""
    from playwright.sync_api import Error as PlaywrightError, TimeoutError as PlaywrightTimeoutError

    try:
        return worker.evaluate(
            """async ({windowId, index, timeout}) => {
                const classify = (tab, active) => {
                    if (!tab) return 'closed';
                    if (tab.windowId !== windowId || tab.index !== index || tab.active !== active ||
                        tab.pinned || tab.groupId !== -1) return 'different_layout';
                    if (tab.pendingUrl || !tab.url || tab.url === 'about:blank') return 'not_committed';
                    if (tab.url === 'edge://newtab' || tab.url === 'edge://newtab/') return 'observed';
                    const address = new URL(tab.url);
                    if (address.protocol === 'chrome-error:') return 'navigation_error';
                    if (address.origin === 'https://ntp.msn.com') return 'msn_new_tab_origin';
                    if (address.protocol === 'https:') return 'different_https_origin';
                    return /^(edge|chrome):/.test(tab.url) ? 'different_internal_address' : 'different_address';
                };
                let phase = 'query_tabs_failed';
                let defaultStatus;
                try {
                    const original = await chrome.tabs.query({windowId});
                    const selected = original.find(tab => tab.active);
                    if (!selected) return {status: 'no_active_fixture_tab'};
                    phase = 'create_tab_failed';
                    const tab = await chrome.tabs.create({windowId, index, active: true});
                    const id = tab?.id;
                    if (!Number.isInteger(id) || original.some(previous => previous.id === id)) {
                        return {status: 'invalid_probe_tab_id'};
                    }
                    const findProbe = async () => (await chrome.tabs.query({windowId})).find(tab => tab.id === id);
                    phase = 'read_probe_failed';
                    const observe = async (active, budget) => {
                        const deadline = performance.now() + budget;
                        let status;
                        do {
                            status = classify(await findProbe(), active);
                            if (status === 'observed' || status === 'closed') return status;
                            await new Promise(resolve => setTimeout(resolve, 50));
                        } while (performance.now() < deadline);
                        return status;
                    };
                    let method = 'default_new_tab';
                    defaultStatus = await observe(true, timeout);
                    let status = defaultStatus;
                    if (status !== 'observed' && status !== 'closed' && status !== 'different_layout') {
                        // Some releases navigate a new tab directly to a web page. Try the
                        // stock internal route and still require the extension to observe it.
                        method = 'internal_address';
                        phase = 'navigate_internal_failed';
                        await chrome.tabs.update(id, {url: 'edge://newtab/'});
                        phase = 'read_internal_failed';
                        status = await observe(true, timeout);
                    }
                    if (status !== 'observed') return {status, default_status: defaultStatus};

                    phase = 'restore_selection_failed';
                    await chrome.tabs.update(selected.id, {active: true});
                    phase = 'read_retained_tab_failed';
                    status = await observe(false, Math.min(1000, timeout));
                    if (status !== 'observed') return {status, default_status: defaultStatus};
                    const retained = await findProbe();
                    status = classify(retained, false);
                    if (status !== 'observed') return {status, default_status: defaultStatus};
                    return {status, default_status: defaultStatus, address: retained.url, tab_id: id, method};
                } catch {
                    // A diagnostic failure closes this entire disposable browser context.
                    return {status: phase, default_status: defaultStatus};
                }
            }""",
            {"windowId": window_id, "index": index, "timeout": min(timeout_ms, 4_000)},
        )
    except PlaywrightTimeoutError:
        return {"status": "evaluation_timeout"}
    except PlaywrightError as error:
        status = "target_closed" if type(error).__name__ == "TargetClosedError" else "evaluation_failed"
        return {"status": status}
