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
POLICIES = {
    "BrowserSignin": 0,
    "ImplicitSignInEnabled": 0,
    "NonRemovableProfileEnabled": 0,
    "SyncDisabled": 1,
    "HideFirstRunExperience": 1,
}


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
    preferences = json.loads((profile / "Default" / "Preferences").read_text(encoding="utf-8"))
    state = json.loads((profile / "Local State").read_text(encoding="utf-8"))
    default = state["profile"]["info_cache"]["Default"]
    if preferences.get("account_info") or any(default.get(name) for name in (
        "user_name", "gaia_id", "is_consented_primary_account", "edge_account_id",
    )):
        raise SmokeFailure("The hosted test's disposable Edge profile contained account state")
    print("PASS  hosted Edge fixture profile had no signed-in account", flush=True)


def open_native_tab(worker, window_id, index, timeout_ms):
    """Try the stock new-tab page and restore the selected fixture tab."""
    return worker.evaluate(
        """async ({windowId, index, timeout}) => {
            const [selected] = await chrome.tabs.query({windowId, active: true});
            if (!selected) throw new Error('The native Edge new-tab fixture has no selected tab');
            // Give Edge a foreground tab while its internal navigation commits.
            const {id} = await chrome.tabs.create({windowId, index, active: true});
            const classify = (tab, active) => {
                if (tab.windowId !== windowId || tab.index !== index || tab.active !== active ||
                    tab.pinned || tab.groupId !== -1) return 'different_layout';
                if (tab.url === 'edge://newtab' || tab.url === 'edge://newtab/') return 'observed';
                if (!tab.url || tab.url === 'about:blank') return 'not_committed';
                return /^(edge|chrome):/.test(tab.url) ? 'different_internal_address' : 'different_address';
            };
            let keepTab = false;
            try {
                const deadline = performance.now() + timeout;
                let status;
                do {
                    status = classify(await chrome.tabs.get(id), true);
                    if (status === 'observed') break;
                    await new Promise(resolve => setTimeout(resolve, 50));
                } while (performance.now() < deadline);
                if (status !== 'observed') return {status};

                await chrome.tabs.update(selected.id, {active: true});
                const tab = await chrome.tabs.get(id);
                status = classify(tab, false);
                if (status !== 'observed') return {status};
                keepTab = true;
                return {status, address: tab.url, tab_id: id};
            } finally {
                if (!keepTab) {
                    try {
                        await chrome.tabs.remove(id);
                    } finally {
                        await chrome.tabs.update(selected.id, {active: true});
                    }
                }
            }
        }""",
        {"windowId": window_id, "index": index, "timeout": min(timeout_ms, 4_000)},
    )
