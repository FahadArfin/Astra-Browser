"""Render a standalone report from the validated GPU playback comparison."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime
from html import escape
import json
from math import floor, isfinite, log10
from pathlib import Path
import re
from statistics import median


CODECS = {
    "av1": ("AV1", "Dav1dVideoDecoder"),
    "vp9": ("VP9", "VpxVideoDecoder"),
    "h264": ("H.264", "FFmpegVideoDecoder"),
}
MODES = {"auto": "Automatic D3D11", "software-control": "Software control"}
TRIAL_NUMBERS = range(1, 5)
MIB = 1024**2
SHARED_GPU_KEY = "shared_gpu_memory_bytes"
SHARED_GPU_LOWER_BOUND_KEY = "shared_gpu_memory_lower_bound_bytes"


@dataclass(frozen=True)
class Metric:
    key: str
    name: str
    unit: str
    delta_unit: str
    decimals: int


METRICS = (
    Metric("system_cpu_percent", "Browser job CPU", "% of machine", "pp", 2),
    Metric("private_ws_bytes", "Private working set", "MiB", "MiB", 1),
    Metric("dedicated_vram_bytes", "Dedicated GPU memory", "MiB", "MiB", 1),
    Metric(SHARED_GPU_KEY, "Shared GPU memory", "MiB", "MiB", 1),
)
SAMPLE_COLUMNS = (
    ("seconds_after_begin", "Time (s)"),
    ("process_count", "Processes"),
    ("private_ws_bytes", "Private working set (bytes)"),
    ("private_commit_bytes", "Private commit (bytes)"),
    ("dedicated_vram_bytes", "Dedicated GPU (bytes)"),
    (SHARED_GPU_KEY, "Shared GPU (bytes)"),
    ("dedicated_vram_lower_bound_bytes", "Dedicated GPU lower bound (bytes)"),
    (SHARED_GPU_LOWER_BOUND_KEY, "Shared GPU lower bound (bytes)"),
    ("gpu_percent", "GPU (%)"),
    ("video_decode_percent", "VideoDecode (%)"),
    ("video_codec_percent", "VideoCodec (%)"),
)


@dataclass(frozen=True)
class Trial:
    number: int
    mode: str
    decoder: str
    record: dict

    def value(self, metric: Metric) -> float | None:
        if metric.key == "system_cpu_percent":
            return self.record.get(metric.key)
        values = [
            sample[metric.key]
            for sample in self.record["samples"]
            if sample.get(metric.key) is not None
        ]
        return median(values) / MIB if values else None

    def coverage(self, metric: Metric) -> int:
        return sum(
            sample.get(metric.key) is not None for sample in self.record["samples"]
        )


@dataclass(frozen=True)
class Pair:
    hardware: Trial
    software: Trial

    @property
    def trials(self) -> tuple[Trial, Trial]:
        return self.hardware, self.software


@dataclass(frozen=True)
class Report:
    utc: datetime
    exe_sha256: str
    fixtures: dict
    pairs: dict[str, list[Pair]]


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def sha256(value: object) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def nonnegative(value: object) -> bool:
    return type(value) in (int, float) and isfinite(value) and value >= 0


def count(value: object) -> bool:
    return type(value) is int and value >= 0


def validate_trial(run: dict, width: int, height: int) -> Trial:
    codec, number, mode = (run[key] for key in ("codec", "run", "mode"))
    require(
        type(number) is int and number in TRIAL_NUMBERS and mode in MODES,
        "Expected trial numbers 1–4 with auto and software-control modes",
    )
    require(
        run["passed"] is True and run["graceful_exit"] is True,
        "Trial did not pass and exit cleanly",
    )
    require(
        run["visible"] is True
        and run["height"] == height
        and run["size"] == [width, height],
        "Trial was not visible at the verified fixture dimensions",
    )
    require(run["checks"]["frames"] is True, "Trial lacks the foreground frame check")
    foreground = run["foreground"]
    expected_frames = foreground["total_frames"]
    dropped = foreground["dropped_frames"]
    require(
        nonnegative(foreground["wall_seconds"])
        and foreground["wall_seconds"] >= 3.9
        and nonnegative(foreground["speed"])
        and 0.9 <= foreground["speed"] <= 1.1
        and count(expected_frames)
        and count(dropped)
        and dropped < expected_frames
        and count(run["frame_intervals"])
        and run["frame_intervals"] > 1,
        "Trial foreground interval does not meet playback checks",
    )
    require(
        run.get("startup_drops") is None or count(run["startup_drops"]),
        "Invalid pre-measurement drop count",
    )
    require(
        foreground.get("non_dropped_fps") is None
        or nonnegative(foreground["non_dropped_fps"]),
        "Invalid delivered frame rate",
    )
    require(
        run.get("system_cpu_percent") is None or nonnegative(run["system_cpu_percent"]),
        "Invalid browser job CPU",
    )
    samples = run["samples"]
    require(isinstance(samples, list), "Raw samples must be a list")
    for sample in samples:
        require(
            all(
                sample.get(key) is None or nonnegative(sample[key])
                for key, _ in SAMPLE_COLUMNS
            ),
            "Invalid sampled counter",
        )

    hardware = mode == "auto"
    decoder = "D3D11VideoDecoder" if hardware else CODECS[codec][1]
    identity_check = (
        "stable_d3d11_platform_decoder" if hardware else "stable_software_decoder"
    )
    require(
        run["players"]
        == [{"kVideoDecoderName": decoder, "kIsPlatformVideoDecoder": hardware}]
        and run["checks"][identity_check] is True,
        f"Trial lacks an identified {decoder} decoder",
    )
    if hardware:
        require(
            run["checks"]["decode_or_codec_activity"] is True
            and any(
                sample.get(key) is not None and sample[key] > 0
                for sample in samples
                for key in ("video_decode_percent", "video_codec_percent")
            ),
            "Automatic trial lacks observed video-engine activity",
        )
    return Trial(number, mode, decoder, run)


def load_report(source: Path) -> Report:
    data = json.loads(source.read_text(encoding="utf-8-sig"))
    try:
        utc = datetime.fromisoformat(data["utc"])
        require(utc.utcoffset() is not None, "Source timestamp needs a timezone")
        exe_hash = data["exe_sha256"]
        require(sha256(exe_hash), "Source lacks a valid executable SHA-256")
        fixtures = data["fixtures"]
        for codec, (name, _) in CODECS.items():
            fixture = fixtures[codec]
            stream = fixture["stream"]
            require(
                sha256(fixture["sha256"])
                and stream["codec_name"] == codec
                and (
                    stream["width"],
                    stream["height"],
                    stream["avg_frame_rate"],
                    stream["pix_fmt"],
                )
                == (3840, 2160, "60/1", "yuv420p"),
                f"Invalid verified 4K60 fixture for {name}",
            )

        trials = {}
        for raw in data["runs"]:
            codec = raw["codec"]
            require(
                codec in CODECS, "The paired report expects only AV1, VP9, and H.264"
            )
            try:
                stream = fixtures[codec]["stream"]
                trial = validate_trial(raw, stream["width"], stream["height"])
                key = (codec, trial.number, trial.mode)
                require(key not in trials, "Duplicate trial")
                trials[key] = trial
            except (
                ValueError,
                KeyError,
                TypeError,
                AttributeError,
                OverflowError,
            ) as error:
                label = f"{CODECS[codec][0]} trial {raw.get('run')} ({raw.get('mode')})"
                raise ValueError(f"{label}: {error}") from error

        pairs = {}
        for codec, (name, _) in CODECS.items():
            pairs[codec] = []
            for number in TRIAL_NUMBERS:
                hardware = trials.get((codec, number, "auto"))
                software = trials.get((codec, number, "software-control"))
                require(
                    hardware is not None and software is not None,
                    f"{name} trial {number} requires both decoder modes",
                )
                pairs[codec].append(Pair(hardware, software))
        return Report(utc, exe_hash, fixtures, pairs)
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError(
            f"Incomplete or invalid codec comparison evidence: {error}"
        ) from error


def format_value(value: float | None, decimals: int) -> str:
    return "Unavailable" if value is None else f"{value:,.{decimals}f}"


def format_signed(value: float, decimals: int) -> str:
    rounded = round(value, decimals)
    return (
        f"{rounded:+,.{decimals}f}".replace("-", "−")
        if rounded
        else f"{rounded + 0:.{decimals}f}"
    )


def raw_value(value: int | float | None) -> str:
    return "Unavailable" if value is None else str(value)


def axis_limit(report: Report, metric: Metric) -> float:
    values = (
        trial.value(metric)
        for pairs in report.pairs.values()
        for pair in pairs
        for trial in pair.trials
    )
    maximum = max((value for value in values if value is not None), default=0)
    if maximum <= 1:
        return 1
    power = 10 ** floor(log10(maximum))
    return next(
        power * step
        for step in (1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10)
        if power * step >= maximum
    )


def render_medians(pairs: list[Pair], metric: Metric) -> str:
    comparable = [
        (pair.hardware.value(metric), pair.software.value(metric)) for pair in pairs
    ]
    matched = [
        (hardware, software)
        for hardware, software in comparable
        if hardware is not None and software is not None
    ]
    hardware_values = [hardware for hardware, _ in matched]
    software_values = [software for _, software in matched]
    hardware = median(hardware_values) if matched else None
    software = median(software_values) if matched else None
    if hardware is None or software is None:
        delta = "Delta unavailable"
    else:
        difference = hardware - software
        absolute = f"{format_signed(difference, metric.decimals)} {metric.delta_unit}"
        relative = (
            f" ({format_signed(100 * difference / software, 1)}%)" if software else ""
        )
        delta = f"{absolute}{relative} vs software"
    return f"""
      <dl class="medians">
        <div><dt>Automatic median</dt><dd>{format_value(hardware, metric.decimals)}</dd></div>
        <div><dt>Software median</dt><dd>{format_value(software, metric.decimals)}</dd></div>
      </dl>
      <p class="delta">{delta}<small>{len(matched)} of {len(pairs)} measured pairs</small></p>"""


def render_bars(pair: Pair, metric: Metric, maximum: float) -> str:
    rows = []
    for trial in pair.trials:
        value = trial.value(metric)
        fill = (
            f'<span class="fill {trial.mode}" style="width:{100 * (value / maximum):.8f}%"></span>'
            if value is not None
            else ""
        )
        style = "track missing" if value is None else "track"
        rows.append(f"""<div class="bar-row">
          <span aria-hidden="true" class="{style}">{fill}</span>
          <span class="value"><span class="sr-only">{MODES[trial.mode]} </span>
            {format_value(value, metric.decimals)}</span>
        </div>""")
    return f"<li><strong>Trial {pair.hardware.number}</strong><div>{''.join(rows)}</div></li>"


def render_metric(codec: str, pairs: list[Pair], metric: Metric, maximum: float) -> str:
    heading = f"{codec}-{metric.key}"
    return f"""
      <article class="metric" aria-labelledby="{heading}">
        <h3 id="{heading}">{metric.name}</h3><p class="unit">{metric.unit}</p>
        {render_medians(pairs, metric)}
        <ul class="bars" aria-label="Per-trial values">{"".join(render_bars(pair, metric, maximum) for pair in pairs)}</ul>
        <div class="axis" aria-hidden="true"><span>0</span><span>{maximum / 2:g}</span><span>{maximum:g}</span></div>
      </article>"""


def render_drops(pairs: list[Pair]) -> str:
    rows = []
    for mode, name in MODES.items():
        trials = [
            trial for pair in pairs for trial in pair.trials if trial.mode == mode
        ]
        startup = [trial.record.get("startup_drops") for trial in trials]
        known = [value for value in startup if value is not None]
        if not known:
            before = "Unavailable"
        elif min(known) == max(known):
            before = str(min(known))
        else:
            before = f"{min(known)}–{max(known)}"
        if 0 < len(known) < len(trials):
            before += f" ({len(known)} of {len(trials)} trials)"
        frames = sum(trial.record["foreground"]["total_frames"] for trial in trials)
        dropped = sum(trial.record["foreground"]["dropped_frames"] for trial in trials)
        rows.append(
            f'<tr><th scope="row">{name}</th><td>{before}</td><td>{dropped:,} / {frames:,}</td></tr>'
        )
    return render_table(
        "Dropped frames",
        ("Decoder mode", "Before measurement per trial", "During measurement / frames"),
        rows,
    )


def render_table(label: str, headings: tuple[str, ...], rows: list[str]) -> str:
    headers = "".join(f'<th scope="col">{heading}</th>' for heading in headings)
    return f"""<div class="table-scroll" role="region" aria-label="{label}" tabindex="0">
      <table aria-label="{label}"><thead><tr>{headers}</tr></thead><tbody>{"".join(rows)}</tbody></table>
    </div>"""


def render_trial_table(pairs: list[Pair]) -> str:
    show_shared_bound = any(
        sample.get(SHARED_GPU_KEY) is None
        and sample.get(SHARED_GPU_LOWER_BOUND_KEY) is not None
        for pair in pairs
        for trial in pair.trials
        for sample in trial.record["samples"]
    )
    shared_bound = Metric(
        SHARED_GPU_LOWER_BOUND_KEY, "Shared GPU lower bound", "MiB", "MiB", 1
    )
    trial_metrics = (*METRICS, shared_bound) if show_shared_bound else METRICS
    rows = []
    for pair in pairs:
        for trial in pair.trials:
            foreground = trial.record["foreground"]
            metric_cells = []
            for metric in trial_metrics:
                value = format_value(trial.value(metric), metric.decimals)
                coverage = (
                    f"<small>{trial.coverage(metric)}/{len(trial.record['samples'])} samples</small>"
                    if metric.unit == "MiB"
                    else ""
                )
                metric_cells.append(f"<td>{value}{coverage}</td>")
            rows.append(f"""<tr><th scope="row">{trial.number} · {MODES[trial.mode]}</th>
              <td><code>{trial.decoder}</code></td>{"".join(metric_cells)}
              <td>{raw_value(trial.record.get("startup_drops"))}</td><td>{foreground["dropped_frames"]}</td>
              <td>{foreground["total_frames"]}</td><td>{format_value(foreground.get("non_dropped_fps"), 2)}</td>
              <td>{format_value(foreground["wall_seconds"], 3)}</td></tr>""")
    return render_table(
        "Trial rows",
        (
            "Trial and mode",
            "Decoder",
            "Job CPU (% of machine)",
            "Private working set (MiB)",
            "Dedicated GPU (MiB)",
            "Shared GPU (MiB)",
            *(("Shared GPU lower bound (MiB)",) if show_shared_bound else ()),
            "Drops before",
            "Drops during",
            "Frames during",
            "Delivered fps",
            "Window (s)",
        ),
        rows,
    )


def render_samples(pairs: list[Pair]) -> str:
    rows = []
    for pair in pairs:
        for trial in pair.trials:
            for sample in trial.record["samples"]:
                counters = "".join(
                    f"<td>{raw_value(sample.get(key))}</td>"
                    for key, _ in SAMPLE_COLUMNS
                )
                rows.append(
                    f'<tr><th scope="row">{trial.number} · {MODES[trial.mode]}</th>{counters}</tr>'
                )
    if not rows:
        return "<p>No counter samples are available for these trials.</p>"
    return render_table(
        "Raw counter samples",
        ("Trial and mode", *(heading for _, heading in SAMPLE_COLUMNS)),
        rows,
    )


def render_codec(report: Report, codec: str, scales: dict[str, float]) -> str:
    name, software = CODECS[codec]
    pairs = report.pairs[codec]
    fixture_hash = report.fixtures[codec]["sha256"]
    charts = "".join(
        render_metric(codec, pairs, metric, scales[metric.key]) for metric in METRICS
    )
    return f"""
    <section class="codec" id="codec-{codec}" data-codec="{codec}" aria-labelledby="heading-{codec}">
      <div class="codec-heading">
        <h2 id="heading-{codec}">{name}</h2>
        <p>{len(pairs)} paired trials · Software control <code>{software}</code></p>
      </div>
      <ul class="legend" aria-label="Decoder modes">
        <li><span class="fill auto" aria-hidden="true"></span>Automatic D3D11</li>
        <li><span class="fill software-control" aria-hidden="true"></span>Software control</li>
      </ul>
      <div class="metrics">{charts}</div>
      <section class="evidence" aria-labelledby="drops-{codec}">
        <h3 id="drops-{codec}">Dropped frames</h3>
        <p>The measured interval starts after the initial playback, seek, and warmup.</p>
        {render_drops(pairs)}
      </section>
      <details class="evidence" open>
        <summary>Trial rows</summary>
        {render_trial_table(pairs)}
      </details>
      <details class="evidence">
        <summary>Raw counter samples</summary>
        {render_samples(pairs)}
      </details>
      <p class="digest">Fixture SHA-256 <code>{fixture_hash}</code></p>
    </section>"""


STYLES = """
  :root { color-scheme: light; font: 16px/1.55 'Segoe UI', system-ui, sans-serif;
    color: #172d30; background: #f1f5f3; --line: #cddbd5; --subtle: #45605c;
    --hardware: #126c60; --software: #9c4626; }
  *, *::before, *::after { box-sizing: border-box; }
  body { margin: 0; }
  [hidden] { display: none !important; }
  :focus-visible { outline: 3px solid #2940a7; outline-offset: 3px; }
  h1, h2, h3, p, ul, dl, dd { margin: 0; }
  header { background: #102e30; color: #f2fbf6; }
  .wrap { max-width: 76rem; margin-inline: auto; padding-inline: clamp(1rem, 4vw, 3rem); }
  header .wrap { padding-block: clamp(2rem, 5vw, 4rem); }
  h1 { font-size: clamp(2.1rem, 6vw, 4rem); letter-spacing: -.055em; line-height: 1.04; }
  header p { max-width: 58ch; margin-top: .9rem; color: #cfe5da; font-size: 1.05rem; }
  main { padding-block: 1.8rem 3rem; }
  h2 { font-size: clamp(1.65rem, 3vw, 2.1rem); letter-spacing: -.03em; line-height: 1.25; }
  h3, summary { font-size: 1.1rem; font-weight: 700; }
  .picker { border: 0; padding: 0; margin: 0 0 1.6rem; min-inline-size: 0; }
  .picker legend { font-size: .9rem; font-weight: 700; margin-bottom: .5rem; }
  .choices, .fallback ul, .legend { display: flex; flex-wrap: wrap; gap: .5rem; padding: 0; list-style: none; }
  .choices label, .fallback a { display: inline-block; min-width: 4.65rem; padding: .43rem .85rem;
    background: white; border: 1px solid var(--line); border-radius: .45rem; color: #163433;
    text-align: center; font-weight: 700; cursor: pointer; }
  .choices input:checked + label { background: #143f3b; border-color: #143f3b; color: white; }
  .choices input:focus-visible + label { outline: 3px solid #2940a7; outline-offset: 3px; }
  .fallback { margin-bottom: 1.6rem; }
  .codec:not([hidden]) + .codec:not([hidden]) { margin-top: 2.5rem; }
  .codec-heading p, .unit, .digest, .methods p, .evidence p { color: var(--subtle); }
  code { font: .88em ui-monospace, Consolas, monospace; overflow-wrap: anywhere; }
  .legend { gap: .5rem 1.3rem; margin: .9rem 0 .7rem; font-size: .86rem; }
  .legend li { display: flex; align-items: center; gap: .46rem; }
  .legend .fill { width: .9rem; height: .55rem; }
  .metrics { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 29rem), 1fr)); gap: .85rem; }
  .metric, .evidence, .methods { min-width: 0; border: 1px solid var(--line); border-radius: .65rem; background: white; }
  .metric { padding: clamp(.85rem, 2.5vw, 1.3rem); }
  .metric h3 { line-height: 1.25; }
  .unit { margin-top: .1rem; font-size: .84rem; }
  .medians { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: .5rem;
    margin-top: .8rem; padding: .5rem .65rem; background: #ebf2ef; border-radius: .4rem; }
  dt, .delta small { color: var(--subtle); font-size: .78rem; }
  dd { font-size: clamp(.92rem, 2.7vw, 1.5rem); font-weight: 700; font-variant-numeric: tabular-nums; }
  .delta { display: flex; flex-wrap: wrap; align-items: baseline; gap: .1rem .5rem; margin-block: .45rem .7rem;
    font-size: .86rem; font-weight: 650; }
  .delta small { font-weight: 400; }
  .bars { list-style: none; padding: 0; }
  .bars li { display: grid; align-items: center; grid-template-columns: 3.3rem minmax(0, 1fr); gap: .35rem;
    padding: .37rem 0; border-top: 1px solid #e1eae5; font-size: .82rem; }
  .bar-row { display: grid; align-items: center; grid-template-columns: minmax(0, 1fr) 5.5rem; gap: .45rem; }
  .track { height: .55rem; border-radius: .2rem; background: #e4eeea; box-shadow: inset 1px 0 #9db3a9; }
  .track.missing { border: 1px dashed #8ba299; box-shadow: none; background: transparent; }
  .fill { display: block; height: 100%; border-radius: .15rem; }
  .auto { background: var(--hardware); }
  .software-control { background: var(--software); }
  .value, table, .axis { font-variant-numeric: tabular-nums; }
  .value { text-align: right; }
  .axis { display: flex; justify-content: space-between; margin: .1rem 5.95rem 0 3.65rem;
    font-size: .73rem; color: var(--subtle); }
  .evidence, .methods { margin-top: .85rem; }
  section.evidence, .methods { padding: .9rem clamp(.85rem, 2.5vw, 1.3rem); }
  .evidence p, .methods p { margin: .3rem 0 .7rem; max-width: 75ch; }
  summary { cursor: pointer; padding: .7rem clamp(.85rem, 2.5vw, 1.3rem); }
  .table-scroll { overflow-x: auto; border: 1px solid var(--line); border-radius: .35rem; }
  details .table-scroll { border-inline: 0; border-bottom: 0; }
  table { width: 100%; border-collapse: collapse; text-align: left; font-size: .82rem; }
  thead { background: #e4eeea; }
  tbody tr + tr { border-top: 1px solid #e1eae5; }
  th, td { padding: .55rem .7rem; vertical-align: top; }
  table td { white-space: nowrap; }
  td small { display: block; color: var(--subtle); }
  .digest { margin-top: .7rem; font-size: .82rem; }
  .methods { margin-top: 2rem; }
  .methods p:last-child { margin-bottom: 0; }
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; overflow: hidden;
    clip-path: inset(50%); border: 0; white-space: nowrap; }
  @media (forced-colors: active) {
    .fill { forced-color-adjust: none; background: CanvasText; border: 1px solid CanvasText; }
    .fill.software-control { background: Canvas; }
    .track { border: 1px solid CanvasText; }
    .choices input:checked + label { border: 2px solid Highlight; }
  }
  @media print {
    body { print-color-adjust: exact; }
    .codec[hidden] { display: block !important; }
    .picker, .fallback { display: none !important; }
    header { background: white; color: #172d30; }
    header p { color: #45605c; }
    .metric { break-inside: avoid; }
  }
"""


SCRIPT = """
  const picker = document.querySelector('.picker');
  const fallback = document.querySelector('.fallback');
  const radios = Array.from(picker.querySelectorAll('input'));
  const panels = Array.from(document.querySelectorAll('[data-codec]'));
  const linked = radios.find(radio => location.hash === '#codec-' + radio.value);
  if (linked) linked.checked = true;
  function selectCodec() {
    const selected = radios.find(radio => radio.checked);
    for (const panel of panels) panel.hidden = panel.dataset.codec !== selected.value;
  }
  picker.addEventListener('change', selectCodec);
  selectCodec();
  fallback.hidden = true;
  picker.hidden = false;
"""


def render(report: Report, source_name: str) -> str:
    scales = {metric.key: axis_limit(report, metric) for metric in METRICS}
    panels = "".join(render_codec(report, codec, scales) for codec in CODECS)
    links = "".join(
        f'<li><a href="#codec-{codec}">{name}</a></li>'
        for codec, (name, _) in CODECS.items()
    )
    choices = "".join(
        f'<input type="radio" class="sr-only" name="codec" id="select-{codec}" '
        f'value="{codec}" aria-controls="codec-{codec}"{" checked" if codec == "av1" else ""}>'
        f'<label for="select-{codec}">{name}</label>'
        for codec, (name, _) in CODECS.items()
    )
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>GPU playback comparison · Astra</title>
  <style>{STYLES}</style>
</head>
<body>
  <header><div class="wrap">
    <h1>GPU playback comparison</h1>
    <p>Astra played each local 4K60 clip twice per trial, once using the GPU and once using a software decoder.</p>
  </div></header>
  <main class="wrap">
    <nav class="fallback" aria-label="Jump to codec"><ul>{links}</ul></nav>
    <fieldset class="picker" hidden><legend>Codec</legend><div class="choices">{choices}</div></fieldset>
    {panels}
    <section class="methods" aria-labelledby="method-title">
      <h2 id="method-title">Measurement notes</h2>
      <p>Each trial pair played the same encoded file in two fresh profiles. Decoder order alternated.
        The controls left GPU composition available. Separately encoded codecs can differ in picture quality.</p>
      <p>CPU is the browser job’s share of the machine’s total logical-CPU capacity during the foreground interval.
        Memory values are medians of the available samples in each trial. The summary compares each mode’s median across
        pairs with two recorded readings. Deltas subtract the software median from the automatic median.
        CPU deltas use percentage points (pp). Parentheses give the relative change from software when its median is positive.
        Each metric uses a common zero-based scale across its trials and codecs.</p>
      <p>Private working set, dedicated GPU memory, and shared GPU memory have separate accounting scopes.
        Shared GPU memory can use system RAM. Some GPU counters were unavailable.
        Unavailable values stay missing. Trial rows include a separate median lower bound when one or more
        samples have only a lower-bound reading. Comparison charts use full readings.</p>
      <p>These roughly four-second windows cover visible playback of silent synthetic clips. Long sessions, live streams,
        HDR, DRM, audio synchronization, and power use fall outside the measurement.</p>
      <p class="digest">Source <code>{escape(source_name)}</code> · Recorded <time datetime="{report.utc.isoformat()}">{report.utc:%Y-%m-%d %H:%M %Z}</time><br>
        Executable SHA-256 <code>{report.exe_sha256}</code></p>
    </section>
  </main>
  <script>{SCRIPT}</script>
</body>
</html>
"""


def generate_report(source: Path, output: Path) -> None:
    require(
        source.resolve() != output.resolve(), "Input and output paths must be distinct"
    )
    document = render(load_report(source), source.name)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("\n".join(line.rstrip() for line in document.split("\n")), encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "input", type=Path, help="Paired codec_comparison.py results.json"
    )
    parser.add_argument(
        "--output", type=Path, required=True, help="Standalone HTML report path"
    )
    args = parser.parse_args()
    try:
        generate_report(args.input, args.output)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
