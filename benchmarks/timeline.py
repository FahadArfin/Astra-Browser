"""Render an offline HTML timeline from a benchmark sample CSV and manifest."""

from __future__ import annotations

import argparse
from collections import defaultdict
import csv
from dataclasses import dataclass, field
from html import escape
import json
import math
from pathlib import Path
import statistics


@dataclass(frozen=True)
class Metric:
    key: str
    label: str
    unit: str
    scale: int = 1
    precision: int = 2


MIB = 1024**2
METRICS = (
    Metric("private_ws_bytes", "Private working set", "MiB", MIB),
    Metric("private_commit_bytes", "Private committed memory", "MiB", MIB),
    Metric("cpu_percent", "CPU capacity used", "%", precision=3),
    Metric("dedicated_vram_bytes", "Dedicated GPU memory", "MiB", MIB),
    Metric("dedicated_vram_lower_bound_bytes", "Dedicated GPU memory lower bound", "MiB", MIB),
    Metric("process_count", "Process count", "processes", precision=1),
)
METRIC_KEYS = {metric.key for metric in METRICS}
STATUSES = {"ok": "Complete", "incomplete": "Incomplete", "unsupported": "Unsupported",
            "error": "Error", "unrecorded": "Status unrecorded"}
RAW_FIELDS = {"scenario", "browser", "run_id", "elapsed_seconds", "utc", "phase", "metric", "value"}


@dataclass
class Sample:
    elapsed: float
    utc: str
    phase: str
    values: dict[str, float | None] = field(default_factory=dict)


@dataclass
class Trial:
    id: str
    scenario: str
    browser: str
    version: str = ""
    condition: str = ""
    status: str = "unrecorded"
    notes: tuple[str, ...] = ()
    samples: dict[tuple[float, str], Sample] = field(default_factory=dict)


def read_trials(raw_path: Path, manifest_path: Path) -> list[Trial]:
    with manifest_path.open(encoding="utf-8-sig") as source:
        manifest = json.load(source)
    trials = {}
    for row in manifest["runs"]:
        trial = Trial(row["run_id"], row["scenario"], row["browser"], row.get("version", ""),
                      row.get("condition_id", ""), row.get("status", "unrecorded"), tuple(row.get("notes", ())))
        if trial.id in trials:
            raise ValueError(f"Duplicate run ID in the manifest: {trial.id}")
        trials[trial.id] = trial

    with raw_path.open(newline="", encoding="utf-8-sig") as source:
        rows = csv.DictReader(source)
        if not RAW_FIELDS.issubset(rows.fieldnames or ()):
            raise ValueError("The CSV is missing required benchmark sample columns")
        for index, row in enumerate(rows, 2):
            key = row["metric"]
            if key not in METRIC_KEYS or row["phase"] == "event":
                continue
            run_id = row["run_id"]
            if not run_id or not row["scenario"] or not row["browser"]:
                raise ValueError(f"Incomplete run identity in CSV row {index}")
            if run_id not in trials:
                trials[run_id] = Trial(run_id, row["scenario"], row["browser"], row.get("version", ""),
                                       row.get("condition_id", ""))
            trial = trials[run_id]
            if (trial.scenario, trial.browser) != (row["scenario"], row["browser"]):
                raise ValueError(f"Conflicting workload or browser for CSV row {index}")
            elapsed = float(row["elapsed_seconds"])
            if not math.isfinite(elapsed) or elapsed < 0:
                raise ValueError(f"Invalid elapsed time in CSV row {index}")
            phase = row["phase"]
            sample = trial.samples.setdefault((elapsed, phase), Sample(elapsed, row["utc"], phase))
            if row["utc"] and (not sample.utc or row["utc"] < sample.utc):
                sample.utc = row["utc"]
            if key in sample.values:
                raise ValueError(f"Duplicate sample reading in CSV row {index}")
            value = float(row["value"]) if row["value"] else None
            sample.values[key] = value if value is not None and math.isfinite(value) and value >= 0 else None
    return sorted(trials.values(), key=lambda trial: (trial.scenario, trial.browser, trial.id))


@dataclass(frozen=True)
class Summary:
    available: int
    median: float | None = None
    peak: float | None = None
    first_quartile: float | None = None
    last_quartile: float | None = None


def median(values: list[float]) -> float | None:
    return statistics.median(values) if values else None


def summarize(samples: list[Sample], metric: Metric) -> Summary:
    readings = [(sample.elapsed, value) for sample in samples
                if (value := sample.values.get(metric.key)) is not None]
    if not readings:
        return Summary(0)
    start, end = samples[0].elapsed, samples[-1].elapsed
    quarter = (end - start) / 4
    values = [value for _, value in readings]
    return Summary(len(readings), median(values), max(values),
                   median([value for at, value in readings if at <= start + quarter]),
                   median([value for at, value in readings if at >= end - quarter]))


def display(value: float | None, metric: Metric) -> str:
    if value is None:
        return "Unavailable"
    return f"{value / metric.scale:,.{metric.precision}f}".rstrip("0").rstrip(".")


def clock_label(seconds: float) -> str:
    hours, rest = divmod(round(seconds), 3600)
    minutes, seconds = divmod(rest, 60)
    return f"{hours:02}:{minutes:02}:{seconds:02}"


def draw_series(samples: list[Sample], metric: Metric, index: str) -> str:
    available = [value for sample in samples if (value := sample.values.get(metric.key)) is not None]
    if not available:
        return f'<figure><figcaption>{metric.label}</figcaption><p class="muted">Unavailable</p></figure>'

    left, top, width, height = 78, 13, 560, 145
    start, end = samples[0].elapsed, samples[-1].elapsed
    low, high = min(available), max(available)
    if low == high:
        margin = max(high * 0.05, metric.scale * 0.1)
        low, high = max(0, low - margin), high + margin
    y_bottom = top + height
    x_right = left + width
    grid = []
    for tick in range(5):
        fraction = tick / 4
        y = top + height * (1 - fraction)
        label = display(low + fraction * (high - low), metric)
        grid.append(f'<line x1="{left}" x2="{x_right}" y1="{y:.2f}" y2="{y:.2f}" />')
        grid.append(f'<text x="{left - 8}" y="{y + 3:.2f}" text-anchor="end">{label}</text>')
    tick_fractions = (0, 0.25, 0.5, 0.75, 1) if end - start >= 4 else (0, 1) if end - start >= 1 else (0.5,)
    for fraction in tick_fractions:
        x = left + width * fraction
        label = clock_label(start + fraction * (end - start))
        grid.append(f'<text x="{x:.2f}" y="{y_bottom + 17}" text-anchor="middle">{label}</text>')

    segments: list[list[tuple[float, float]]] = []
    segment = []
    for sample in samples:
        value = sample.values.get(metric.key)
        if value is None:
            if segment:
                segments.append(segment)
                segment = []
            continue
        x = left + width * ((sample.elapsed - start) / (end - start) if end > start else 0.5)
        y = y_bottom - height * (value - low) / (high - low)
        segment.append((x, y))
    if segment:
        segments.append(segment)

    lines = []
    for points in segments:
        if len(points) == 1:
            x, y = points[0]
            lines.append(f'<circle cx="{x:.2f}" cy="{y:.2f}" r="2.8" />')
        else:
            coords = " ".join(f"{x:.2f},{y:.2f}" for x, y in points)
            lines.append(f'<polyline points="{coords}" />')
    return (
        f'<figure><figcaption id="label-{index}">{metric.label} ({metric.unit})</figcaption>'
        f'<svg viewBox="0 0 666 197" role="img" aria-labelledby="label-{index} desc-{index}">'
        f'<desc id="desc-{index}">Available readings over elapsed time. Numeric readings and statistics follow in the tables.</desc>'
        f'<g class="grid">{"".join(grid)}</g><g class="line">{"".join(lines)}</g>'
        '<text x="357" y="193" text-anchor="middle">Elapsed time (hh:mm:ss)</text></svg></figure>'
    )


def render_trial(trial: Trial, index: int) -> str:
    samples = sorted(trial.samples.values(), key=lambda reading: (reading.elapsed, reading.phase))
    status = STATUSES.get(trial.status, f"Status {trial.status}")
    badges = f'<p class="badge">{escape(status)}</p>'
    details = [f"Run {trial.id}"]
    if trial.version:
        details.append(f"Build {trial.version}")
    if trial.condition:
        details.append(f"Condition {trial.condition}")
    metadata = " · ".join(map(escape, details))
    notes = "".join(f"<li>{escape(note)}</li>" for note in trial.notes)
    notes = f"<ul>{notes}</ul>" if notes else ""
    heading = f'<article><h3>{escape(trial.browser)}</h3>{badges}<p>{metadata}</p>{notes}'
    if not samples:
        return heading + '<p class="muted">No time-series samples recorded.</p></article>'

    stats_rows = []
    graphs = []
    for metric_index, metric in enumerate(METRICS):
        stats = summarize(samples, metric)
        stats_values = (stats.median, stats.peak, stats.first_quartile, stats.last_quartile)
        cells = "".join(f"<td>{display(value, metric)}</td>" for value in stats_values)
        stats_rows.append(f'<tr><th scope="row">{metric.label} ({metric.unit})</th>{cells}'
                          f'<td>{stats.available} / {len(samples)}</td></tr>')
        graphs.append(draw_series(samples, metric, f"{index}-{metric_index}"))

    sample_columns = "".join(f'<th scope="col">{metric.label} ({metric.unit})</th>' for metric in METRICS)
    sample_rows = []
    for sample in samples:
        cells = "".join(f"<td>{display(sample.values.get(metric.key), metric)}</td>" for metric in METRICS)
        elapsed = f"{sample.elapsed:.5f}".rstrip("0").rstrip(".")
        utc = escape(sample.utc) if sample.utc else "Unavailable"
        sample_rows.append(f'<tr><th scope="row">{elapsed}</th><td>{utc}</td><td>{escape(sample.phase)}</td>{cells}</tr>')
    return (
        heading
        + '<div class="table-wrap"><table><caption>Sample statistics</caption><thead><tr>'
        '<th scope="col">Metric</th><th scope="col">Median</th><th scope="col">Peak</th>'
        '<th scope="col">First-quartile median</th><th scope="col">Last-quartile median</th>'
        f'<th scope="col">Available samples</th></tr></thead><tbody>{"".join(stats_rows)}</tbody></table></div>'
        f'<div class="graphs">{"".join(graphs)}</div>'
        f'<details><summary>Show all {len(samples):,} sample times and readings</summary>'
        '<div class="table-wrap"><table><caption>Raw sample times and readings</caption><thead><tr>'
        '<th scope="col">Elapsed seconds</th><th scope="col">Recorded time (UTC)</th><th scope="col">Phase</th>'
        f'{sample_columns}</tr></thead><tbody>{"".join(sample_rows)}</tbody></table></div></details></article>'
    )


CSS = """
:root { color-scheme: light dark; --ink: #17223a; --page: #f2f5fb; --panel: #fff;
        --line: #c8d2e2; --muted: #4b5870; --accent: #1658a5; }
@media (prefers-color-scheme: dark) {
  :root { --ink: #eaf1ff; --page: #101827; --panel: #182335;
          --line: #52647f; --muted: #b6c4de; --accent: #a2ceff; }
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--page); color: var(--ink); font: 1rem/1.55 system-ui, sans-serif; }
main { margin: 0 auto; max-width: 96rem; padding: clamp(1rem, 4vw, 3rem); }
h1, h2, h3 { line-height: 1.2; }
h2 { margin-top: 2.3rem; }
h3 { display: inline-block; margin: 0 .75rem 0 0; }
a, summary { color: var(--accent); }
nav ul { display: flex; flex-wrap: wrap; gap: .4rem 1.6rem; padding-left: 1.35rem; }
article { background: var(--panel); border: 1px solid var(--line); border-radius: .65rem;
          padding: clamp(.8rem, 3vw, 1.6rem); margin: 0 0 1rem; overflow-wrap: anywhere; }
.badge { display: inline-block; border: 1px solid var(--line); border-radius: .4rem;
         font-weight: 650; margin: 0; padding: .12rem .5rem; }
.muted { color: var(--muted); }
.graphs { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 28rem), 1fr)); gap: 1rem; }
figure { border: 1px solid var(--line); border-radius: .4rem; margin: 0; padding: .65rem; min-width: 0; }
figcaption { font-weight: 650; }
svg { display: block; width: 100%; height: auto; }
svg text { fill: var(--ink); font: 11px system-ui, sans-serif; }
.grid line { stroke: var(--line); }
.line polyline { fill: none; stroke: var(--accent); stroke-width: 2; stroke-linejoin: round; }
.line circle { fill: var(--accent); }
.table-wrap { overflow: auto; margin: .9rem 0; }
table { width: 100%; border-collapse: collapse; font-variant-numeric: tabular-nums; }
caption { font-weight: 650; text-align: left; }
th, td { border-bottom: 1px solid var(--line); padding: .5rem; text-align: left; }
summary { cursor: pointer; font-weight: 650; margin-top: .8rem; }
"""


def render(trials: list[Trial]) -> str:
    workloads = defaultdict(list)
    for trial in trials:
        workloads[trial.scenario].append(trial)
    navigation = []
    sections = []
    index = 0
    for workload_index, (name, workload) in enumerate(workloads.items()):
        anchor = f"workload-{workload_index}"
        navigation.append(f'<li><a href="#{anchor}">{escape(name)}</a></li>')
        content = []
        for trial in workload:
            content.append(render_trial(trial, index))
            index += 1
        sections.append(f'<section aria-labelledby="{anchor}"><h2 id="{anchor}">{escape(name)}</h2>{"".join(content)}</section>')
    contents = f'<nav aria-label="Workloads"><ul>{"".join(navigation)}</ul></nav>' if navigation else ""
    return (
        '<!doctype html><html lang="en"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1">'
        f'<title>Browser benchmark timelines</title><style>{CSS}</style></head><body><main>'
        '<header><h1>Browser benchmark timelines</h1><p>Single-trial observations. Each chart uses its own vertical scale. '
        'Blank readings appear as gaps. First- and last-quartile medians use the first and last 25% of observed time.</p></header>'
        + contents + ("".join(sections) or '<p>No benchmark trials recorded.</p>') + '</main></body></html>\n'
    )


def generate_timeline(raw_path: Path, manifest_path: Path, output: Path) -> None:
    if output.resolve() in {raw_path.resolve(), manifest_path.resolve()}:
        raise ValueError("The output must be separate from the sample CSV and manifest")
    output.write_text(render(read_trials(raw_path, manifest_path)), encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="benchmark results directory or raw_samples.csv")
    parser.add_argument("--manifest", type=Path, help="override manifest.json next to raw_samples.csv")
    parser.add_argument("--output", type=Path, help="output HTML, defaults to timeline.html next to raw_samples.csv")
    args = parser.parse_args(argv)
    raw_path = args.source / "raw_samples.csv" if args.source.is_dir() else args.source
    manifest_path = args.manifest or raw_path.with_name("manifest.json")
    output = args.output or raw_path.with_name("timeline.html")
    try:
        generate_timeline(raw_path, manifest_path, output)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
