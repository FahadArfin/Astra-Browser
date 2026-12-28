"""Play one synthetic video to a clocked fakesink and verify every native buffer."""

import argparse
import ctypes as c
import hashlib
import json
import os
from pathlib import Path
import statistics
import sys
import time

from counters import WindowsMetrics


POINTER = c.c_void_p
OUT_POINTER = c.POINTER(POINTER)
STRING = c.c_char_p
HANDOFF = c.CFUNCTYPE(None, POINTER, POINTER, POINTER, POINTER)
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
        gst = c.CDLL(str(root / "bin" / "gstreamer-1.0-0.dll"))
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

    def run(self, factory, fixture, expected, memory_api, measurements, milestones):
        parser = "h264parse" if "h264" in factory else "av1parse"
        memory_feature = f"memory:{memory_api.upper()}Memory"
        spec = (
            f'filesrc location="{fixture.as_posix()}" ! qtdemux ! {parser} ! {factory} name=decoder '
            f'! video/x-raw({memory_feature}),format=NV12 '
            '! fakesink name=output sync=true signal-handoffs=true enable-last-sample=false'
        )
        error = POINTER()
        pipeline = self.make_pipeline(spec.encode(), c.byref(error))
        if error or not pipeline:
            if pipeline:
                self.unref(pipeline)
            raise RuntimeError(f"Could not construct the pipeline ({self.error_detail(error)})")

        frames = {"total": 0, "native": 0, "first": None, "last": None, "caps": None}

        @HANDOFF
        def count_frame(_sink, buffer, pad, _user_data):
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

        sink = self.get_element(pipeline, b"output")
        decoder = self.get_element(pipeline, b"decoder")
        bus = self.get_bus(pipeline)
        adapter_luid = c.c_int64()
        samples = []
        eos = False
        try:
            milestones["after_pipeline_construction"] = measurements.sample()
            d3d = c.CDLL(str(self.bin_dir / f"gst{memory_api}-1.0-0.dll"))
            is_native = bind(d3d, f"gst_is_{memory_api}_memory", c.c_int, POINTER)
            resource_handle = bind(d3d, f"gst_{memory_api}_memory_get_resource_handle", POINTER, POINTER)
            if not self.connect(sink, b"handoff", count_frame, None, None, 0):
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
                samples.append({
                    "elapsed_s": time.perf_counter() - start,
                    "frames_at_sample": frames["total"], **measurements.sample(),
                })
                sample_at += 1.0
            elapsed = time.perf_counter() - start
            self.get_property(decoder, b"adapter-luid", c.byref(adapter_luid), POINTER())
        finally:
            self.set_state(pipeline, NULL_STATE)
            for ref in (bus, decoder, sink, pipeline):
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
        )
        with fixture.open("rb") as clip:
            fixture_sha256 = hashlib.file_digest(clip, "sha256").hexdigest()
        return {
            "pass": passed, "gstreamer": self.version, "factory": factory, "adapter_luid": adapter_luid.value,
            "fixture_sha256": fixture_sha256, "pipeline": spec.replace(fixture.as_posix(), "<fixture>"),
            "eos": eos, "buffers": frames["total"], "expected_buffers": expected,
            "native_output_buffers": frames["native"], "caps": frames["caps"],
            "output_memory": memory_feature,
            "playing_to_eos_s": elapsed,
            "first_to_last_handoff_s": frames["last"] - frames["first"] if frames["first"] is not None else None,
            "milestones": milestones, "samples": samples, "playback_medians": medians,
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gst", required=True, type=Path)
    parser.add_argument("--decoder", required=True, choices=("d3d11h264dec", "d3d12h264dec", "d3d11av1dec", "d3d12av1dec"))
    parser.add_argument("--fixture", required=True, type=Path)
    parser.add_argument("--expected-buffers", type=int, default=300)
    parser.add_argument("--native-d3d12", action="store_true", help="Require native NV12 D3D12 resources")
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
    try:
        fixture = args.fixture.resolve()
        root = args.gst.resolve()
        with WindowsMetrics() as metrics:
            measurements = Measurements(metrics)
            milestones = {"before_gstreamer": measurements.sample()}
            decoder = Decoder(root)
            milestones["after_gst_init"] = measurements.sample()
            memory_api = "d3d12" if args.native_d3d12 else "d3d11"
            result = decoder.run(args.decoder, fixture, args.expected_buffers, memory_api, measurements, milestones)
    except RuntimeError as error:
        result = {"pass": False, "factory": args.decoder, "error": str(error)}
    with args.output.open("x", encoding="utf-8") as destination:
        json.dump(result, destination, indent=2)
        destination.write("\n")
    print(json.dumps({key: value for key, value in result.items() if key not in {"samples", "milestones"}}))
    raise SystemExit(0 if result["pass"] else 1)


if __name__ == "__main__":
    main()
