"""Check the transfer from Astra's native address control to a WebView2 editor."""

import json
import subprocess
import time

from features import powershell
from smoke import SmokeFailure
from video_link_live import LinkCheck


PATH = "/astra-clipboard-editor"
TITLE = "Astra fixture WebView2 clipboard editor"
TEXT = "\u03a9 \u6c34 \U0001f680 caf\u00e9"
EVENTS = ("ready", "context", "paste", "applied", "unexpected")
PAGE = """<!doctype html><meta charset="utf-8"><title>@TITLE@</title>
<style>textarea { position: fixed; inset: 10%; width: 80%; height: 80%; }</style>
<textarea aria-label="Clipboard fixture editor">before [replace me] after</textarea>
<script>
const field = document.querySelector('textarea');
const prefix = 'before ';
const suffix = ' after';
const placeholder = '[replace me]';
const clipboardText = @TEXT@;
const mark = event => navigator.sendBeacon(location.pathname + '/' + event);
field.addEventListener('contextmenu', event => {
    if (!event.isTrusted || event.button !== 2) return;
    field.focus();
    field.setSelectionRange(prefix.length, prefix.length + placeholder.length);
    mark('context');
});
field.addEventListener('paste', event => {
    if (!event.isTrusted || event.clipboardData?.getData('text/plain') !== clipboardText) {
        event.preventDefault();
        mark('unexpected');
        return;
    }
    mark('paste');
});
field.addEventListener('input', event => {
    const caret = prefix.length + clipboardText.length;
    mark(event.isTrusted && event.inputType === 'insertFromPaste' &&
         field.value === prefix + clipboardText + suffix &&
         field.selectionStart === caret && field.selectionEnd === caret ? 'applied' : 'unexpected');
});
addEventListener('load', () => mark('ready'));
</script>
""".replace("@TITLE@", TITLE).replace("@TEXT@", json.dumps(TEXT)).encode("utf-8")


def web_clipboard_handler(base):
    class WebClipboardHandler(base):
        def do_GET(self):
            if self.path != PATH:
                return super().do_GET()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(PAGE)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; "
                             "style-src 'unsafe-inline'; connect-src 'self'")
            self.end_headers()
            self.wfile.write(PAGE)

        def do_POST(self):
            origin = f"http://127.0.0.1:{self.server.server_port}"
            path, _, event = self.path.rpartition("/")
            if (self.headers.get("Origin") != origin or self.headers.get("Content-Length", "0") != "0"
                    or path != PATH or event not in EVENTS):
                return self.send_error(404)
            with self.server.lock:
                self.server.ready[event] += 1
            self.send_response(204)
            self.end_headers()

    return WebClipboardHandler


def invoke_editor_paste(windows):
    handles = ",".join(str(int(window)) for window in windows)
    try:
        powershell(rf"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$scope = [Windows.Automation.TreeScope]::Subtree
$type = [Windows.Automation.AutomationElement]::ControlTypeProperty
$condition = [Windows.Automation.PropertyCondition]::new($type, [Windows.Automation.ControlType]::MenuItem)
$deadline = [Diagnostics.Stopwatch]::StartNew()
do {{
    foreach ($hwnd in @({handles})) {{
        try {{
            $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$hwnd)
            $items = @($root.FindAll($scope, $condition))
            $names = @($items | ForEach-Object {{ $_.Current.Name }})
            if ('Cut' -cnotin $names -or 'Copy' -cnotin $names) {{ continue }}
            $paste = @($items | Where-Object {{ $_.Current.Name -ceq 'Paste' }})
            if ($paste.Count -ne 1 -or -not $paste[0].Current.IsEnabled) {{ continue }}
            $paste[0].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
            exit
        }} catch [Windows.Automation.ElementNotAvailableException] {{}}
    }}
    Start-Sleep -Milliseconds 60
}} while ($deadline.ElapsedMilliseconds -lt 1800)
throw 'The editable WebView2 menu did not expose a unique enabled Paste command'
""")
    except subprocess.CalledProcessError as error:
        raise SmokeFailure(error.stderr.strip() or "Could not invoke Paste in the WebView2 editor") from error


def check_web_clipboard(run):
    sequence_before_copy = run.clipboard_sequence()
    run.copy_text(TEXT)
    seeded_sequence = run.clipboard_sequence()
    if seeded_sequence in (0, sequence_before_copy):
        raise SmokeFailure("Copying the fixture value did not change the clipboard")

    def require_seed():
        run.authorize_clipboard(reading=True)
        if run.clipboard_sequence() != seeded_sequence:
            raise SmokeFailure("The seeded clipboard changed during the WebView2 paste check")

    require_seed()
    fixture = run.fixture
    url = f"http://127.0.0.1:{fixture.server_port}{PATH}"
    run.browser.navigate(run.frame, url)
    run.wait("the owned WebView2 editor page", lambda: (
        fixture.beacons("ready") == 1 and run.browser.state(run.frame) == (f"{TITLE} — Astra", url)
    ))
    menu = LinkCheck(run.browser, run.isolated, fixture)
    target, point = run.wait("the editor's WebView2 widget", lambda: run.isolated.target(run.browser, run.frame))
    pids = {run.browser.process.pid, run.native.pid(target)} - {None}
    existing = menu.windows(pids)
    menu.right_click(target, point)
    run.wait("a trusted context click on the WebView2 editor", lambda: fixture.beacons("context") == 1)

    def popup_windows():
        return [window for window, name in menu.windows(pids).items()
                if window not in existing and (name == "#32768" or name.startswith("Chrome_WidgetWin_"))]

    popup_deadline = time.monotonic() + 0.5
    popups = popup_windows()
    while not popups and time.monotonic() < popup_deadline:
        time.sleep(0.025)
        popups = popup_windows()
    windows = [*popups, target, run.frame]
    for window in windows:
        run.isolated.window_thread(run.browser, window)
    require_seed()
    invoke_editor_paste(windows)
    run.wait("an exact clipboard paste applied by WebView2", lambda: (
        fixture.beacons("unexpected") or fixture.beacons("paste") and fixture.beacons("applied")
    ))
    require_seed()
    events = {event: fixture.beacons(event) for event in EVENTS}
    if events != {"ready": 1, "context": 1, "paste": 1, "applied": 1, "unexpected": 0}:
        raise SmokeFailure(f"Unexpected WebView2 clipboard fixture event counts: {events!r}")
    return {"operation": "native-address-copy-to-webview2-editor-paste", "events": events,
            "clipboard_sequence_unchanged_during_paste": True}
