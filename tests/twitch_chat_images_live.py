"""Check Astra’s native still-emote opt-in on public Twitch chat in a disposable Windows profile."""

import argparse
import ctypes
import json
from pathlib import Path
from secrets import token_hex
import sys
import time

from twitch_chat_reclaim_live import owned_page, loopback_controls, runner
from decoder import DiagnosticError
from isolated_desktop import run_on_desktop
from msaa_live import click_main_menu


TITLE = "Emote images in Twitch chat"
WM_CHAR, WM_COMMAND = 0x0102, 0x0111
WM_GETTEXT, WM_GETTEXTLENGTH = 0x000D, 0x000E
LB_GETCOUNT, LB_GETTEXTLEN, LB_GETTEXT, LB_SETCURSEL = 0x018B, 0x018A, 0x0189, 0x0186
IDOK, IDCANCEL, GW_OWNER = 1, 2, 4
CASES = {
    "bttv": ("BetterTTV", "lirik", "lirikL", "https://cdn.betterttv.net/emote/5f9847e76f583802e389d9f6/1x"),
    "7tv": ("7TV", "ninja", "SUSSY", "https://cdn.7tv.app/emote/01F8G9MDAR0009YQPYZYCKHYKQ/1x_static.webp"),
}

# Only the local sample enters the DOM. It is outside Twitch’s chat composer
# and is never sent to the network as a chat message. The production renderer
# is enabled and disabled through Astra's native Streaming tools menu.
SAMPLE = r"""(function (path, key, code, url, anonymous) {
    if (location.origin !== 'https://www.twitch.tv' || location.pathname !== path ||
        window.top !== window || window[key]) return false;
    const selector = '[data-test-selector="chat-scrollable-area__message-container"]';
    const root = document.querySelector(selector);
    const composerSelector = '[data-a-target="chat-input"]';
    const composer = document.querySelector(composerSelector);
    if (!root || !composer || document.readyState !== 'complete') return false;
    const output = '[data-astra-chat-emote-output]';
    const body = document.createElement('span');
    body.setAttribute('data-a-target', 'chat-line-message-body');
    const sample = document.createElement('span');
    sample.setAttribute('data-a-target', 'chat-message-text');
    sample.append(code + ' ' + code + ',');
    const text = sample.firstChild;
    const link = document.createElement('a');
    link.textContent = code;
    body.append(sample, link);
    root.append(body);
    const organic = new WeakSet();
    let organicCount = 0;
    window[key] = () => {
        const current = root.contains(body) && document.querySelector(selector) === root &&
            location.origin === 'https://www.twitch.tv' && location.pathname === path;
        if (!current) return {current: false};
        const images = [...root.querySelectorAll(output + ' img')];
        for (const image of images) {
            const assetUrl = new URL(image.currentSrc || image.src);
            if (image.naturalWidth > 0 && !body.contains(image) && !organic.has(image) &&
                assetUrl.origin === new URL(url).origin) {
                organic.add(image);
                organicCount += 1;
            }
        }
        const image = body.querySelector(output + ' img');
        const resources = performance.getEntriesByName(url, 'resource').length;
        return {
            current, resources,
            sameOriginal: sample.firstChild === text && sample.textContent === code + ' ' + code + ',',
            visibleOriginal: getComputedStyle(sample).display !== 'none',
            composerUnchanged: document.querySelector(composerSelector) === composer,
            linkUnchanged: link.textContent === code && !link.firstElementChild,
            punctuationUnchanged: sample.nextElementSibling?.textContent === ' ' + code + ',',
            decoded: Boolean(image && image.naturalWidth > 0 && image.currentSrc === url &&
                image.alt === code && image.referrerPolicy === 'no-referrer' &&
                (anonymous ? image.crossOrigin === 'anonymous' : image.crossOrigin === null)),
            outputCount: root.querySelectorAll(output).length,
            organicCount,
            organicTextPresent: [...root.querySelectorAll('[data-a-target="chat-message-text"]')]
                .some(fragment => !body.contains(fragment)),
        };
    };
    return true;
})"""


def require(value, message):
    if not value:
        raise DiagnosticError(message)
    return value


class Native:
    def __init__(self, job, frame, deadline):
        self.job = job
        self.frame = frame
        self.deadline = deadline

    def wait(self, describe, check, seconds=3):
        remaining = min(seconds, self.deadline - time.monotonic())
        return require(runner.wait_for(check, remaining, 0.07), f"Timed out observing {describe}")

    def windows(self, window_class):
        job = self.job
        require(job.process.pid in job.pids(), "The disposable Astra process exited")
        found = []

        @job.api.callback
        def visit(hwnd, _):
            if (job.api.pid(hwnd) == job.process.pid and job.api.visible(hwnd)
                    and job.api.class_name(hwnd) == window_class):
                found.append(hwnd)
            return True

        job.api.enum_windows(visit, 0)
        return found

    def control(self, dialog, kind, identifier):
        child = self.job.api.find_child(dialog, None, kind, None)
        if child and self.job.api.control_id(child) == identifier:
            return child
        return None

    def find_dialog(self, title, kind, identifier):
        api = self.job.api
        for window in self.windows("#32770"):
            if (api.get_window(window, GW_OWNER) == self.frame and self.job.owned_title(window) == title
                    and self.control(window, kind, identifier)):
                return window
        return None

    def post(self, hwnd, message, value=0, extra=0):
        require(self.job.post_owned(hwnd, message, value, extra), "Could not use a job-owned Astra control")

    def require_owned(self, hwnd):
        job = self.job
        require(job.api.pid(hwnd) == job.process.pid and job.process.pid in job.pids(),
                "The native control was outside disposable Astra")

    def send(self, hwnd, message, value=0, extra=0):
        self.require_owned(hwnd)
        result = ctypes.c_size_t()
        require(self.job.api.send(hwnd, message, value, extra, 0x23, 500, ctypes.byref(result)),
                "A job-owned Astra control did not respond")
        return ctypes.c_ssize_t(result.value).value

    def text_control(self, dialog):
        edit = require(self.control(dialog, "Edit", 100), "The Astra prompt had no detail text")
        length = self.send(edit, WM_GETTEXTLENGTH)
        require(0 < length < 4096, "The Astra prompt detail had an unexpected length")
        value = ctypes.create_unicode_buffer(length + 1)
        require(self.send(edit, WM_GETTEXT, len(value), ctypes.addressof(value)) > 0,
                "Could not read the Astra prompt detail")
        return value.value

    def select(self, title, label=None):
        dialog = self.wait(title, lambda: self.find_dialog(title, "ListBox", 102))
        box = require(self.control(dialog, "ListBox", 102), "The native picker has no choices")
        count = self.send(box, LB_GETCOUNT)
        if label is None:
            require(count == 1, "Media controls did not contain exactly one disposable tab")
            index = 0
        else:
            require(0 < count <= 32, "The native picker had an unexpected number of choices")
            matches = []
            for index in range(count):
                length = self.send(box, LB_GETTEXTLEN, index)
                require(0 < length < 4096, "The native picker contained an invalid label")
                row = ctypes.create_unicode_buffer(length + 1)
                require(self.send(box, LB_GETTEXT, index, ctypes.addressof(row)) == length,
                        "Could not read a native picker label")
                if row.value == label:
                    matches.append(index)
            require(len(matches) == 1, "Astra's streaming picker is missing the expected action")
            index = matches[0]
        require(self.send(box, LB_SETCURSEL, index) == index, "Could not select the streaming action")
        self.post(dialog, WM_COMMAND, IDOK)

    def open_emote_menu(self, choice):
        click_main_menu(self, self.frame)
        main = self.wait("Astra's main menu", lambda: next(iter(self.windows("#32768")), None))
        self.post(main, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait("Astra's Tools submenu", lambda: next(
            (item for item in self.windows("#32768") if item != main), None))
        self.post(tools, WM_CHAR, ord("m"), 1)  # &Media controls
        self.select("Control media on a tab")
        self.select("Media controls", "Streaming tools…")
        self.select("Streaming tools", "Show emote images in Twitch chat…")
        self.select(TITLE, choice)

    def detail(self, seconds=3):
        prompt = self.wait(TITLE, lambda: self.find_dialog(TITLE, "Edit", 100), seconds)
        return prompt, self.text_control(prompt)

    def close(self, hwnd, action=IDOK):
        self.post(hwnd, WM_COMMAND, action)
        self.wait("the Astra prompt to close", lambda: hwnd not in self.windows("#32770"))


def exercise(job, frame, local, port, case, report, deadline):
    provider, channel, code, asset = CASES[case]
    path = f"/popout/{channel}/chat"
    key = "__astraEmoteSample_" + token_hex(16)
    config = ",".join(json.dumps(value) for value in (path, key, code, asset, case == "7tv"))
    fixture = f"{SAMPLE}({config})"
    checks = report["checks"]
    ui = Native(job, frame, deadline)

    with owned_page(job, port, local) as probe:
        job.astra_navigate(frame, f"https://www.twitch.tv{path}?popout=")
        ui.wait("Twitch's public message list and composer", lambda: probe.evaluate(fixture), 10)
        checks["public_chat_dom_ready"] = True

        def snapshot():
            value = probe.evaluate(f"window[{json.dumps(key)}]?.() ?? null")
            require(isinstance(value, dict) and value.get("current") is True,
                    "The Twitch chat document or local sample changed")
            return value

        def plain(value):
            return (value["sameOriginal"] and value["visibleOriginal"] and value["composerUnchanged"]
                    and value["linkUnchanged"] and value["outputCount"] == 0)

        choice = f"Show still {provider} emotes in this popout"

        def confirm():
            ui.open_emote_menu(choice)
            prompt, detail = ui.detail()
            require(all(term in detail for term in (provider, f"#{channel}", "FrankerFaceZ", "IP address")),
                    "The native consent did not identify the provider, channel and lookup disclosure")
            return prompt

        before = snapshot()
        require(plain(before), "Astra emote images were already on in a fresh guest profile")
        ui.close(confirm(), IDCANCEL)
        after_decline = snapshot()
        require(plain(after_decline) and after_decline["resources"] == before["resources"],
                "The local sample changed or loaded its image after declining consent")
        checks["decline_kept_plain_text_and_no_sample_image_request"] = True

        prompt = confirm()
        ui.close(prompt)
        status, detail = ui.detail(seconds=16)
        require(detail == "Emote images are on for this Twitch chat page.",
                "Astra did not activate the public emote catalog")
        ui.close(status)
        checks["confirmed_through_native_menu"] = True

        def decoded():
            value = snapshot()
            return value if value["decoded"] else None

        displayed = ui.wait("the genuine channel image in the local DOM sample", decoded, 5)
        require(displayed["sameOriginal"] and not displayed["visibleOriginal"]
                and displayed["composerUnchanged"] and displayed["linkUnchanged"]
                and displayed["punctuationUnchanged"], "Image rendering changed unrelated Twitch content")
        checks["channel_image_decoded_with_expected_url_and_alt"] = True
        checks["original_text_node_composer_link_and_punctuation_preserved"] = True

        ui.open_emote_menu("Turn off Astra emote images")
        status, detail = ui.detail()
        require(detail == "Astra emote images are off for this Twitch chat page.",
                "Astra did not report turning off emote images")
        ui.close(status)
        restored = snapshot()
        require(plain(restored), "Turning off Astra emote images did not restore the original text")
        checks["native_disable_restored_original_and_removed_image_copies"] = True
        report["organic"] = {
            "incoming_text_fragments_observed": displayed["organicTextPresent"] or restored["organicTextPresent"],
            "matching_images_observed": restored["organicCount"],
        }


def run(exe, desktop, case, report, deadline):
    with exe.open("rb") as stream:
        report["exe_sha256"] = runner.hashlib_file(stream)
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with loopback_controls() as urls:
            local = urls["start"]
            port = runner.debug_port()
            args, env = runner.browser_command(browser, profile, [local], "fresh", port)
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
            with runner.Job(runner.Windows(), args, env, desktop=desktop) as job:
                try:
                    frame = require(runner.wait_for(lambda: job.main_window("Astra"), 6, 0.07),
                                    "The disposable Astra window did not open")
                    exercise(job, frame, local, port, case, report, deadline)
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra", seconds=1.5)
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=2)
        require(report["profile_removed"], "Could not remove the disposable profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--provider", required=True, choices=CASES)
    parser.add_argument("--report", type=Path, help="Optional sanitized JSON report")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Use Windows and an Astra executable")
    started = time.monotonic()
    report = {"status": "inconclusive", "provider": CASES[args.provider][0], "checks": {}}
    try:
        run_on_desktop(lambda desktop: run(args.exe.resolve(strict=True), desktop, args.provider, report, started + 30))
        report["status"] = "passed"
    except DiagnosticError as error:
        report["error"] = str(error)
    except Exception as error:
        report["error_type"] = type(error).__name__
    report["seconds"] = round(time.monotonic() - started, 3)
    record = json.dumps(report, indent=2)
    if args.report:
        args.report.write_text(record + "\n", encoding="utf-8")
    print(record)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
