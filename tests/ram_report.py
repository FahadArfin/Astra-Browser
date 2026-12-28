"""Render the results.json produced by ram_delta.py as a RAM chart and CSV.

    python -B tests/ram_report.py out/ram_delta11

The CSV leaves unavailable readings blank and reports peaks over observed samples.
"""

import argparse
import csv
from html import escape
import json
from math import ceil, isfinite
from pathlib import Path
import re
from statistics import median


RUNS = {
    "baseline": ("wait", ("Baseline before wait", "Baseline after ordinary wait")),
    "candidate": (
        "Ctrl+Shift+F8",
        ("Candidate before reclaim", "Candidate after manual reclaim"),
    ),
}
CHART_METRICS = {
    "private_ws_bytes": "Private working set",
    "private_commit_bytes": "Private commit",
}
REQUIRED_METRICS = (*CHART_METRICS, "process_count")
METRICS = REQUIRED_METRICS + (
    "dedicated_vram_bytes",
    "shared_gpu_memory_bytes",
    "dedicated_vram_lower_bound_bytes",
    "shared_gpu_memory_lower_bound_bytes",
)
CSV_FIELDS = (
    "run",
    "action",
    "recorded_version",
    "sha256",
    "phase",
    "row_type",
    "sample_index",
    "elapsed_seconds",
    *METRICS,
)
MIB = 2**20


def read_results(source):
    report = json.loads(source.read_text(encoding="utf-8"))
    if report["status"] != "passed":
        raise ValueError("The benchmark must pass before it can be reported")

    csv_rows, phases = [], []
    for role, (action, labels) in RUNS.items():
        run = report[role]
        if run["action"] != action:
            raise ValueError(f"{role} action must be {action!r}")
        version, sha256 = run["version"], run["sha256"]
        if (
            not isinstance(version, str)
            or not version
            or not re.fullmatch(r"[0-9a-f]{64}", sha256)
        ):
            raise ValueError(f"Invalid {role} executable identity")
        if version.startswith("sha256-") and version != f"sha256-{sha256[:16]}":
            raise ValueError(f"{role} fingerprint disagrees with its recorded SHA-256")
        for phase, label in zip(("before", "after"), labels):
            context = f"{role} {phase}"
            result = run[phase]
            samples = result["samples"]
            if not samples:
                raise ValueError(f"No memory samples for {context}")
            metadata = dict(
                run=role,
                action=action,
                recorded_version=version,
                sha256=sha256,
                phase=phase,
            )
            for index, sample in enumerate(samples, 1):
                elapsed = sample["elapsed_seconds"]
                if (
                    type(elapsed) not in (int, float)
                    or not isfinite(elapsed)
                    or elapsed < 0
                ):
                    raise ValueError(
                        f"Invalid elapsed time for {context} sample {index}"
                    )
                values = {key: sample.get(key) for key in METRICS}
                for key, value in values.items():
                    if value is None and key not in REQUIRED_METRICS:
                        continue
                    if type(value) is not int or value < 0:
                        raise ValueError(f"Invalid {key} for {context} sample {index}")
                csv_rows.append(
                    dict(
                        metadata,
                        row_type="sample",
                        sample_index=index,
                        elapsed_seconds=elapsed,
                        **values,
                    )
                )

            medians, peaks = {}, {}
            for key in METRICS:
                available = [
                    sample[key] for sample in samples if sample.get(key) is not None
                ]
                medians[key] = (
                    median(available) if len(available) == len(samples) else None
                )
                peaks[key] = max(available, default=None)
                if result["median"].get(key) != medians[key]:
                    raise ValueError(
                        f"Recorded {key} median disagrees with samples for {context}"
                    )
            csv_rows.extend(
                (
                    dict(metadata, row_type="median", **medians),
                    dict(metadata, row_type="peak", **peaks),
                )
            )
            phases.append((label, medians, peaks))
    return csv_rows, phases


def draw_chart(phases):
    largest_mib = (
        max(peaks[key] for _, _, peaks in phases for key in CHART_METRICS) / MIB
    )
    target_tick = max(1, ceil(largest_mib / 4))
    magnitude = 10 ** (len(str(target_tick)) - 1)
    step = next(
        factor * magnitude
        for factor in (1, 2, 5, 10)
        if factor * magnitude >= target_tick
    )
    plot_x, plot_width = 276, 470

    def x(value):
        return plot_x + plot_width * value / (4 * step)

    def description(key, name):
        values = ". ".join(
            f"{label}, median {medians[key] / MIB:.1f} MiB, observed peak {peaks[key] / MIB:.1f} MiB"
            for label, medians, peaks in phases
        )
        return f"{name}. {values}."

    details = " ".join(description(key, name) for key, name in CHART_METRICS.items())
    svg = [
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1040 610" width="1040" height="610" '
        'role="img" aria-labelledby="title description">',
        '<title id="title">Astra RAM for wait and manual reclaim</title>',
        '<desc id="description">Each run used 9 static local pages. The baseline waited and the '
        f"candidate received Ctrl+Shift+F8. {escape(details)}</desc>",
        "<style>text{font-family:system-ui,sans-serif;fill:#172235;font-size:14px}"
        ".headline{font-size:29px;font-weight:700}.metric{font-size:20px;font-weight:650}"
        ".secondary{fill:#46566e}.axis{font-size:12px;fill:#46566e}"
        ".reading{font-variant-numeric:tabular-nums;font-weight:600}</style>",
        '<rect width="1040" height="610" rx="16" fill="#f0f4f9"/>',
        '<text x="28" y="47" class="headline">Astra RAM for wait and manual reclaim</text>',
        '<text x="28" y="73" class="secondary">9 static local pages per run · Windows job process totals</text>',
    ]
    for panel, (key, name) in enumerate(CHART_METRICS.items()):
        top = 95 + panel * 235
        svg.extend(
            (
                f'<rect x="24" y="{top}" width="992" height="219" rx="12" fill="white" stroke="#dce3ec"/>',
                f'<text x="44" y="{top + 32}" class="metric">{name}</text>',
                f'<text x="866" y="{top + 32}" text-anchor="end" class="axis">Median (MiB)</text>',
                f'<text x="992" y="{top + 32}" text-anchor="end" class="axis">Sample peak (MiB)</text>',
            )
        )
        for tick in range(5):
            grid_x = x(tick * step)
            svg.extend(
                (
                    f'<line x1="{grid_x:g}" y1="{top + 51}" x2="{grid_x:g}" y2="{top + 183}" stroke="#dce3ec"/>',
                    f'<text x="{grid_x:g}" y="{top + 201}" text-anchor="middle" class="axis">{tick * step:,}</text>',
                )
            )
        for row, (label, medians, peaks) in enumerate(phases):
            y = top + 66 + row * 34
            center = medians[key] / MIB
            peak = peaks[key] / MIB
            width = x(center) - plot_x
            peak_x = x(peak)
            color = "#325a9f" if row < 2 else "#087568"
            svg.extend(
                (
                    f'<text x="44" y="{y + 5}">{escape(label)}</text>',
                    f'<rect x="{plot_x}" y="{y - 7}" width="{width:.2f}" height="14" rx="3" fill="{color}"/>',
                    f'<line x1="{x(center):.2f}" y1="{y}" x2="{peak_x:.2f}" y2="{y}" stroke="{color}"/>',
                    f'<line x1="{peak_x:.2f}" y1="{y - 10}" x2="{peak_x:.2f}" y2="{y + 10}" '
                    'stroke="#172235" stroke-width="2"/>',
                    f'<text x="866" y="{y + 5}" text-anchor="end" class="reading">{center:,.1f}</text>',
                    f'<text x="992" y="{y + 5}" text-anchor="end" class="reading">{peak:,.1f}</text>',
                )
            )
    svg.extend(
        (
            '<text x="28" y="573" class="secondary">Bars show medians and vertical marks show observed sample peaks.</text>',
            '<text x="28" y="594" class="secondary">The baseline waited while the candidate received Ctrl+Shift+F8.</text>',
            "</svg>",
        )
    )
    return "\n".join(svg) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "folder", type=Path, help="Directory containing the benchmark results.json"
    )
    args = parser.parse_args()
    source = args.folder / "results.json"
    try:
        rows, phases = read_results(source)
        chart = draw_chart(phases)
        chart_path = args.folder / "ram_comparison.svg"
        csv_path = args.folder / "ram_comparison.csv"
        chart_path.write_text(chart, encoding="utf-8")
        with csv_path.open("w", newline="", encoding="utf-8") as stream:
            writer = csv.DictWriter(stream, fieldnames=CSV_FIELDS)
            writer.writeheader()
            writer.writerows(rows)
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"Could not report {source}: {error}\n")
    print(chart_path)
    print(csv_path)


if __name__ == "__main__":
    main()
