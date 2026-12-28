"""Compare two Astra builds on nine plain loopback pages in isolated Windows jobs.

    python -B tests/ram_delta.py --baseline dist/astra.exe --exe target/release/astra.exe

Only the candidate receives Ctrl+Shift+F8. A pass verifies the workload,
complete memory samples, and navigation behavior. Savings are observations.
"""

import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from statistics import median
import sys
from threading import Lock, Thread
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import runner  # noqa: E402
from counters import WindowsMetrics  # noqa: E402


PAGES = ["/front", *(f"/article-{i}" for i in range(1, 9))]
METRICS = ("private_commit_bytes", "private_ws_bytes", "process_count")
GPU_METRICS = (
    "dedicated_vram_bytes",
    "shared_gpu_memory_bytes",
    "dedicated_vram_lower_bound_bytes",
    "shared_gpu_memory_lower_bound_bytes",
)
BODY = "".join(f"<p>Paragraph {i} of a static local article.</p>" for i in range(200))


def title(path, visit):
    return f"RAM test {path} visit {visit}"


class Article(BaseHTTPRequestHandler):
    def handle(self):
        try:
            super().handle()
        except ConnectionResetError:
            # An unused speculative loopback connection may close on tab exit.
            pass

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path not in PAGES:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.hits[self.path] += 1
            visit = self.server.hits[self.path]
        # No script, subresources, or timers. The second title is only available
        # after a fresh navigation, never in the initially cached tab metadata.
        label = title(self.path, visit)
        data = f"<!doctype html><title>{label}</title><h1>{label}</h1>{BODY}".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def measure(job, metrics, offsets):
    start = time.perf_counter()
    samples = []
    for offset in offsets:
        time.sleep(max(0, start + offset - time.perf_counter()))
        elapsed = round(time.perf_counter() - start, 4)
        pids = job.pids()
        names = job.api.image_names(pids)
        # Only instantaneous memory counters are used, not GPU rate counters.
        values = metrics.sample(pids)
        if (
            job.process.pid not in pids
            or "msedgewebview2.exe" not in names
            or sum(names.values()) != len(pids)
            or job.pids() != pids
            or any(values[key] is None for key in METRICS)
        ):
            raise RuntimeError(f"Incomplete or changing process tree: {pids}, {names}")
        samples.append(
            {
                "elapsed_seconds": elapsed,
                "pids": pids,
                "images": names,
                **{key: values.get(key) for key in METRICS + GPU_METRICS},
            }
        )
    return {
        "samples": samples,
        "sampled_peak": {
            key: max(row[key] for row in samples)
            if all(row[key] is not None for row in samples)
            else None
            for key in METRICS + GPU_METRICS
        },
        "median": {
            key: median(row[key] for row in samples)
            if all(row[key] is not None for row in samples)
            else None
            for key in METRICS + GPU_METRICS
        },
    }


def difference(first, second):
    return {
        key: first[key] - second[key]
        if first[key] is not None and second[key] is not None
        else None
        for key in METRICS + GPU_METRICS[:2]
    }


def check(job, metrics, server, saver, report):
    frame, _, sized = runner.configure_view(job, "Astra", 5)
    if not sized:
        raise RuntimeError("Could not set the benchmark window size")

    def requests():
        with server.lock:
            return dict(server.hits)

    def expect(path, visit):
        target = title(path, visit) + " — Astra"
        if not runner.wait_for(lambda: job.owned_title(frame) == target, 3, 0.01):
            raise RuntimeError(
                f"Expected {target!r}, got {job.owned_title(frame)!r}, GETs {requests()}"
            )

    def cycle(reload):
        for path in PAGES[1:] + PAGES[:1]:
            job.key(frame, 0x09, (0x11,))  # Ctrl+Tab
            expect(path, 2 if reload and path != PAGES[0] else 1)

    if not runner.wait_for(lambda: len(requests()) == len(PAGES), 5, 0.02):
        raise RuntimeError(f"Not all eager tabs loaded: {requests()}")
    expect(PAGES[0], 1)
    cycle(False)  # Exercise every view before measuring either build.
    report["before"] = measure(job, metrics, (0.55, 0.80, 1.05))
    expect(PAGES[0], 1)
    if saver:
        job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8
    report["after"] = measure(job, metrics, (1.00, 1.25, 1.50))
    report["before_minus_after"] = difference(
        report["before"]["median"], report["after"]["median"]
    )
    expect(PAGES[0], 1)
    report["requests_before_reselect"] = requests()
    if report["requests_before_reselect"] != dict.fromkeys(PAGES, 1):
        raise RuntimeError("An article reloaded before reselection")
    cycle(saver)
    report["requests_after_reselect"] = requests()
    expected = dict.fromkeys(PAGES, 2 if saver else 1)
    expected[PAGES[0]] = 1
    if report["requests_after_reselect"] != expected:
        raise RuntimeError("Unexpected reload count after reselection")
    if not job.graceful_exit("Astra", 5):
        raise RuntimeError("The owned browser job did not close cleanly")


def run(api, metrics, exe, saver, report):
    start = time.perf_counter()
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    with exe.open("rb") as stream:
        report.update(
            exe=str(exe),
            version=browser.version,
            sha256=runner.hashlib_file(stream),
            action="Ctrl+Shift+F8" if saver else "wait",
        )
    runner.verify_profile_policy(browser)
    report["workloads_before_run"] = runner.workload_processes()
    profile = runner.disposable_profile()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Article) as server:
            server.lock = Lock()
            server.hits = Counter()
            urls = [f"http://127.0.0.1:{server.server_port}{page}" for page in PAGES]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            worker = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            worker.start()
            try:
                with runner.Job(api, argv, env) as job:
                    check(job, metrics, server, saver, report)
            finally:
                server.shutdown()
                worker.join()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
        report["seconds"] = round(time.perf_counter() - start, 3)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/ram-delta"))
    args = parser.parse_args()
    baseline = args.baseline.resolve(strict=True)
    candidate = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "baseline": {}, "candidate": {}}
    try:
        api = runner.Windows()
        with WindowsMetrics() as metrics:
            run(api, metrics, baseline, False, report["baseline"])
            run(api, metrics, candidate, True, report["candidate"])
        report["baseline_minus_candidate_after"] = difference(
            report["baseline"]["after"]["median"],
            report["candidate"]["after"]["median"],
        )
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    for label in ("baseline", "candidate"):
        result = report[label]
        for phase in ("before", "after"):
            values = result[phase]["median"]
            print(
                f"{label} {phase}: {values['process_count']} processes, "
                f"{values['private_commit_bytes'] / 2**20:.1f} MiB private commit, "
                f"{values['private_ws_bytes'] / 2**20:.1f} MiB private WS"
            )


if __name__ == "__main__":
    main()
