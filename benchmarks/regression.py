"""Check one lower-is-better metric against an independent Astra benchmark batch."""

from __future__ import annotations

import argparse
from collections import Counter
import csv
from dataclasses import dataclass
import json
from math import isfinite
from pathlib import Path
import sys

if __package__:
    from .charts import MINIMUM_RUNS, Browser, Workload, read_runs, summarize
else:
    from charts import MINIMUM_RUNS, Browser, Workload, read_runs, summarize


@dataclass(frozen=True)
class Batch:
    batch_id: str
    host: dict
    condition: dict
    version: str
    median: float
    count: int
    run_ids: frozenset[str]


def load_batch(directory: Path, workload: Workload) -> Batch:
    manifest = json.loads((directory / "manifest.json").read_text(encoding="utf-8-sig"))
    try:
        batch_id = manifest["batch_id"]
        version = manifest["browsers"]["Astra"]["version"]
        host = manifest["host"]
        condition = manifest["conditions"][workload.condition]
        records = manifest["runs"]
        completed = manifest["interrupted"] is False and bool(manifest["ended_utc"])
    except (KeyError, TypeError) as error:
        raise ValueError(f"{directory}: missing Astra batch or selected condition") from error
    if not completed or not isinstance(batch_id, str) or not batch_id:
        raise ValueError(f"{directory}: benchmark batch did not complete")
    if not isinstance(version, str) or not version:
        raise ValueError(f"{directory}: Astra version identity is unavailable")
    if not isinstance(host, dict) or not all(
        host.get(field) for field in ("os", "cpu", "gpu", "logical_cpus", "ram_bytes")
    ):
        raise ValueError(f"{directory}: host hardware or OS identity is unavailable")
    if not isinstance(condition, dict) or condition.get("scenario") != workload.scenario:
        raise ValueError(f"{directory}: selected condition does not describe the requested scenario")

    runs = read_runs(directory / "run_metrics.csv")
    browser = Browser("Astra", version)
    series = summarize(runs).get(workload, {}).get(browser)
    middle = series.median if series else None
    if series is None or not series.eligible or middle is None:
        count = len(series.medians) if series else 0
        raise ValueError(f"{directory}: {count} valid runs, {MINIMUM_RUNS} required")
    if not isfinite(middle):
        raise ValueError(f"{directory}: metric aggregate is not finite")

    try:
        record_ids = Counter(record["run_id"] for record in records)
        verified_ids = {
            record["run_id"] for record in records
            if record["scenario"] == workload.scenario
            and record["condition_id"] == workload.condition
            and record["browser"] == browser.name and record["version"] == version
            and record["status"] == "ok" and record_ids[record["run_id"]] == 1
        }
    except (KeyError, TypeError) as error:
        raise ValueError(f"{directory}: invalid manifest run records") from error
    selected = [
        run for run in runs
        if run.workload == workload and run.browser.name == browser.name and run.status == "ok"
    ]
    if any(run.browser != browser or run.run_id not in verified_ids for run in selected):
        raise ValueError(f"{directory}: selected CSV runs disagree with the manifest")
    return Batch(
        batch_id, host, condition, version, middle, len(series.medians),
        frozenset(run.run_id for run in selected),
    )


def max_increase(value: str) -> float:
    try:
        number = float(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected a finite nonnegative increase") from error
    if not isfinite(number) or number < 0:
        raise argparse.ArgumentTypeError("expected a finite nonnegative increase")
    return number


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path, help="completed baseline benchmark directory")
    parser.add_argument("candidate", type=Path, help="completed candidate benchmark directory")
    parser.add_argument("--scenario", required=True)
    parser.add_argument("--condition", required=True, help="exact condition ID in both CSVs")
    parser.add_argument("--metric", required=True)
    parser.add_argument("--unit", required=True, help="exact unit in both CSVs")
    parser.add_argument(
        "--max-increase", required=True, type=max_increase,
        help="allowed increase in the metric's raw unit",
    )
    args = parser.parse_args(argv)
    workload = Workload(args.scenario, args.condition, args.metric, args.unit)
    try:
        baseline = load_batch(args.baseline, workload)
        candidate = load_batch(args.candidate, workload)
        if baseline.batch_id == candidate.batch_id or baseline.run_ids & candidate.run_ids:
            raise ValueError("Baseline and candidate must contain independent runs")
        if baseline.condition != candidate.condition or baseline.host != candidate.host:
            raise ValueError("Recorded conditions or host details differ between batches")
    except (OSError, ValueError, csv.Error) as error:
        print(f"Inconclusive: {error}", file=sys.stderr)
        return 2

    increase = candidate.median - baseline.median
    regressed = candidate.median > baseline.median + args.max_increase
    status = "Regression" if regressed else "Pass"
    print(
        f"{status}: {args.scenario}/{args.metric} ({args.condition})\n"
        f"Baseline {baseline.version}: {baseline.median:.12g} {args.unit} ({baseline.count} runs)\n"
        f"Candidate {candidate.version}: {candidate.median:.12g} {args.unit} ({candidate.count} runs)\n"
        f"Change {increase:+.12g} {args.unit}; allowed increase {args.max_increase:.12g} {args.unit}"
    )
    return int(regressed)


if __name__ == "__main__":
    sys.exit(main())
