"""Verify the Tools preference across two clean restarts on an isolated desktop."""

import argparse
import sys
import time
import os
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import runner  # noqa: E402
import websites  # noqa: E402
from site_efficiency import compact_renderers  # noqa: E402
from isolated_desktop import run_on_desktop  # noqa: E402


def check(desktop, exe):
    api = runner.Windows()
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with runner.Fixtures() as fixtures:
            url = fixtures.add(os.urandom(16).hex(), 1, "feed")
            for mode in ("enable", "disable", "verify"):
                cmd, env = runner.browser_command(
                    browser, profile, [] if mode == "enable" else [url], "fresh"
                )
                with runner.Job(api, cmd, env, desktop=desktop) as job:
                    frame = runner.wait_for(lambda: job.main_window("Astra"), 3)
                    ui = websites.WindowAPI()
                    pid = job.process.pid

                    def dialog():
                        return next(
                            (
                                h
                                for h in ui.windows(pid, websites.DIALOG_CLASS)
                                if ui.get_window(h, websites.GW_OWNER) == frame
                                and job.owned_title(h)
                                == "Compact JavaScript (experimental)"
                            ),
                            None,
                        )

                    if mode != "enable":
                        time.sleep(1.1)
                        result = compact_renderers(job)
                        print("after restart", result, flush=True)
                        assert result and (
                            result["with_size_switch"]
                            == (result["readable"] if mode == "disable" else 0)
                        )
                    if mode != "verify":
                        time.sleep(0.22)
                        job.key(frame, ord("F"), (0x12,))
                        time.sleep(0.2)
                        # Tools mnemonic, then two up-arrows from no selection.
                        for key in (ord("o"), 0x26, 0x26, 0x0D):
                            if key == ord("o"):
                                job.post_owned(frame, 0x102, key, 1)
                            else:
                                job.key(frame, key)
                            time.sleep(0.115)
                        dlg = runner.wait_for(dialog, 1)
                        assert dlg, [
                            (api.class_name(h), job.owned_title(h)[:42])
                            for h in api.windows([pid])
                        ]
                        description = ui.control_text(ui.get_dialog_item(dlg, 100))
                        print(mode, description[:35], flush=True)
                        assert description.startswith(
                            "Ask JavaScript"
                            if mode == "enable"
                            else "Return to the default"
                        )
                        button = ui.get_dialog_item(dlg, 1)
                        assert ui.owned(button, pid, "Button") and job.post_owned(
                            button, 0x00F5
                        )
                        assert runner.wait_for(lambda: not dialog(), 2)
                    assert job.graceful_exit("Astra", 4)
    finally:
        if not runner.remove_profile(profile):
            raise RuntimeError("Disposable test folder still in use")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Enable Python assertions for this test.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    exe = parser.parse_args().exe.resolve(strict=True)
    run_on_desktop(lambda desktop: check(desktop, exe))
    print("Compact JavaScript preference verified")
