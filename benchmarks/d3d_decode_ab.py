"""Verify native buffers from one synthetic video, with optional window presentation."""

import argparse
import ctypes as c
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import sys
import time

from counters import WindowsMetrics


POINTER = c.c_void_p
OUT_POINTER = c.POINTER(POINTER)
STRING = c.c_char_p
HANDOFF = c.CFUNCTYPE(None, POINTER, POINTER, POINTER, POINTER)
PAD_PROBE = c.CFUNCTYPE(c.c_int, POINTER, POINTER, POINTER)
PROBE_BUFFER, PROBE_OK = 1 << 4, 1
PLAYING, NULL_STATE = 4, 1
EOS, ERROR = 1, 2
METRICS = (
    "private_ws_bytes", "private_commit_bytes", "dedicated_vram_bytes",
    "shared_gpu_memory_bytes", "video_decode_percent", "video_codec_percent",
)
GRAPHICS_MODULES = (
    "gstd3d11.dll", "gstd3d11-1.0-0.dll", "d3d11.dll", "d3d11on12.dll",
    "gstd3d12.dll", "gstd3d12-1.0-0.dll", "d3d12.dll", "d3d12core.dll",
)


class MiniObject(c.Structure):
    _fields_ = [
        ("gtype", c.c_size_t), ("refcount", c.c_int), ("lockstate", c.c_int),
        ("flags", c.c_uint), ("copy", POINTER), ("dispose", POINTER),
        ("free", POINTER), ("priv_uint", c.c_uint), ("priv_pointer", POINTER),
    ]


class MessageHead(c.Structure):
    _fields_ = [("mini_object", MiniObject), ("type", c.c_int)]


class GError(c.Structure):
    _fields_ = [("domain", c.c_uint), ("code", c.c_int)]


def bind(dll, name, result, *parameters):
    function = getattr(dll, name)
    function.argtypes = parameters
    function.restype = result
    return function


def decoder_factory(name):
    if not re.fullmatch(r"d3d(?:11|12)(?:h264|av1)(?:device[0-9]+)?dec", name):
        raise argparse.ArgumentTypeError("use a D3D11 or D3D12 H.264 or AV1 decoder factory")
    return name


class Measurements:
    def __init__(self, metrics):
        self.metrics = metrics
        self.pid = os.getpid()
        self.module_handle = bind(c.WinDLL("kernel32"), "GetModuleHandleW", POINTER, c.c_wchar_p)

    def sample(self):
        return {
            **self.metrics.sample([self.pid]),
            "loaded_graphics_modules": [name for name in GRAPHICS_MODULES if self.module_handle(name)],
        }


class Decoder:
    def __init__(self, root):
        os.environ.update({
            "PATH": str(root / "bin") + os.pathsep + os.environ["PATH"],
            "GST_REGISTRY": str(root / ".registry.bin"),
            "GST_REGISTRY_UPDATE": "no",
            "GST_PLUGIN_PATH": "",
            "GST_PLUGIN_PATH_1_0": "",
            "GST_PLUGIN_SYSTEM_PATH": str(root / "lib" / "gstreamer-1.0"),
            "GST_PLUGIN_SYSTEM_PATH_1_0": str(root / "lib" / "gstreamer-1.0"),
            "GST_DEBUG": "0",
        })
        self.bin_dir = root / "bin"
        self.dll_directory = os.add_dll_directory(root / "bin")
        gst = self.gst = c.CDLL(str(root / "bin" / "gstreamer-1.0-0.dll"))
        gobject = c.CDLL(str(root / "bin" / "gobject-2.0-0.dll"))
        glib = c.CDLL(str(root / "bin" / "glib-2.0-0.dll"))
        bind(gst, "gst_init", None, POINTER, POINTER)(None, None)
        version = bind(gst, "gst_version_string", POINTER)()
        self.version = c.string_at(version).decode()
        bind(glib, "g_free", None, POINTER)(version)
        self.make_pipeline = bind(gst, "gst_parse_launch", POINTER, STRING, OUT_POINTER)
        self.get_element = bind(gst, "gst_bin_get_by_name", POINTER, POINTER, STRING)
        self.get_bus = bind(gst, "gst_element_get_bus", POINTER, POINTER)
        self.set_state = bind(gst, "gst_element_set_state", c.c_int, POINTER, c.c_int)
        self.get_message = bind(gst, "gst_bus_timed_pop_filtered", POINTER, POINTER, c.c_uint64, c.c_int)
        self.parse_error = bind(gst, "gst_message_parse_error", None, POINTER, OUT_POINTER, OUT_POINTER)
        self.buffer_memories = bind(gst, "gst_buffer_n_memory", c.c_uint, POINTER)
        self.peek_memory = bind(gst, "gst_buffer_peek_memory", POINTER, POINTER, c.c_uint)
        self.pad_caps = bind(gst, "gst_pad_get_current_caps", POINTER, POINTER)
        self.caps_string = bind(gst, "gst_caps_to_string", POINTER, POINTER)
        self.unref = bind(gst, "gst_object_unref", None, POINTER)
        self.unref_mini = bind(gst, "gst_mini_object_unref", None, POINTER)
        self.connect = bind(gobject, "g_signal_connect_data", c.c_ulong, POINTER, STRING,
                            HANDOFF, POINTER, POINTER, c.c_uint)
        self.get_property = bind(gobject, "g_object_get", None, POINTER, STRING)
        self.free = bind(glib, "g_free", None, POINTER)
        self.free_error = bind(glib, "g_error_free", None, POINTER)

    def error_detail(self, error):
        try:
            if not error:
                return "no GError code"
            detail = c.cast(error, c.POINTER(GError)).contents
            return f"GError domain {detail.domain}, code {detail.code}"
        finally:
            if error:
                self.free_error(error)

    def run(self, factory, fixture, expected, memory_api, measurements, milestones, required_luid=None):
        parser = "h264parse" if "h264" in factory else "av1parse"
        memory_feature = f"memory:{memory_api.upper()}Memory"
        presenting = required_luid is not None
        if presenting:
            from d3d_presentation import Presentation, presentation_passes

            sink_factory = f"{memory_api}videosink"
            sink_options = "sync=true max-lateness=20000000 enable-last-sample=false"
            if memory_api == "d3d12":
                sink_options += " error-on-closed=true"
        else:
            sink_factory = "fakesink"
            sink_options = "sync=true signal-handoffs=true enable-last-sample=false"
        spec = (
            f'filesrc location="{fixture.as_posix()}" ! qtdemux ! {parser} ! {factory} name=decoder '
            f'! video/x-raw({memory_feature}),format=NV12 '
            f'! {sink_factory} name=output {sink_options}'
        )
        error = POINTER()
        pipeline = self.make_pipeline(spec.encode(), c.byref(error))
        if error or not pipeline:
            if pipeline:
                self.unref(pipeline)
            raise RuntimeError(f"Could not construct the pipeline ({self.error_detail(error)})")

        frames = {"total": 0, "native": 0, "first": None, "last": None, "caps": None}

        def count_frame(buffer, pad):
            now = time.perf_counter()
            frames["total"] += 1
            frames["last"] = now
            if frames["first"] is None:
                frames["first"] = now
                caps = self.pad_caps(pad)
                if caps:
                    value = self.caps_string(caps)
                    if value:
                        frames["caps"] = c.string_at(value).decode()
                        self.free(value)
                    self.unref_mini(caps)
            memories = [self.peek_memory(buffer, index) for index in range(self.buffer_memories(buffer))]
            if memories and all(is_native(memory) and resource_handle(memory) for memory in memories):
                frames["native"] += 1

        @HANDOFF
        def handoff(_sink, buffer, pad, _user_data):
            count_frame(buffer, pad)

        @PAD_PROBE
        def sink_buffer(pad, info, _user_data):
            buffer = probe_buffer(info)
            if buffer:
                count_frame(buffer, pad)
            return PROBE_OK

        sink = self.get_element(pipeline, b"output")
        decoder = self.get_element(pipeline, b"decoder")
        bus = self.get_bus(pipeline)
        adapter_luid = c.c_int64()
        samples = []
        eos = False
        sink_pad = probe_id = None
        presentation = None
        presentation_report = {}
        presentation_ok = True
        try:
            if not (sink and decoder and bus):
                raise RuntimeError("Missing pipeline sink, decoder or bus")
            if presenting:
                self.get_property(decoder, b"adapter-luid", c.byref(adapter_luid), POINTER())
                if adapter_luid.value != required_luid:
                    raise RuntimeError(f"Decoder adapter LUID {adapter_luid.value} does not match {required_luid}")
            milestones["after_pipeline_construction"] = measurements.sample()
            d3d = c.CDLL(str(self.bin_dir / f"gst{memory_api}-1.0-0.dll"))
            is_native = bind(d3d, f"gst_is_{memory_api}_memory", c.c_int, POINTER)
            resource_handle = bind(d3d, f"gst_{memory_api}_memory_get_resource_handle", POINTER, POINTER)
            if presenting:
                get_pad = bind(self.gst, "gst_element_get_static_pad", POINTER, POINTER, STRING)
                add_probe = bind(self.gst, "gst_pad_add_probe", c.c_ulong, POINTER, c.c_int,
                                 PAD_PROBE, POINTER, POINTER)
                remove_probe = bind(self.gst, "gst_pad_remove_probe", None, POINTER, c.c_ulong)
                probe_buffer = bind(self.gst, "gst_pad_probe_info_get_buffer", POINTER, POINTER)
                sink_pad = get_pad(sink, b"sink")
                if not sink_pad:
                    raise RuntimeError("Missing native video sink pad")
                probe_id = add_probe(sink_pad, PROBE_BUFFER, sink_buffer, None, None)
                if not probe_id:
                    raise RuntimeError("Failed to connect the native sink buffer counter")
                presentation = Presentation(self.bin_dir, self.gst, sink, sink_pad, memory_api, bind)
            elif not self.connect(sink, b"handoff", handoff, None, None, 0):
                raise RuntimeError("Failed to connect the fakesink buffer counter")
            start = time.perf_counter()
            if self.set_state(pipeline, PLAYING) == 0:
                raise RuntimeError("GStreamer rejected the transition to PLAYING")
            sample_at = start + 1.0
            deadline = start + 9.0
            while time.perf_counter() < deadline:
                now = time.perf_counter()
                wait_ns = int(max(0, min(sample_at, deadline) - now) * 1_000_000_000)
                message = self.get_message(bus, wait_ns, EOS | ERROR)
                if message:
                    try:
                        if c.cast(message, c.POINTER(MessageHead)).contents.type == EOS:
                            eos = True
                            break
                        detail = POINTER()
                        debug = POINTER()
                        self.parse_error(message, c.byref(detail), c.byref(debug))
                        if debug:
                            self.free(debug)
                        raise RuntimeError(f"Pipeline posted an error ({self.error_detail(detail)})")
                    finally:
                        self.unref_mini(message)
                sample = {
                    "elapsed_s": time.perf_counter() - start,
                    "frames_at_sample": frames["total"], **measurements.sample(),
                }
                if presentation:
                    sample["presentation"] = presentation.snapshot()
                samples.append(sample)
                sample_at += 1.0
            elapsed = time.perf_counter() - start
            self.get_property(decoder, b"adapter-luid", c.byref(adapter_luid), POINTER())
            if presentation:
                final = presentation.snapshot()
                presentation_report = {
                    "factory": sink_factory, "required_adapter_luid": required_luid,
                    "final": final,
                }
                presentation_ok = adapter_luid.value == required_luid and presentation_passes(
                    [s["presentation"] for s in samples if s["frames_at_sample"] > 1],
                    final, required_luid, expected,
                )
        finally:
            self.set_state(pipeline, NULL_STATE)
            if probe_id:
                remove_probe(sink_pad, probe_id)
            for ref in (sink_pad, bus, decoder, sink, pipeline):
                if ref:
                    self.unref(ref)

        playback = [sample for sample in samples if sample["frames_at_sample"] > 0]
        medians = {}
        for metric in METRICS:
            values = [sample[metric] for sample in playback if sample[metric] is not None]
            medians[metric] = statistics.median(values) if values else None
        passed = (
            eos and frames["total"] == frames["native"] == expected
            and memory_feature in (frames["caps"] or "")
            and adapter_luid.value != 0 and medians["private_ws_bytes"] is not None
            and presentation_ok
        )
        with fixture.open("rb") as clip:
            fixture_sha256 = hashlib.file_digest(clip, "sha256").hexdigest()
        buffer_span = frames["last"] - frames["first"] if frames["first"] is not None else None
        span_key = "first_to_last_sink_buffer_s" if presenting else "first_to_last_handoff_s"
        return {
            "pass": passed, "gstreamer": self.version, "factory": factory, "adapter_luid": adapter_luid.value,
            "fixture_sha256": fixture_sha256, "pipeline": spec.replace(fixture.as_posix(), "<fixture>"),
            "eos": eos, "buffers": frames["total"], "expected_buffers": expected,
            "native_output_buffers": frames["native"], "caps": frames["caps"],
            "output_memory": memory_feature,
            "playing_to_eos_s": elapsed,
            span_key: buffer_span,
            "milestones": milestones, "samples": samples, "playback_medians": medians,
            **({"presentation": presentation_report} if presenting else {}),
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gst", required=True, type=Path)
    parser.add_argument("--decoder", required=True, type=decoder_factory,
                        help="GStreamer D3D11 or D3D12 H.264 or AV1 factory, including device suffixes")
    parser.add_argument("--fixture", required=True, type=Path)
    parser.add_argument("--expected-buffers", type=int, default=300)
    parser.add_argument("--native-d3d12", action="store_true", help="Require native NV12 D3D12 resources")
    parser.add_argument("--present", action="store_true", help="Show a native Direct3D video window")
    parser.add_argument("--adapter-luid", type=int, help="Require this signed decimal LUID for decoder and window")
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    if sys.platform != "win32" or c.sizeof(POINTER) != 8:
        parser.error("Use 64-bit Windows Python")
    if args.expected_buffers < 1 or not args.fixture.is_file():
        parser.error("Use an existing clip and a positive buffer count")
    if args.output.exists():
        parser.error("Use a fresh result file")
    if not (args.gst / ".registry.bin").is_file():
        parser.error("--gst must contain a prebuilt .registry.bin")
    if args.native_d3d12 and not args.decoder.startswith("d3d12"):
        parser.error("--native-d3d12 requires a D3D12 decoder")
    if args.present:
        if args.adapter_luid is None or args.adapter_luid == 0 or not -(2**63) <= args.adapter_luid < 2**63:
            parser.error("--present requires a nonzero signed 64-bit --adapter-luid")
    elif args.adapter_luid is not None:
        parser.error("--adapter-luid requires --present")
    try:
        fixture = args.fixture.resolve()
        root = args.gst.resolve()
        with WindowsMetrics() as metrics:
            measurements = Measurements(metrics)
            milestones = {"before_gstreamer": measurements.sample()}
            decoder = Decoder(root)
            milestones["after_gst_init"] = measurements.sample()
            native_d3d12 = args.native_d3d12 or (args.present and args.decoder.startswith("d3d12"))
            memory_api = "d3d12" if native_d3d12 else "d3d11"
            result = decoder.run(args.decoder, fixture, args.expected_buffers, memory_api,
                                 measurements, milestones, args.adapter_luid)
    except RuntimeError as error:
        result = {"pass": False, "factory": args.decoder, "error": str(error)}
    except OSError as error:
        code = error.winerror if getattr(error, "winerror", None) is not None else error.errno
        result = {"pass": False, "factory": args.decoder, "error": f"System call failed with code {code}"}
    with args.output.open("x", encoding="utf-8") as destination:
        json.dump(result, destination, indent=2)
        destination.write("\n")
    print(json.dumps({key: value for key, value in result.items() if key not in {"samples", "milestones"}}))
    raise SystemExit(0 if result["pass"] else 1)


if __name__ == "__main__":
    main()
