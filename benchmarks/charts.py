"""Summarize browser benchmark runs as a standalone HTML report and CSV."""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import csv
from dataclasses import dataclass, field
from html import escape
from math import isfinite
from pathlib import Path
from statistics import median
from typing import Iterable


MINIMUM_RUNS = 3
RUN_FIELDS = (
    "scenario",
    "browser",
    "version",
    "run_id",
    "condition_id",
    "status",
    "metric",
    "unit",
    "median",
    "peak",
    "notes",
)
SUMMARY_FIELDS = (
    "scenario",
    "condition_id",
    "metric",
    "unit",
    "browser",
    "version",
    "valid_runs",
    "excluded_rows",
    "median_of_run_medians",
    "maximum_run_peak",
    "comparison_status",
    "exclusion_reasons",
)
STATUSES = {"ok", "incomplete", "unsupported", "error"}
DISPLAY_UNITS = {
    "bytes": ("MiB", 1024**2),
    "bytes/min": ("MiB/min", 1024**2),
    "percent": ("%", 1),
}
METRIC_LABELS = {
    "private_ws_bytes": "Private working set",
    "unique_tree_ws_bytes": "Unique process-tree working set",
    "unique_tree_ws_lower_bound_bytes": "Process-tree working set lower bound (sampled private pages)",
    "private_commit_bytes": "Private committed memory",
    "dedicated_vram_bytes": "Dedicated VRAM",
    "dedicated_vram_lower_bound_bytes": "Dedicated VRAM lower bound",
    "shared_gpu_memory_bytes": "Shared GPU memory",
    "shared_gpu_memory_lower_bound_bytes": "Shared GPU memory lower bound",
    "cpu_time_seconds": "CPU time",
    "cpu_percent": "CPU utilization",
    "gpu_percent": "GPU utilization",
    "video_decode_percent": "Video decoder utilization",
    "video_codec_percent": "Video codec utilization",
    "startup_window_ms": "Time to visible browser window",
    "startup_first_frame_ms": "Time to first visible fixture frame beacon",
    "video_frame_interval_p95_ms": "95th-percentile video frame interval",
    "memory_growth_bytes_per_min": "Memory growth",
    "memory_recovered_bytes": "Memory recovered",
}


@dataclass(frozen=True, order=True)
class Workload:
    scenario: str
    condition: str
    metric: str
    unit: str


@dataclass(frozen=True, order=True)
class Browser:
    name: str
    version: str


@dataclass(frozen=True)
class Run:
    workload: Workload
    browser: Browser
    run_id: str
    status: str
    median: str
    peak: str
    notes: str

    @property
    def identity(self) -> tuple[str, str, Browser]:
        return self.workload.scenario, self.workload.condition, self.browser


@dataclass
class Series:
    medians: list[float] = field(default_factory=list)
    peaks: list[float] = field(default_factory=list)
    exclusions: Counter[str] = field(default_factory=Counter)

    @property
    def eligible(self) -> bool:
        return len(self.medians) >= MINIMUM_RUNS

    @property
    def median(self) -> float | None:
        return median(self.medians) if self.medians else None

    @property
    def peak(self) -> float | None:
        return max(self.peaks) if self.peaks else None


Groups = dict[Workload, dict[Browser, Series]]


def read_runs(source: Path) -> list[Run]:
    with source.open(encoding="utf-8-sig", newline="") as stream:
        reader = csv.DictReader(stream, strict=True)
        fields = reader.fieldnames or []
        missing = set(RUN_FIELDS).difference(fields)
        if missing:
            raise ValueError(f"Missing CSV columns: {', '.join(sorted(missing))}")
        if len(fields) != len(set(fields)):
            raise ValueError("Benchmark CSV has duplicate column names")

        runs = []
        for row in reader:
            if None in row or any(value is None for value in row.values()):
                raise ValueError(
                    f"CSV line {reader.line_num} has the wrong number of fields"
                )
            values = {name: row[name].strip() for name in RUN_FIELDS}
            required = ("scenario", "browser", "run_id", "metric", "unit", "status")
            empty = [name for name in required if not values[name]]
            if empty:
                raise ValueError(
                    f"CSV line {reader.line_num} is missing {', '.join(empty)}"
                )
            runs.append(
                Run(
                    workload=Workload(
                        values["scenario"],
                        values["condition_id"],
                        values["metric"],
                        values["unit"],
                    ),
                    browser=Browser(values["browser"], values["version"]),
                    run_id=values["run_id"],
                    status=values["status"].casefold(),
                    median=values["median"],
                    peak=values["peak"],
                    notes=values["notes"],
                )
            )
    return runs


def measurements(run: Run) -> tuple[float, float] | str:
    if run.status not in STATUSES:
        return "Unrecognized run status"
    if run.status != "ok":
        return run.status.capitalize()
    if not run.workload.condition:
        return "Missing condition ID"
    if not run.browser.version:
        return "Missing browser version"
    try:
        middle, peak = float(run.median), float(run.peak)
    except ValueError:
        return "Missing or invalid measurements"
    if not isfinite(middle) or not isfinite(peak) or peak < middle:
        return "Invalid median or peak"
    return middle, peak


def summarize(runs: list[Run]) -> Groups:
    identities: dict[str, set[tuple[str, str, Browser]]] = defaultdict(set)
    row_counts = Counter((run.workload, run.browser, run.run_id) for run in runs)
    for run in runs:
        identities[run.run_id].add(run.identity)

    groups: Groups = {}
    for run in runs:
        series = groups.setdefault(run.workload, {}).setdefault(run.browser, Series())
        if len(identities[run.run_id]) > 1:
            series.exclusions[
                "Run ID reused across browsers, scenarios, or conditions"
            ] += 1
        elif row_counts[run.workload, run.browser, run.run_id] > 1:
            series.exclusions["Duplicate measurement for the same run"] += 1
        else:
            result = measurements(run)
            if isinstance(result, str):
                series.exclusions[result] += 1
            else:
                middle, peak = result
                series.medians.append(middle)
                series.peaks.append(peak)
    return groups


def comparison_available(browsers: dict[Browser, Series]) -> bool:
    return (
        len(
            {
                browser.name.casefold()
                for browser, series in browsers.items()
                if series.eligible
            }
        )
        > 1
    )


def series_status(series: Series, compared: bool) -> str:
    if not series.medians:
        return "No valid runs"
    if not series.eligible:
        return f"Fewer than {MINIMUM_RUNS} valid runs"
    return "Compared" if compared else "Single-browser observations"


def write_summary(output: Path, groups: Groups) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    with output.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.writer(stream)
        writer.writerow(SUMMARY_FIELDS)
        for workload, browsers in sorted(groups.items()):
            compared = comparison_available(browsers)
            for browser, series in sorted(browsers.items()):
                writer.writerow(
                    (
                        workload.scenario,
                        workload.condition,
                        workload.metric,
                        workload.unit,
                        browser.name,
                        browser.version,
                        len(series.medians),
                        sum(series.exclusions.values()),
                        series.median,
                        series.peak,
                        series_status(series, compared),
                        format_exclusions(series.exclusions),
                    )
                )


def format_exclusions(exclusions: Counter[str]) -> str:
    return ", ".join(
        f"{reason} ({count})" for reason, count in sorted(exclusions.items())
    )


def format_value(value: float | None) -> str:
    if value is None:
        return "—"
    if value and (abs(value) < 0.01 or abs(value) >= 1_000_000_000):
        return f"{value:.3g}"
    return f"{value:,.2f}".rstrip("0").rstrip(".")


def workload_label(workload: Workload) -> str:
    metric = METRIC_LABELS.get(workload.metric, display_name(workload.metric))
    unit, _ = DISPLAY_UNITS.get(workload.unit, (workload.unit, 1))
    return f"{metric} ({unit})"


def display_name(identifier: str) -> str:
    words = identifier.replace("_", " ").replace("-", " ")
    return words[:1].upper() + words[1:]


def display_value(value: float | None, unit: str) -> float | None:
    _, divisor = DISPLAY_UNITS.get(unit, (unit, 1))
    return None if value is None else value / divisor


def chart_axis(minimum: float, maximum: float) -> str:
    first, last = format_value(minimum), format_value(maximum)
    if minimum == maximum:
        return f'<div class="axis" aria-hidden="true"><span>{first}</span></div>'
    if minimum < 0 < maximum:
        zero = f'<span class="axis-zero" style="left:{position(0, minimum, maximum):.4f}%">0</span>'
    else:
        zero = ""
    return f'<div class="axis" aria-hidden="true"><span>{first}</span>{zero}<span>{last}</span></div>'


def position(value: float, minimum: float, maximum: float) -> float:
    scale = max(-minimum, maximum)
    if scale == 0:
        return 0.0
    return 100 * (
        (value / scale - minimum / scale) / (maximum / scale - minimum / scale)
    )


def chart_track(middle: float, peak: float, minimum: float, maximum: float) -> str:
    zero = position(0, minimum, maximum)
    median_point = position(middle, minimum, maximum)
    peak_point = position(peak, minimum, maximum)
    width = abs(median_point - zero)
    start = min(median_point, zero)
    return (
        '<div class="track" aria-hidden="true">'
        f'<span class="origin" style="left:{zero:.4f}%"></span>'
        f'<span class="median" style="left:{start:.4f}%;width:{width:.4f}%"></span>'
        f'<span class="peak" style="left:{peak_point:.4f}%"></span></div>'
    )


def browser_label(browser: Browser) -> str:
    return f'{escape(browser.name)}<small class="version">{escape(browser.version or "Unknown version")}</small>'


def condition_label(workload: Workload) -> str:
    return (
        f"<code>{escape(workload.condition)}</code>"
        if workload.condition
        else "Missing"
    )


def render_chart(workload: Workload, browsers: dict[Browser, Series]) -> str:
    series_values = [
        (
            browser,
            series,
            display_value(series.median, workload.unit),
            display_value(series.peak, workload.unit),
        )
        for browser, series in sorted(browsers.items())
        if series.eligible
    ]
    if not series_values:
        return ""
    minimum = min(0.0, *(middle for _, _, middle, _ in series_values))
    maximum = max(0.0, *(peak for _, _, _, peak in series_values))

    rows = []
    for browser, series, middle, peak in series_values:
        track = chart_track(middle, peak, minimum, maximum)
        rows.append(
            f'<tr><th scope="row">{browser_label(browser)}</th><td class="plot">{track}</td>'
            f'<td class="num">{format_value(middle)}</td><td class="num">{format_value(peak)}</td>'
            f'<td class="num">{len(series.medians)}</td></tr>'
        )

    label = escape(workload_label(workload))
    title = escape(display_name(workload.scenario))
    status = (
        "Browser comparison"
        if comparison_available(browsers)
        else "Single-browser observations"
    )
    return f"""
      <figure>
        <figcaption>
          <h3>{label}</h3>
          <p>{status} &middot; Condition {condition_label(workload)}</p>
        </figcaption>
        <div class="scroll" role="region" aria-label="{title} – {label}" tabindex="0">
          <table>
            <thead><tr><th scope="col">Browser</th><th scope="col" class="plot">Scale</th>
              <th scope="col" class="num">Median</th><th scope="col" class="num">Peak</th>
              <th scope="col" class="num">Valid runs</th></tr></thead>
            <tbody>{"".join(rows)}</tbody>
            <tfoot><tr><td></td><td>{chart_axis(minimum, maximum)}</td><td colspan="3"></td></tr></tfoot>
          </table>
        </div>
      </figure>"""


def render_exclusions(groups: Groups) -> str:
    rows = []
    for workload, browsers in sorted(groups.items()):
        compared = comparison_available(browsers)
        for browser, series in sorted(browsers.items()):
            if series.eligible and not series.exclusions:
                continue
            middle = display_value(series.median, workload.unit)
            peak = display_value(series.peak, workload.unit)
            rows.append(f"""<tr>
              <th scope="row">{escape(display_name(workload.scenario))}
                <small>{escape(workload_label(workload))}</small></th>
              <td>{condition_label(workload)}</td><td>{browser_label(browser)}</td>
              <td class="num">{len(series.medians)}</td>
              <td class="num">{format_value(middle)}</td>
              <td class="num">{format_value(peak)}</td>
              <td>{series_status(series, compared)}<small>{escape(format_exclusions(series.exclusions))}</small></td>
            </tr>""")
    if not rows:
        return ""
    return f"""
      <section aria-labelledby="exclusions">
        <h2 id="exclusions">Excluded or insufficient measurements</h2>
        <p>Observed values use valid runs only. Each exclusion reason shows its affected row count.</p>
        <div class="scroll" role="region" aria-labelledby="exclusions" tabindex="0">
          <table>
            <thead><tr><th scope="col">Scenario and metric</th><th scope="col">Condition</th>
              <th scope="col">Browser</th><th class="num" scope="col">Valid runs</th>
              <th class="num" scope="col">Observed median</th><th class="num" scope="col">Observed peak</th>
              <th scope="col">Evidence status</th></tr></thead>
            <tbody>{"".join(rows)}</tbody>
          </table>
        </div>
      </section>"""


def render_notes(runs: Iterable[Run]) -> str:
    notes: dict[tuple[str, str, Browser, str], set[str]] = defaultdict(set)
    for run in runs:
        if run.notes:
            notes[(*run.identity, run.notes)].add(run.run_id)
    if not notes:
        return ""
    rows = []
    for (scenario, condition, browser, note), run_ids in sorted(notes.items()):
        condition = f"<code>{escape(condition)}</code>" if condition else "Missing"
        rows.append(f"""<tr>
          <th scope="row">{escape(display_name(scenario))}</th><td>{condition}</td>
          <td>{browser_label(browser)}</td><td class="num">{len(run_ids)}</td><td>{escape(note)}</td>
        </tr>""")
    return f"""
      <section>
        <details>
          <summary>Recorded run notes ({len(rows)})</summary>
          <div class="scroll" role="region" aria-label="Recorded run notes" tabindex="0">
            <table>
              <thead><tr><th scope="col">Scenario</th><th scope="col">Condition</th>
                <th scope="col">Browser</th><th scope="col" class="num">Runs</th><th scope="col">Note</th>
              </tr></thead>
              <tbody>{"".join(rows)}</tbody>
            </table>
          </div>
        </details>
      </section>"""


STYLES = """
  :root {
    color-scheme: light;
    font: 16px/1.55 'Segoe UI', system-ui, sans-serif;
    color: #17233a;
    background: #f1f4f9;
  }
  * { box-sizing: border-box; }
  body { margin: 0; }
  header { background: #14213a; color: #fff; }
  header > div, main { max-width: 77rem; margin: auto; padding: 2.5rem clamp(1rem, 5vw, 4rem); }
  header strong { color: #fff; }
  header p { color: #dce6f6; }
  h1, h2, h3, p { margin: 0; }
  h1 { font-size: clamp(1.7rem, 5.5vw, 3.2rem); letter-spacing: -.045em; line-height: 1.1; }
  h2 { font-size: clamp(1.3rem, 3vw, 1.75rem); letter-spacing: -.02em; }
  h3 { font-size: 1.15rem; }
  p { max-width: 70ch; margin-top: .6rem; color: #465570; }
  main > section + section { margin-top: 2.5rem; }
  dl { display: flex; flex-wrap: wrap; gap: 1.1rem 2rem; margin: 1.5rem 0 0; }
  dt { color: #c3d3ed; font-size: .875rem; }
  dd { margin: 0; font-size: 1.75rem; line-height: 1.3; font-variant-numeric: tabular-nums; }
  figure, details { margin: .9rem 0 0; border: 1px solid #cbd5e5; border-radius: .75rem; background: #fff; }
  figcaption { padding: 1rem 1.25rem; }
  figcaption p { margin-top: .15rem; font-size: .875rem; overflow-wrap: anywhere; }
  code { font: .88em ui-monospace, monospace; overflow-wrap: anywhere; }
  .scroll { overflow-x: auto; border-radius: .45rem; background: #fff; }
  .scroll:focus-visible, summary:focus-visible { outline: 2px solid #243dba; outline-offset: .2rem; }
  section > .scroll { margin-top: .8rem; border: 1px solid #cbd5e5; }
  table { width: 100%; border-collapse: collapse; text-align: left; font-size: .875rem; }
  th, td { padding: .65rem 1.25rem; vertical-align: middle; }
  thead { background: #e7edf7; color: #283854; }
  thead th, .num { white-space: nowrap; }
  tr + tr > * { border-top: 1px solid #e0e7f1; }
  tfoot td { padding-top: 0; }
  .num { text-align: right; font-variant-numeric: tabular-nums; }
  .plot { min-width: 12rem; width: 40%; }
  small { display: block; color: #465570; overflow-wrap: anywhere; }
  small:empty { display: none; }
  .version { font-variant-numeric: tabular-nums; }
  .track { position: relative; height: 1.1rem; margin: 0 .4rem; border-radius: .22rem; background: #e6ecf5; }
  .origin { position: absolute; top: 0; bottom: 0; border-left: 1px solid #5d6f89; }
  .median { position: absolute; height: 100%; border-radius: .18rem; background: #354dcd; }
  .peak { position: absolute; top: 50%; width: .52rem; height: .52rem;
    transform: translate(-50%, -50%) rotate(45deg); background: #b45309;
    outline: 1px solid #fff; }
  .axis { position: relative; display: flex; justify-content: space-between;
    color: #465570; font-size: .76rem; margin: 0 .35rem; gap: .5rem; }
  .axis-zero { position: absolute; transform: translateX(-50%); }
  .legend { list-style: none; display: flex; flex-wrap: wrap; gap: .6rem 1.5rem; padding: 0; margin: .75rem 0 0; }
  .legend li { display: flex; align-items: center; gap: .6rem; }
  .legend span { display: inline-block; width: .62rem; height: .62rem; background: #354dcd; border-radius: .15rem; }
  .legend li:nth-child(2) span { background: #b45309; border-radius: 0; transform: rotate(45deg); }
  summary { cursor: pointer; padding: .8rem 1.25rem; font-weight: 600; }
  footer { margin-top: 2.5rem; border-top: 1px solid #cbd5e5; padding-top: .5rem; font-size: .875rem; }
  @media print {
    body { print-color-adjust: exact; }
    header { background: #fff; color: #17233a; }
    header p, dt, header strong { color: #17233a; }
    header > div, main { padding: .8rem 0; }
    figure { break-inside: avoid; }
    .scroll { overflow: visible; }
  }
"""


def render_report(source_name: str, runs: list[Run], groups: Groups) -> str:
    comparisons = sum(comparison_available(browsers) for browsers in groups.values())
    excluded = sum(
        sum(series.exclusions.values())
        for browsers in groups.values()
        for series in browsers.values()
    )
    charts: dict[str, list[str]] = defaultdict(list)
    for workload, browsers in sorted(groups.items()):
        chart = render_chart(workload, browsers)
        if chart:
            charts[workload.scenario].append(chart)
    sections = "\n".join(
        f"<section><h2>{escape(display_name(scenario))}</h2>{''.join(figures)}</section>"
        for scenario, figures in charts.items()
    )
    if not sections:
        sections = f"""
          <section><h2>Insufficient benchmark evidence</h2>
          <p>Charts require at least {MINIMUM_RUNS} valid runs for one browser version and condition.</p></section>"""
    if not comparisons:
        notice = "<p>No cross-browser comparison meets the evidence requirements.</p>"
    else:
        notice = ""
    legend = (
        """
      <ul class="legend" aria-label="Chart legend">
        <li><span aria-hidden="true"></span>Median of run medians</li>
        <li><span aria-hidden="true"></span>Highest run peak</li>
      </ul>"""
        if charts
        else ""
    )
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Browser benchmark report</title>
  <style>{STYLES}</style>
</head>
<body>
  <header><div>
    <h1>Browser benchmark report</h1>
    <p>Comparisons use at least {MINIMUM_RUNS} distinct valid runs per browser version and at least two browser
      families under the same scenario, condition, metric, and unit.</p>
    {notice}
    <dl>
      <div><dt>Recorded run IDs</dt><dd>{len({run.run_id for run in runs})}</dd></div>
      <div><dt>Comparable metric groups</dt><dd>{comparisons}</dd></div>
      <div><dt>Excluded measurement rows</dt><dd>{excluded}</dd></div>
    </dl>
  </div></header>
  <main>
    {legend}
    {sections}
    {render_exclusions(groups)}
    {render_notes(runs)}
    <footer><p>Source <code>{escape(source_name)}</code></p></footer>
  </main>
</body>
</html>
"""


def generate_report(source: Path, output: Path, summary: Path | None = None) -> None:
    paths = [source, output] if summary is None else [source, output, summary]
    if len({path.resolve() for path in paths}) != len(paths):
        raise ValueError("The input, report, and summary must use distinct paths")
    runs = read_runs(source)
    groups = summarize(runs)
    document = render_report(source.name, runs, groups)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("\n".join(line.rstrip() for line in document.split("\n")), encoding="utf-8")
    if summary is not None:
        write_summary(summary, groups)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "input", type=Path, help="Raw run_metrics.csv produced by the runner"
    )
    parser.add_argument(
        "--output",
        type=Path,
        help="HTML path (defaults to report.html alongside the input)",
    )
    parser.add_argument("--summary", type=Path, help="Optional summary CSV path")
    args = parser.parse_args()
    try:
        generate_report(
            args.input, args.output or args.input.with_name("report.html"), args.summary
        )
    except (OSError, ValueError, csv.Error) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
