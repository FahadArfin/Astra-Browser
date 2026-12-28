"""Play matched 10-bit SDR and PQ AV1 fixtures in the Windows Astra release.

    python -B tests/hdr_playback.py --exe target/release/astra.exe

Pass --output-probe with the built hdr_display_sample.exe to measure live
desktop composition on the selected Windows output. The probe retains only
five median RGB triplets from each synthetic clip. The SDR check adds a
BT.709-tagged control that retains the encoded PQ picture samples.
Use --expect-output hdr
to require measured HDR headroom. Add --expect-display high to require that
the WebView2 CSS video-dynamic-range capability independently reports high.
Use --output-name to select a specific DXGI display from the probe's --list.
"""

import argparse
import math
import re
from datetime import datetime, timezone
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile

import decoder
import playback


WIDTH, HEIGHT, FPS = 1280, 720, 30
PQ_PATCH_NITS = (100, 600)
PQ_AS_SDR = "pq_as_sdr"
COLORS = {
    "sdr": ("bt709", "bt709", "bt709"),
    "pq": ("bt2020", "smpte2084", "bt2020nc"),
}
TRACK_COLORS = {
    "sdr": {"primaries": "BT709", "transfer": "BT709", "matrix": "BT709", "range": "LIMITED"},
    "pq": {"primaries": "BT2020", "transfer": "SMPTEST2084", "matrix": "BT2020_NCL",
           "range": "LIMITED"},
}
FRAME_COLORS = {
    "sdr": {"primaries": "bt709", "transfer": "bt709", "matrix": "bt709", "full_range": False},
    "pq": {"primaries": "bt2020", "transfer": "pq", "matrix": "bt2020-ncl", "full_range": False},
}
TEN_BIT_FRAME_FORMATS = ("I420P10", "I422P10", "I444P10")
PLAYBACK_OUTPUT_PAGE = playback.PAGE.replace(
    b"video {width:100vw;height:100vh}",
    b"video {display:block;width:100vw;height:75vh;object-fit:fill}"
    b"aside {height:25vh;background:linear-gradient(to right,#000 50%,#fff 50%)}",
).replace(b"</video>", b"</video><aside></aside>")


def pq_code(nits):
    m1, m2 = 2610 / 16384, 2523 / 32
    c1, c2, c3 = 3424 / 4096, 2413 / 128, 2392 / 128
    luminance = (nits / 10_000) ** m1
    return round(64 + 876 * ((c1 + c2 * luminance) / (1 + c3 * luminance)) ** m2)


def fixture_patches(signal):
    # Use limited-range neutral 10-bit samples and retain the moving pattern
    # in the bottom eighth so this still exercises ongoing media rendering.
    middle, high = (pq_code(nits) for nits in PQ_PATCH_NITS) if signal == "pq" else (500, 940)
    return (
        "format=yuv420p10le,geq="
        f"lum='if(lt(Y,H*7/8),if(lt(X,W/3),64,if(lt(X,W*2/3),{middle},{high})),lum(X,Y))':"
        "cb='if(lt(Y,H*7/8),512,cb(X,Y))':cr='if(lt(Y,H*7/8),512,cr(X,Y))'"
    )


def generate(ffmpeg, ffprobe, clip, signal, *, display_fixture=False, pq_patch_source=None):
    primaries, transfer, matrix = COLORS[signal]
    cp, trc, coeff = {"sdr": (1, 1, 1), "pq": (9, 16, 9)}[signal]
    metadata = f"av1_metadata=color_primaries={cp}:transfer_characteristics={trc}:matrix_coefficients={coeff}:color_range=tv"
    quiet = ["-hide_banner", "-loglevel", "error", "-nostdin"]
    if pq_patch_source is None:
        source = f"testsrc2=size={WIDTH}x{HEIGHT}:rate={FPS}:duration=9"
        patches = ["-vf", fixture_patches(signal)] if display_fixture else []
        input_args = [
            "-f", "lavfi", "-i", source, "-an", *patches, "-pix_fmt", "yuv420p10le",
            "-c:v", "libaom-av1", "-usage", "realtime", "-cpu-used", "8", "-threads", "4",
            "-row-mt", "1", "-g", str(FPS), "-crf", "36", "-b:v", "0", "-bsf:v", metadata,
        ]
    else:
        # Rewrite only the AV1 sequence color tags. IVF carries the compressed
        # pictures and timing without the old MP4 container color description.
        ivf = clip.with_suffix(".ivf")
        retag = ["-i", str(pq_patch_source), "-map", "0:v:0", "-c:v", "copy", "-bsf:v", metadata]
        subprocess.run([ffmpeg, *quiet, *retag, "-f", "ivf", ivf], check=True, timeout=15)
        input_args = ["-i", str(ivf), "-map", "0:v:0", "-c:v", "copy"]
    # Realtime libaom can omit sequence color tags even with an MP4 colr atom.
    # Verify the AV1 and any reported container color after packaging.
    args = [
        *quiet, *input_args,
        "-color_primaries", primaries, "-color_trc", transfer, "-colorspace", matrix,
        "-color_range", "tv", "-movflags", "+faststart+write_colr",
    ]
    subprocess.run([ffmpeg, *args, clip], check=True, timeout=90)
    expected = {
        "codec_name": "av1", "codec_type": "video", "codec_tag_string": "av01",
        "profile": "Main", "width": WIDTH, "height": HEIGHT, "pix_fmt": "yuv420p10le",
        "avg_frame_rate": f"{FPS}/1", "color_primaries": primaries, "color_transfer": transfer,
        "color_space": matrix, "color_range": "tv",
    }
    entries = ",".join(expected)
    streams = json.loads(subprocess.check_output([
        ffprobe, "-v", "error", "-show_entries", f"stream={entries}", "-of", "json", clip,
    ], timeout=10)).get("streams", [])
    # FFprobe builds can omit primaries and transfer in -show_streams.
    # Inspect the encoded AV1 sequence header itself, including every repeated
    # description in the first packet, and reject conflicting container tags.
    trace = subprocess.run([
        ffmpeg, "-hide_banner", "-nostdin", "-i", clip, "-map", "0:v:0", "-frames:v", "1",
        "-c:v", "copy", "-bsf:v", "trace_headers", "-f", "null", "-",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=8, check=True)
    header = {}
    for tag, number in (("color_description_present_flag", 1), ("color_primaries", cp),
                        ("transfer_characteristics", trc), ("matrix_coefficients", coeff),
                        ("color_range", 0)):
        values = re.findall(rf"\b{tag}\s+[01]+\s*=\s*(\d+)", trace.stderr.decode("utf8", "replace"))
        if set(values) != {str(number)}:
            raise decoder.DiagnosticError(f"Generated {signal} AV1 header failed {tag} verification")
        header[tag] = int(values[0])
    mismatch = {key: (wanted, streams[0].get(key)) for key, wanted in expected.items()
                if len(streams) == 1 and streams[0].get(key) != wanted
                and not (key in ("color_primaries", "color_transfer") and key not in streams[0])}
    if len(streams) != 1 or mismatch:
        raise decoder.DiagnosticError(
            f"Generated {signal} fixture did not match its AV1 format. Streams {len(streams)}, expected/actual {mismatch}"
        )
    return {"stream": streams[0], "sequence_header": header, "ffmpeg_args": args, "bytes": clip.stat().st_size,
            "sha256": playback.digest(clip)}


def stable_range(samples, field):
    observations = {sample[field] for sample in samples}
    if len(samples) != len(decoder.COLOR_PROBE_IDS):
        return "unavailable"
    return observations.pop() if len(observations) == 1 else "changed"


def output_targets(probe):
    reply = subprocess.run([probe, "--list"], capture_output=True, check=True, timeout=3)
    targets = json.loads(reply.stdout)
    return [target for target in targets if target["desktop_mode"] in ("hdr", "sdr")]


def place_fixture(job, output):
    root = decoder.wait_for(lambda: job.main_window("Astra"), 5)
    if not root or job.api.pid(root) != job.process.pid:
        raise decoder.DiagnosticError("Fixture window unavailable")
    left, top, right, bottom = output["desktop_rect"]
    width = min(1100, right - left - 48)
    height = min(720, bottom - top - 80)
    # Keep the owned fixture within one monitor and away from desktop chrome.
    if width < 400 or height < 300 or not job.api.resize(
        root, None, left + (right - left - width) // 2, top + (bottom - top - height) // 2,
        width, height, 0x0014,  # SWP_NOACTIVATE | SWP_NOZORDER
    ):
        raise decoder.DiagnosticError("Could not place the fixture on the selected output")


def sample_fixture(job, probe):
    root, renderer = playback.render_widget(job)
    reply = subprocess.run([probe, str(root), str(renderer), str(job.process.pid)],
                           capture_output=True, timeout=2)
    return json.loads(reply.stdout)


def sample_levels(sample, target):
    identity = ("output", "adapter_luid", "desktop_rect", "desktop_mode", "desktop_color_space",
                "rotation", "bits_per_color")
    if sample.get("status") != "sampled" or any(
        field not in target or sample.get(field) != target[field] for field in identity
    ):
        return None
    expected = "scRGB-fp16" if target["desktop_mode"] == "hdr" else "sRGB-bgra8"
    values = sample.get("samples", [])
    if sample.get("capture_format") != expected or len(values) != 5 or any(
        len(patch) != 3 or any(not math.isfinite(c) for c in patch) for patch in values
    ):
        return None
    # These are grayscale panels. Allow small rounding and display-pipeline
    # differences while rejecting colored/occluding content.
    if any(max(patch) - min(patch) > max(0.05, max(patch) * .18) for patch in values):
        return None
    black, middle, white, css_black, css_white = (sum(patch) / 3 for patch in values)
    if css_white <= .3 or max(black, css_black) >= css_white * .12 or not (
        black + css_white * .02 < middle < white - css_white * .02
    ):
        return None
    return {"video_black": black, "video_middle": middle, "video_white": white,
            "css_black": css_black, "css_white": css_white}


def assess_output(report, target):
    sdr, pq = (report["runs"][signal] for signal in COLORS)
    pairs = {signal: sample_levels(run.get("desktop_sample", {}), target)
             for signal, run in report["runs"].items()}
    report["output_levels"] = pairs
    report["composition_result"] = "inconclusive"
    if (not all(pairs[signal] for signal in COLORS)
            or not all(run["decoded_color_playback_passed"] for run in (sdr, pq))):
        return False
    sdr_css, pq_css = (pairs[signal]["css_white"] for signal in COLORS)
    if not .9 <= pq_css / sdr_css <= 1.1:
        return False
    reference = max(pairs["sdr"]["video_white"], sdr_css, pq_css)
    highlight = pairs["pq"]["video_white"]
    report["pq_highlight_over_sdr_white"] = highlight / reference
    if target["desktop_mode"] == "hdr":
        headroom = highlight > reference * 1.25
        report["composition_result"] = "hdr_headroom_observed" if headroom else "hdr_headroom_unconfirmed"
        # The FP16 capture is linear. Check the fixture's 600-to-100-nit
        # contrast after removing the measured black offset. The tolerance
        # allows for quantization and moderate highlight compression.
        black = pairs["pq"]["video_black"]
        ratio = (highlight - black) / (pairs["pq"]["video_middle"] - black)
        expected_ratio = PQ_PATCH_NITS[1] / PQ_PATCH_NITS[0]
        matches = .75 * expected_ratio <= ratio <= 1.25 * expected_ratio
        report["pq_luminance_response"] = {
            "fixture_nits": PQ_PATCH_NITS, "highlight_to_middle": ratio, "matches_fixture": matches,
        }
        return headroom and matches
    if target["desktop_mode"] == "sdr" and highlight <= reference * 1.10:
        report["composition_result"] = "sdr_playback_observed"
        control = report["runs"].get(PQ_AS_SDR, {})
        levels = pairs.get(PQ_AS_SDR)
        if (not levels or not control.get("decoded_color_playback_passed")
                or not .9 <= levels["css_white"] / pq_css <= 1.1):
            report["sdr_metadata_control"] = {"status": "unavailable"}
            return False
        pq_white, control_white = (
            (pair["video_white"] - pair["video_black"]) / (pair["css_white"] - pair["css_black"])
            for pair in (pairs["pq"], levels)
        )
        delta = abs(pq_white - control_white)
        # Require a difference well above one 8-bit sample step.
        observed = delta >= .05
        report["sdr_metadata_control"] = {
            "status": "metadata_response_observed" if observed else "metadata_response_unconfirmed",
            "pq_highlight_relative_to_css_white": pq_white,
            "bt709_highlight_relative_to_css_white": control_white,
            "absolute_difference": delta,
        }
        return observed
    return False


def assess(result, signal, expected_display):
    checks = result.get("checks", {})
    observed_fps = result.get("foreground", {}).get("non_dropped_fps", 0)
    samples = result.get("color_samples", [])
    frames = [sample["frame"] for sample in samples if sample["frame"]["status"] == "observed"]
    timestamps = [frame["timestamp_us"] for frame in frames]
    progressing_frames = (len(frames) == len(decoder.COLOR_PROBE_IDS) and None not in timestamps
                          and timestamps[1] > timestamps[0])
    formats = {frame["format"] for frame in frames}
    result["observed_playback_frame_format"] = formats.pop() if progressing_frames and len(formats) == 1 else None
    result["display_capabilities"] = {field: stable_range(samples, field)
                                      for field in ("display_range", "video_dynamic_range")}
    video_range = result["display_capabilities"]["video_dynamic_range"]
    track = result.get("video_track", {})
    result["reported_track_color_matches_fixture"] = (
        track.get("color") == TRACK_COLORS[signal] if track.get("status") == "reported" else None
    )
    selections = result.get("decoder_format_selections", [])
    result["last_decoder_texture_selection"] = selections[-1] if selections else None

    playback_checks = {
        "foreground_video_progress": checks.get("frames", False) and .9 * FPS <= observed_fps <= 1.1 * FPS,
        "stable_d3d11_platform_decoder": checks.get("stable_d3d11_platform_decoder", False),
        "decode_or_codec_activity": checks.get("decode_or_codec_activity", False),
        "graceful_exit": result.get("graceful_exit", False),
    }
    color_matches = progressing_frames and all(frame["color"] == FRAME_COLORS[signal] for frame in frames)
    result["accelerated_playback_passed"] = "error" not in result and all(playback_checks.values())
    result["decoded_color_playback_passed"] = result["accelerated_playback_passed"] and color_matches
    result["hdr_checks"] = {
        **playback_checks,
        "frame_color_matches_fixture": color_matches,
        "ten_bit_playback_frame": result["observed_playback_frame_format"] in TEN_BIT_FRAME_FORMATS,
        "known_video_dynamic_range": video_range in ("standard", "high"),
    }
    if expected_display is not None:
        result["hdr_checks"]["expected_video_dynamic_range"] = video_range == expected_display
    result["passed"] = "error" not in result and all(result["hdr_checks"].values())

    # WindowsMetrics leaves private working set unavailable if even one job
    # process was missed. Keep the denominator visible in the raw samples.
    complete = [
        sample["private_ws_bytes"] for sample in result["samples"]
        if sample["private_ws_bytes"] is not None
        and sample["private_ws_processes_sampled"] == sample["process_count"]
    ]
    result["private_resident_ram"] = {
        "complete_samples": len(complete), "total_samples": len(result["samples"]),
        "median_bytes": median(complete) if complete else None,
    }


def verify(args, report):
    browser = decoder.Browser("Astra", args.exe, report["exe_sha256"])
    api = decoder.Windows()
    target = None
    if args.output_probe:
        targets = output_targets(args.output_probe)
        if args.output_name:
            targets = [output for output in targets if output["output"].casefold() == args.output_name.casefold()]
        if args.expect_output:
            targets = [output for output in targets if output["desktop_mode"] == args.expect_output]
        target = next((output for output in targets if output["desktop_mode"] == "hdr"),
                      targets[0] if targets else None)
        report["output_target"] = target
        if target is None:
            report["composition_result"] = "eligible_output_unavailable"
            raise decoder.DiagnosticError("No desktop output matches the requested capture mode")
    with tempfile.TemporaryDirectory(prefix="astra-hdr-fixtures-") as directory:
        clips = {}
        for signal in COLORS:
            clip = Path(directory) / f"{signal}.mp4"
            report["fixtures"][signal] = generate(
                args.ffmpeg, args.ffprobe, clip, signal, display_fixture=target is not None)
            clips[signal] = clip
        if target is not None and target["desktop_mode"] == "sdr":
            clip = Path(directory) / f"{PQ_AS_SDR}.mp4"
            report["fixtures"][PQ_AS_SDR] = generate(
                args.ffmpeg, args.ffprobe, clip, "sdr", pq_patch_source=clips["pq"])
            clips[PQ_AS_SDR] = clip
        for signal, clip in clips.items():
            result = report["runs"][signal] = {"height": HEIGHT, "samples": [], "passed": False}
            try:
                options = {} if target is None else {
                    "document": PLAYBACK_OUTPUT_PAGE,
                    "prepare_window": lambda job: place_fixture(job, target),
                    "sample_display": lambda job: sample_fixture(job, args.output_probe),
                }
                decoder.trial(api, browser, clip, result, report_track_color=True, **options)
            except decoder.DiagnosticError as error:
                result["error"] = str(error)
            except Exception as error:
                # Transport exceptions can carry the private fixture URL.
                result["error"] = type(error).__name__
            assess(result, "sdr" if signal == PQ_AS_SDR else signal, args.expect_display)

    sdr, pq = (report["runs"][signal] for signal in COLORS)
    sdr_range, pq_range = (run["display_capabilities"]["video_dynamic_range"] for run in (sdr, pq))
    report["stable_video_dynamic_range"] = sdr_range in ("standard", "high") and sdr_range == pq_range
    report["accelerated_playback_passed"] = all(run["accelerated_playback_passed"] for run in (sdr, pq))
    report["decoded_color_playback_passed"] = all(run["decoded_color_playback_passed"] for run in (sdr, pq))
    report["passed"] = sdr["passed"] and pq["passed"] and report["stable_video_dynamic_range"]
    if target is not None:
        output_passed = assess_output(report, target)
        # The measured output supplies its own evidence. CSS may not expose
        # a video capability and GPU frames may omit the WebCodecs format.
        report["passed"] = (output_passed
                            and (args.expect_display is None or report["stable_video_dynamic_range"]
                                 and sdr_range == args.expect_display))
    medians = [result["private_resident_ram"]["median_bytes"] for result in (sdr, pq)]
    if report["decoded_color_playback_passed"] and all(value is not None for value in medians):
        report["pq_minus_sdr_median_private_ws_bytes"] = medians[1] - medians[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/hdr-playback"))
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--ffprobe", type=Path)
    parser.add_argument("--expect-display", choices=("standard", "high"),
                        help="require the CSS video-dynamic-range capability to match")
    parser.add_argument("--output-probe", type=Path,
                        help="measure actual Windows desktop composition with hdr_display_sample.exe")
    parser.add_argument("--expect-output", choices=("sdr", "hdr"),
                        help="require an output already in this desktop color mode")
    parser.add_argument("--output-name", help="require the exact DXGI display name from the probe's --list")
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Provide an FFmpeg executable with libaom-av1")
    if args.ffprobe is None:
        sibling = args.ffmpeg.with_name("ffprobe.exe")
        args.ffprobe = sibling if sibling.is_file() else shutil.which("ffprobe")
    if not args.ffprobe or not Path(args.ffprobe).is_file():
        parser.error("Provide an ffprobe executable")
    if args.output_probe:
        args.output_probe = args.output_probe.resolve()
        if not args.output_probe.is_file():
            parser.error("Provide the built hdr_display_sample executable")
    elif args.expect_output or args.output_name:
        parser.error("--expect-output and --output-name require --output-probe")

    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": playback.digest(args.exe),
        "scope": "Source color, decoder, frame metadata, CSS and optional Windows composition samples",
        "physical_display_output": "unmeasured", "composition_result": "not_sampled",
        "expected_display_range": args.expect_display, "passed": False, "fixtures": {}, "runs": {},
    }
    if args.output_probe:
        report.update(output_probe_sha256=playback.digest(args.output_probe), expected_output=args.expect_output)
        if args.output_name:
            report["expected_output_name"] = args.output_name
    try:
        verify(args, report)
    except decoder.DiagnosticError as error:
        report["error"] = str(error)
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        report["error"] = type(error).__name__
    artifact = args.out / "results.json"
    artifact.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{'PASS' if report.get('decoded_color_playback_passed') else 'FAIL'} paired accelerated AV1 color playback.")
    outcome = report["composition_result"] if args.output_probe else "frame format and CSS video capability"
    if outcome == "hdr_headroom_observed" and not report["pq_luminance_response"]["matches_fixture"]:
        outcome = "HDR headroom observed, PQ luminance response unconfirmed"
    if outcome == "sdr_playback_observed":
        outcome = f"SDR playback observed, {report['sdr_metadata_control']['status'].replace('_', ' ')}"
    print(f"{'PASS' if report['passed'] else 'INCOMPLETE'} {outcome}. Evidence in {artifact}")
    return int(not report["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
