"""Explicitly authorize a real Return YouTube Dislike estimate in disposable Astra.

The provider receives its documented public example video ID and the network IP.
The source is a loopback fixture. WebView2 cannot visit YouTube or the provider.
"""

import json
import re
import sys
import time
from unittest.mock import patch

from features import powershell
from smoke import WM_CLOSE
from video_link_dislikes_live import (
    BM_CLICK, IDCANCEL, IDOK, DISLIKES_MENU, PAGES, PROMPT, DislikeLinkCheck, SmokeFailure, main,
)


# https://www.returnyoutubedislike.com/docs/fetching
PUBLIC_VIDEO = "kxOuG8jMIgI"
PUBLIC_LINK = f"https://www.youtube.com/watch?v={PUBLIC_VIDEO}&si=fixture"
GROUPED = r"([0-9]{1,3}(?:,[0-9]{3})*)"


class PublicDislikeCheck(DislikeLinkCheck):
    def task_dialog_text(self, dialog):
        self.browser.require_owned(dialog)
        pid = self.browser.process.pid
        labels = json.loads(powershell(rf"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]{dialog})
if ($root.Current.ProcessId -ne {pid} -or $root.Current.Name -cne '{PROMPT}') {{
    throw 'The estimate dialog changed owner or title.'
}}
$scope = [Windows.Automation.TreeScope]::Descendants
$nodes = $root.FindAll($scope, [Windows.Automation.Condition]::TrueCondition)
$lines = @(foreach ($node in $nodes) {{
    $info = $node.Current
    if ($info.ProcessId -eq {pid} -and !$info.IsOffscreen -and $info.Name) {{ $info.Name }}
}})
ConvertTo-Json -Compress -InputObject $lines
"""))
        return "\n".join(labels)

    def read_estimate(self, frame, *, cached):
        dialog = self.wait("the live dislike estimate dialog", lambda: self.dislike_dialog(frame))
        self.isolated.window_thread(self.browser, dialog)
        # Astra's standard fallback dialog exposes an edit and either No or Close.
        standard = self.control(dialog, IDOK)
        standard_label = self.caption(standard) if self.browser.owns(standard) else ""
        try:
            if standard_label in ("Yes", "Close"):
                text = self.dialog_text(dialog)
            else:
                text = self.task_dialog_text(dialog)
        finally:
            if standard_label == "Yes":
                self.browser.post(self.control(dialog, IDCANCEL), BM_CLICK)
            else:
                self.browser.post(dialog, WM_CLOSE)
            self.wait("the dislike estimate dialog to close", lambda: not self.browser.owns(dialog))

        displayed = " ".join(text.split())
        dislikes = re.search(rf"\b{GROUPED} estimated dislikes\b", displayed)
        if (not dislikes or f"YouTube video {PUBLIC_VIDEO}" not in displayed
                or "Counts are estimates from Return YouTube Dislike." not in displayed
                or ("Response fetched for this window" in displayed) != cached):
            raise SmokeFailure(f"Expected a {'cached' if cached else 'fresh'} public estimate, saw {text!r}")
        count = int(dislikes[1].replace(",", ""))
        if count <= 0:
            raise SmokeFailure(f"The selected public video returned an empty dislike estimate: {text!r}")

        likes = re.search(rf"Likes reported by the service · {GROUPED}\b", displayed)
        share = re.search(r"Estimated dislike share · ([0-9]{1,3})\.([0-9])% of votes", displayed)
        result = {"estimated_dislikes": count, "reused_in_window": cached}
        if likes:
            likes_count = int(likes[1].replace(",", ""))
            total = count + likes_count
            share_tenths = (count * 1000 + total // 2) // total
            if not share or int(share[1]) * 10 + int(share[2]) != share_tenths:
                raise SmokeFailure(f"The displayed dislike share disagreed with the displayed votes: {text!r}")
            result.update(reported_likes=likes_count, dislike_share_tenths=share_tenths)
        elif share:
            raise SmokeFailure(f"The dislike share was displayed without a like count: {text!r}")
        return result

    def run(self, report, clipboard):
        if clipboard:
            raise SmokeFailure("The public estimate check requires the standard isolated desktop mode")
        report.update(provider="returnyoutubedislikeapi.com", public_video_id=PUBLIC_VIDEO,
                      profile="disposable", consent="pending")
        frame = self.wait("the isolated Astra frame", lambda: next(iter(self.browser.frames()), None))
        self.isolated.window_thread(self.browser, frame)
        self.wait("one native tab in the isolated frame", lambda: self.tab_count(frame) == 1)

        with patch.dict(PAGES, {"/video": ("Astra public estimate link", PUBLIC_LINK)}):
            source = self.load(frame, "/video")
            report["menu"] = self.choose(frame, "/video", invoke=DISLIKES_MENU)
            self.consent(frame, PUBLIC_VIDEO, approve=True)
            report["consent"] = "approved"

            # The provider worker has its own 15-second network budget.
            self.deadline = time.monotonic() + 22
            fresh = report["result"] = self.read_estimate(frame, cached=False)
            self.assert_source(frame, source)

            self.deadline = time.monotonic() + 12
            self.choose(frame, "/video", invoke=DISLIKES_MENU)
            reused = report["repeat_result"] = self.read_estimate(frame, cached=True)
            if dict(fresh, reused_in_window=True) != reused:
                raise SmokeFailure("The immediate repeat displayed a different public estimate")
            self.assert_source(frame, source)

        if self.fixture.beacons("video_connects"):
            raise SmokeFailure("The lookup attempted to open the YouTube video")
        report["source_tab_preserved"] = True


if __name__ == "__main__":
    if any(arg in {"--reddit", "--clipboard", "--clipboard-worker"} for arg in sys.argv[1:]):
        sys.exit("Supply the candidate with --exe and a report directory with --out")
    sys.exit(main(check_class=PublicDislikeCheck))
