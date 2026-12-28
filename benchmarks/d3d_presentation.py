"""Observe GStreamer's native video sink without mapping decoded textures."""

import ctypes as c
from ctypes import wintypes as w
import os


_ENUM_WINDOW = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM) if os.name == "nt" else None
_WINDOW_CLASSES = {"d3d11": "GSTD3D11", "d3d12": "GstD3D12Hwnd"}


def presentation_passes(samples, final, expected_luid, expected_frames):
    """Require advancing renders in one visible native sink on the requested adapter."""
    if len(samples) < 2 or not final["client_size_px"]:
        return False
    observed = [*samples, final]
    if any(
        item["adapter_luid"] != expected_luid
        or item["client_size_px"] != final["client_size_px"]
        or item["dropped"] != 0
        or item["rendered"] is None
        for item in observed
    ):
        return False
    rendered = [item["rendered"] for item in observed]
    return (
        0 < rendered[0] < rendered[-2]
        and rendered[-1] == expected_frames
        and all(earlier <= later for earlier, later in zip(rendered, rendered[1:]))
    )


class NativeWindow:
    def __init__(self, memory_api, bind):
        user32 = c.WinDLL("user32", use_last_error=True)
        self.pid = os.getpid()
        self.class_name = _WINDOW_CLASSES[memory_api]
        self.enumerate = bind(user32, "EnumWindows", w.BOOL, _ENUM_WINDOW, w.LPARAM)
        self.window_pid = bind(user32, "GetWindowThreadProcessId", w.DWORD, w.HWND, c.POINTER(w.DWORD))
        self.class_of = bind(user32, "GetClassNameW", c.c_int, w.HWND, w.LPWSTR, c.c_int)
        self.visible = bind(user32, "IsWindowVisible", w.BOOL, w.HWND)
        self.minimized = bind(user32, "IsIconic", w.BOOL, w.HWND)
        self.client_rect = bind(user32, "GetClientRect", w.BOOL, w.HWND, c.POINTER(w.RECT))

    def client_size(self):
        sizes = []

        @_ENUM_WINDOW
        def visit(hwnd, _):
            owner = w.DWORD()
            self.window_pid(hwnd, c.byref(owner))
            if owner.value == self.pid and self.visible(hwnd) and not self.minimized(hwnd):
                name = c.create_unicode_buffer(32)
                if self.class_of(hwnd, name, len(name)) and name.value == self.class_name:
                    rect = w.RECT()
                    if self.client_rect(hwnd, c.byref(rect)) and rect.right > 0 and rect.bottom > 0:
                        sizes.append([rect.right, rect.bottom])
            return True

        return sizes[0] if self.enumerate(visit, 0) and len(sizes) == 1 else None


class Presentation:
    def __init__(self, bin_dir, gst, sink, pad, memory_api, bind):
        self.sink = sink
        self.pad = pad
        self.context_type = f"gst.{memory_api}.device.handle".encode()
        self.window = NativeWindow(memory_api, bind)
        ptr = c.c_void_p
        string = c.c_char_p
        base = c.CDLL(str(bin_dir / "gstbase-1.0-0.dll"))
        self.stats = bind(base, "gst_base_sink_get_stats", ptr, ptr)
        self.get_u64 = bind(gst, "gst_structure_get_uint64", c.c_int, ptr, string, c.POINTER(c.c_uint64))
        self.get_i64 = bind(gst, "gst_structure_get_int64", c.c_int, ptr, string, c.POINTER(c.c_int64))
        self.free_stats = bind(gst, "gst_structure_free", None, ptr)
        self.new_context_query = bind(gst, "gst_query_new_context", ptr, string)
        self.query_pad = bind(gst, "gst_pad_query", c.c_int, ptr, ptr)
        self.parse_context = bind(gst, "gst_query_parse_context", None, ptr, c.POINTER(ptr))
        self.context_structure = bind(gst, "gst_context_get_structure", ptr, ptr)
        self.unref_query = bind(gst, "gst_mini_object_unref", None, ptr)

    def adapter_luid(self):
        query = self.new_context_query(self.context_type)
        if not query:
            return None
        try:
            # Call the sink's own pad query handler. Both D3D video sinks
            # answer this from the device they use, separately from the decoder.
            if self.query_pad(self.pad, query):
                context = c.c_void_p()
                self.parse_context(query, c.byref(context))
                structure = self.context_structure(context) if context else None
                luid = c.c_int64()
                if structure and self.get_i64(structure, b"adapter-luid", c.byref(luid)):
                    return luid.value
            return None
        finally:
            self.unref_query(query)

    def snapshot(self):
        counts = {"rendered": None, "dropped": None}
        stats = self.stats(self.sink)
        if stats:
            try:
                for name in counts:
                    value = c.c_uint64()
                    if self.get_u64(stats, name.encode(), c.byref(value)):
                        counts[name] = value.value
            finally:
                self.free_stats(stats)
        return {
            **counts,
            "adapter_luid": self.adapter_luid(),
            "client_size_px": self.window.client_size(),
        }
