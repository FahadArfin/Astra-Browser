"""Exercise WebView2 capabilities in a fresh, visible Astra window on loopback.

    python tests/capabilities.py --exe target/release/astra.exe --out out/capabilities

Uses no camera, microphone, external signaling service, browser automation port
or global input. Codec queries, spellcheck and IME surface observations are
reported separately from the behavioral checks.
Use --three-only --three-build with a trusted local Three.js build directory
to exercise Three.js independently of the other capability checks.
"""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import queue
import re
import secrets
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

from smoke import Browser, Native, PW_RENDERFULLCONTENT, SmokeFailure, bind


COLORS = [(23, 191, 146), (95, 58, 204)]


def png():
    """Two solid swatches, visible only through the page's native img element."""
    def chunk(name, data):
        return (struct.pack(">I", len(data)) + name + data
                + struct.pack(">I", zlib.crc32(name + data)))

    row = b"\x00" + b"".join(bytes(rgb) * 16 for rgb in COLORS)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 32, 16, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(row * 16)) + chunk(b"IEND", b""))


PAGE = b"""<!doctype html><html lang=en><meta charset=utf-8>
<title>Astra capability checks</title><link rel=icon href="data:,">
<style>
body{font:16px "Segoe UI",sans-serif;color:#eff5ff;background:#111b2d;
     max-width:960px;margin:5vh auto;padding:0 5vw}
h1{font-size:clamp(22px,3vw,36px);letter-spacing:-.03em;margin:0 0 1vh}
#state{color:#a9c0d9;margin:0 0 4vh}
section{display:grid;grid-template-columns:repeat(3,1fr);gap:18px}
img,canvas{display:block;width:100%;height:24vh;image-rendering:pixelated;border-radius:8px;margin:10px 0}
#marker{width:20px;height:4px;background:#f9b455;margin:2vh 0}
#results{display:grid;grid-template-columns:repeat(3,1fr);gap:10px}
.probe{position:absolute;left:-1000px;width:120px;display:grid;--gap:8px;
       grid-template-columns:40px 1fr;gap:var(--gap)}
.probe:has(>b){height:21px}
</style>
<h1>Browser capability checks</h1><p id=state>Running local checks...</p>
<section><div>WebGL 1<canvas id=webgl width=4 height=4></canvas></div>
<div>PNG image<img id=picture src="image.png" alt="Two color samples"></div>
<div>WebGL 2<canvas id=webgl2 width=4 height=4></canvas></div></section>
<div id=marker></div><div id=results></div>
<div class=probe><i></i><b></b></div><textarea hidden spellcheck=true></textarea>
<script src="probe.js"></script></html>"""


SCRIPT = r"""
'use strict';
const $ = id => document.getElementById(id);
const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
const event = (target, name) => new Promise(resolve => target.addEventListener(name, resolve, {once:true}));
const results = {};

async function check(name, run) {
    const data = results[name] = {stage: 'start'};
    let timer;
    try {
        const timeout = new Promise((_, reject) => {
            timer = setTimeout(() => reject(new DOMException('Timeout', 'TimeoutError')), 16000);
        });
        await Promise.race([run(data), timeout]);
        data.stage = 'done';
    } catch (error) {
        data.error = error.name;
    } finally {
        clearTimeout(timer);
    }
}

function draw(id, data) {
    const modern = id === 'webgl2';
    const gl = $(id).getContext(id, {antialias:false, preserveDrawingBuffer:true});
    if (!gl) throw new Error();
    data.version = gl.getParameter(gl.VERSION);
    const debug = gl.getExtension('WEBGL_debug_renderer_info');
    data.renderer = debug ? gl.getParameter(debug.UNMASKED_RENDERER_WEBGL) : null;
    const program = gl.createProgram();
    function compile(type, source) {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, (modern ? '#version 300 es\n' : '') + source);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error();
        gl.attachShader(program, shader);
        gl.deleteShader(shader);
    }
    data.stage = 'compile';
    compile(gl.VERTEX_SHADER, (modern ? 'in' : 'attribute') +
            ' vec2 p; void main(){gl_Position=vec4(p,0.0,1.0);}');
    compile(gl.FRAGMENT_SHADER, 'precision mediump float;' +
            (modern ? 'out vec4 color;void main(){color=' : 'void main(){gl_FragColor=') +
            (modern ? 'gl_FragCoord.y' : 'gl_FragCoord.x') +
            '<2.0 ? vec4(1.,0.,0.,1.) : vec4(0.,1.,1.,1.);}');
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error();
    gl.useProgram(program);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 3,-1, -1,3]), gl.STATIC_DRAW);
    const p = gl.getAttribLocation(program, 'p');
    gl.enableVertexAttribArray(p);
    gl.vertexAttribPointer(p, 2, gl.FLOAT, false, 0, 0);
    data.stage = 'draw';
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    const pixels = new Uint8Array(4 * 4 * 4);
    gl.readPixels(0, 0, 4, 4, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    data.rgba = [...pixels];
    data.glError = gl.getError();
    gl.deleteBuffer(buffer);
    gl.deleteProgram(program);
}

async function gpu(d) {
    d.stage = 'adapter';
    const adapter = await navigator.gpu?.requestAdapter({powerPreference:'high-performance'});
    if (!adapter) throw new Error();
    d.stage = 'device';
    const device = await adapter.requestDevice();
    try {
        const info = device.adapterInfo || adapter.info || await adapter.requestAdapterInfo?.() || {};
        d.adapter = {vendor:info.vendor, architecture:info.architecture,
                     description:info.description, device:info.device,
                     fallback:info.isFallbackAdapter ?? adapter.isFallbackAdapter ?? null};
        d.stage = 'compute';
        device.pushErrorScope('validation');
        const module = device.createShaderModule({code:
            '@group(0) @binding(0) var<storage,read_write> a:array<u32,4>;' +
            '@compute @workgroup_size(4) fn main(@builtin(global_invocation_id) i:vec3<u32>) {' +
            'a[i.x] = a[i.x] * 3u + 2u; }'});
        const pipeline = await device.createComputePipelineAsync({
            layout:'auto', compute:{module, entryPoint:'main'}});
        const usage = GPUBufferUsage;
        const storage = device.createBuffer({size:16, usage:usage.STORAGE|usage.COPY_SRC|usage.COPY_DST});
        const staging = device.createBuffer({size:16, usage:usage.MAP_READ|usage.COPY_DST});
        device.queue.writeBuffer(storage, 0, new Uint32Array([1,3,7,11]));
        const group = device.createBindGroup({layout:pipeline.getBindGroupLayout(0),
            entries:[{binding:0,resource:{buffer:storage}}]});
        const commands = device.createCommandEncoder();
        const pass = commands.beginComputePass();
        pass.setPipeline(pipeline);
        pass.setBindGroup(0, group);
        pass.dispatchWorkgroups(1);
        pass.end();
        commands.copyBufferToBuffer(storage, 0, staging, 0, 16);
        device.queue.submit([commands.finish()]);
        d.stage = 'readback';
        await staging.mapAsync(GPUMapMode.READ);
        d.readback = [...new Uint32Array(staging.getMappedRange())];
        staging.unmap();
        d.validationError = Boolean(await device.popErrorScope());
    } finally {
        device.destroy();
    }
}

async function wasm(d) {
    const code = new Uint8Array([0,97,115,109,1,0,0,0, 1,7,1,96,2,127,127,1,127,
        3,2,1,0, 7,7,1,3,97,100,100,0,0, 10,9,1,7,0,32,0,32,1,106,11]);
    const {instance} = await WebAssembly.instantiate(code);
    d.add = [instance.exports.add(19, 23), instance.exports.add(-10, 3)];
}

async function rtc(d) {
    d.available = typeof RTCPeerConnection === 'function';
    const a = new RTCPeerConnection({iceServers:[]});
    const b = new RTCPeerConnection({iceServers:[]});
    const close = () => { a.close(); b.close(); };
    const timer = setTimeout(close, 15000);
    try {
        d.iceServers = a.getConfiguration().iceServers.length + b.getConfiguration().iceServers.length;
        const channel = a.createDataChannel('local');
        const reply = event(channel, 'message');
        channel.onopen = () => channel.send('astra-local');
        b.ondatachannel = ({channel}) => {
            channel.onmessage = e => channel.send(e.data + '-echo');
        };
        // Only local peer descriptions are exchanged, entirely in memory.
        // No SDP, ICE addresses or local network identifiers enter the report.
        async function signal(sender, receiver, description) {
            const gathered = new Promise(resolve => {
                sender.onicecandidate = e => { if (e.candidate === null) resolve(); };
            });
            await sender.setLocalDescription(description);
            if (sender.iceGatheringState !== 'complete') await gathered;
            await receiver.setRemoteDescription(sender.localDescription);
        }
        d.stage = 'offer';
        await signal(a, b, await a.createOffer());
        d.stage = 'answer';
        await signal(b, a, await b.createAnswer());
        d.stage = 'echo';
        d.echo = (await reply).data;
        d.states = [a.connectionState, b.connectionState];
        d.mediaTracks = a.getSenders().length + b.getSenders().length;
    } finally {
        clearTimeout(timer);
        close();
    }
}

async function media(d) {
    const video = document.createElement('video');
    const types = {
        h264:'video/mp4; codecs="avc1.640028"', av1:'video/mp4; codecs="av01.0.08M.08"',
        vp9:'video/webm; codecs="vp09.00.41.08"', hevc:'video/mp4; codecs="hvc1.1.6.L120.B0"',
        aac:'audio/mp4; codecs="mp4a.40.2"', opus:'audio/webm; codecs="opus"'
    };
    d.queries = {};
    for (const [codec, mime] of Object.entries(types)) {
        d.queries[codec] = {mime, canPlayType:video.canPlayType(mime),
                            mse:globalThis.MediaSource?.isTypeSupported(mime) ?? null};
    }
    d.stage = 'sourceopen';
    const source = new MediaSource();
    const url = URL.createObjectURL(source);
    try {
        const opened = event(source, 'sourceopen');
        video.src = url;
        video.load();
        await opened;
        d.readyState = source.readyState;
        d.stage = 'addSourceBuffer';
        const choice = Object.values(d.queries).find(q => q.mse && q.mime.startsWith('video/'));
        const buffer = source.addSourceBuffer(choice.mime);
        d.bufferType = choice.mime;
        d.sourceBuffers = source.sourceBuffers.length;
        source.removeSourceBuffer(buffer);
    } finally {
        video.removeAttribute('src');
        video.load();
        URL.revokeObjectURL(url);
    }
}

async function image(d) {
    const img = $('picture');
    await img.decode();
    d.size = [img.naturalWidth, img.naturalHeight];
    const ctx = document.createElement('canvas').getContext('2d');
    ctx.drawImage(img, 0, 0);
    d.rgba = [4,28].map(x => [...ctx.getImageData(x, 8, 1, 1).data]);
}

async function motion(d) {
    const marker = $('marker');
    const left = () => marker.getBoundingClientRect().left;
    const start = left();
    const animation = marker.animate([{transform:'translateX(0px)'},{transform:'translateX(96px)'}],
                                     {duration:720, fill:'forwards'});
    const samples = new Set();
    while (animation.playState !== 'finished') {
        await frame();
        samples.add(Math.round(left() - start));
    }
    await animation.finished;
    d.intermediatePositions = [...samples].filter(x => x > 0 && x < 96).length;
    d.finalOffset = Math.round(left() - start);
}

async function javascript(d) {
    const original = {nested:[2n, 7n]};
    const copy = structuredClone(original);
    copy.nested[1] *= 6n;
    d.value = Number(await Promise.any([Promise.reject(1), copy.nested?.at(-1)]));
    d.original = Number(original.nested[1]);
}

function css(d) {
    const item = document.querySelector('.probe b');
    const box = item.getBoundingClientRect();
    d.gridSize = [Math.round(box.width), Math.round(box.height)];
    d.colorMix = CSS.supports('color', 'color-mix(in srgb, red, blue)');
}

async function threeScene(d) {
    d.stage = 'module import';
    const three = await import('./three.module.js');
    d.revision = three.REVISION;
    const scene = new three.Scene();
    const camera = new three.OrthographicCamera(-1, 1, 1, -1, 0.1, 10);
    camera.position.z = 3;
    const canvas = $('three');
    const gl = canvas.getContext('webgl2', {
        antialias: false, alpha: false, failIfMajorPerformanceCaveat: true,
    });
    d.stage = 'WebGL 2 renderer';
    if (!gl) throw new Error('WebGL 2 context unavailable');
    d.contextVersion = gl.getParameter(gl.VERSION);
    const debug = gl.getExtension('WEBGL_debug_renderer_info');
    d.renderer = debug ? gl.getParameter(debug.UNMASKED_RENDERER_WEBGL) : null;
    const renderer = new three.WebGLRenderer({canvas, context: gl});
    renderer.setSize(96, 96, false);
    const geometry = new three.BoxGeometry(0.55, 0.55, 0.55);
    const material = new three.MeshBasicMaterial();
    const boxes = new three.InstancedMesh(geometry, material, 2);
    const transform = new three.Matrix4();
    boxes.setMatrixAt(0, transform.makeTranslation(-0.5, 0, 0));
    boxes.setMatrixAt(1, transform.makeTranslation(0.5, 0, 0));
    boxes.setColorAt(0, new three.Color(0xff0000));
    boxes.setColorAt(1, new three.Color(0x0000ff));
    scene.add(boxes);
    const target = new three.WebGLRenderTarget(32, 32);
    const ray = new three.Raycaster();
    const cursor = new three.Vector2();
    function render(surface) {
        renderer.setRenderTarget(surface);
        renderer.render(scene, camera);
        const size = surface ? 32 : 96;
        const pixels = [size / 4, 3 * size / 4].map(x => {
            const pixel = new Uint8Array(4);
            if (surface) renderer.readRenderTargetPixels(surface, x, size / 2, 1, 1, pixel);
            else gl.readPixels(x, size / 2, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
            return [...pixel];
        });
        return {pixels, draws: renderer.info.render.calls, error: gl.getError()};
    }
    function pick(event) {
        const rect = canvas.getBoundingClientRect();
        cursor.set(2 * (event.clientX - rect.left) / rect.width - 1,
                   1 - 2 * (event.clientY - rect.top) / rect.height);
        ray.setFromCamera(cursor, camera);
        const hit = ray.intersectObject(boxes, false)[0];
        d.picked = hit?.object === boxes ? hit.instanceId : null;
        if (d.picked === 0) {
            boxes.setColorAt(0, new three.Color(0x00ff00));
            boxes.instanceColor.needsUpdate = true;
        }
    }
    try {
        d.stage = 'initial draw';
        d.before = render(null);
        await frame();
        d.stage = 'pointer picking';
        canvas.addEventListener('click', pick, {once: true});
        const rect = canvas.getBoundingClientRect();
        canvas.dispatchEvent(new MouseEvent('click', {
            clientX: rect.left + rect.width / 4,
            clientY: rect.top + rect.height / 2,
        }));
        d.after = render(null);
        d.stage = 'offscreen render target';
        d.offscreen = render(target);
    } finally {
        canvas.removeEventListener('click', pick);
        renderer.setRenderTarget(null);
        target.dispose();
        boxes.dispose?.();
        geometry.dispose();
        material.dispose();
        renderer.dispose();
    }
}

async function main() {
    const text = document.querySelector('textarea');
    const features = {secureContext:isSecureContext, userAgent:navigator.userAgent,
        spellcheckProperty:text.spellcheck, compositionEvent:typeof CompositionEvent === 'function',
        inputEventIsComposing:'isComposing' in InputEvent.prototype};
    const checks = $('three')?.dataset.only === 'true' ? {} : {
        webgl:d => draw('webgl', d), webgl2:d => draw('webgl2', d),
        webgpu:gpu, webassembly:wasm, webrtc:rtc, mse:media, image,
        animation:motion, javascript, css
    };
    if ($('three')) checks.three = threeScene;
    await Promise.all(Object.entries(checks).map(([name, run]) => check(name, run)));
    for (const [name, outcome] of Object.entries(results)) {
        const line = document.createElement('div');
        line.textContent = name + '  ' + (outcome.error || 'complete');
        $('results').append(line);
    }
    $('state').textContent = 'Local checks finished. See results.json for measurements.';
    await frame();
    await frame();
    await fetch('report', {method:'POST', headers:{'Content-Type':'application/json'},
                          body:JSON.stringify({features,results})});
}
main();
"""


def local_three_modules(build):
    modules = {}
    limit = 8 * 1024 * 1024
    for name in ('three.module.js', 'three.core.js'):
        path = (build / name).resolve()
        if name == 'three.core.js' and not path.exists():
            continue  # Older distributions use a standalone module.
        if path.parent != build or not path.is_file():
            raise ValueError(f"Expected a local {name} file in the Three.js build directory")
        with path.open('rb') as stream:
            data = stream.read(limit + 1)
        if not data or len(data) > limit:
            raise ValueError(f"Expected {name} to contain between 1 byte and 8 MiB")
        modules[name] = data
    return modules


@contextmanager
def fixture(three_modules=None, three_only=False):
    prefix = "/" + secrets.token_hex(16) + "/"
    reports = queue.Queue(maxsize=1)
    files = {
        prefix: ("text/html; charset=utf-8", PAGE),
        prefix + "probe.js": ("text/javascript; charset=utf-8", SCRIPT.encode()),
        prefix + "image.png": ("image/png", png()),
    }
    if three_modules:
        three_canvas = (b'<p>Three.js scene</p><canvas id=three data-only="'
                        + (b'true' if three_only else b'false')
                        + b'" style="width:96px;height:96px"></canvas>')
        files[prefix] = (files[prefix][0], PAGE.replace(b'<div id=marker>', three_canvas + b'<div id=marker>'))
        for name, data in three_modules.items():
            files[prefix + name] = ("text/javascript; charset=utf-8", data)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path not in files or self.headers.get("Host") != host:
                return self.send_error(404)
            kind, data = files[self.path]
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("Permissions-Policy", "camera=(), microphone=(), display-capture=(), geolocation=()")
            self.send_header("Content-Security-Policy",
                             "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; "
                             "style-src 'unsafe-inline'; img-src 'self' data:; media-src blob:; "
                             "connect-src 'self'; frame-ancestors 'none'; base-uri 'none'")
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            if (self.path != prefix + "report" or self.headers.get("Host") != host
                    or self.headers.get("Origin") != origin
                    or self.headers.get_content_type() != "application/json"):
                return self.send_error(403)
            size = self.headers.get("Content-Length", "")
            if not size.isdigit() or len(size) > 5 or not 0 < int(size) <= 32768:
                return self.send_error(400)
            self.connection.settimeout(5)
            try:
                data = json.loads(self.rfile.read(int(size)))
                if not isinstance(data, dict) or any(
                    not isinstance(data.get(k), dict) for k in ("features", "results")
                ):
                    return self.send_error(400)
                reports.put_nowait(data)
            except (ValueError, OSError, queue.Full):
                return self.send_error(400)
            self.send_response(204)
            self.end_headers()

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        host = f"127.0.0.1:{server.server_port}"
        origin = "http://" + host
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield origin + prefix, reports
        finally:
            server.shutdown()
            thread.join()


def display_adapters():
    """Keep PCI vendor and model codes only, excluding device instance paths."""
    class DisplayDevice(ctypes.Structure):
        _fields_ = [
            ("size", wintypes.DWORD), ("name", wintypes.WCHAR * 32),
            ("description", wintypes.WCHAR * 128), ("flags", wintypes.DWORD),
            ("identifier", wintypes.WCHAR * 128), ("key", wintypes.WCHAR * 128),
        ]

    enum = bind(ctypes.WinDLL("user32"), "EnumDisplayDevicesW", wintypes.BOOL,
                wintypes.LPCWSTR, wintypes.DWORD, ctypes.POINTER(DisplayDevice), wintypes.DWORD)
    cards = []
    index = 0
    device = DisplayDevice(ctypes.sizeof(DisplayDevice))
    while enum(None, index, ctypes.byref(device), 0):
        index += 1
        pci = re.match(r"PCI\\VEN_([0-9A-F]{4})&DEV_([0-9A-F]{4})", device.identifier.upper())
        if pci and not device.flags & 8:  # Exclude mirroring drivers.
            card = {"name": device.description, "vendor": pci[1], "model": pci[2]}
            if card not in cards:
                cards.append(card)
    return cards


def hardware_evidence(info, cards):
    """Corroborate API reports without inferring a particular board from vendor alone."""
    vendors = {"amd": "1002", "nvidia": "10DE", "intel": "8086", "qualcomm": "5143"}
    vendor = vendors.get((info.get("vendor") or "").lower())
    device = (info.get("device") or "").lower().removeprefix("0x").upper()
    if re.fullmatch("[0-9A-F]{1,8}", device):
        device = f"{int(device, 16):04X}"
    candidates = [card for card in cards if card["vendor"] == vendor]
    exact = [card for card in candidates if card["model"] == device]
    software = bool(re.search(r"swiftshader|llvmpipe|software|warp|basic render driver",
                              " ".join(map(str, info.values())), re.I))
    return {
        "reported_non_fallback": info.get("fallback") is False,
        "software_marker": software,
        "pci_vendor_match": bool(candidates),
        "pci_model_match": bool(exact) if device else None,
        "physical_adapter_indicated": (info.get("fallback") is False and not software
                                       and bool(exact if device else candidates)),
    }


def assess(report):
    results = report["page"]["results"]

    def done(name):
        d = results.get(name, {})
        return d if d.get("stage") == "done" and not d.get("error") else {}

    checks = {"secure_loopback_context": report["page"]["features"].get("secureContext") is True}
    if "three_distribution" in report:
        scene = done("three")
        before, after, offscreen = (scene.get(key, {}) for key in ("before", "after", "offscreen"))
        blue = [0, 0, 255, 255]
        initial = [[255, 0, 0, 255], blue]
        selected = [[0, 255, 0, 255], blue]

        def draw_matches(draw, pixels):
            return draw.get("pixels") == pixels and draw.get("draws") == 1 and draw.get("error") == 0

        checks["three_instanced_draw"] = (
            bool(scene.get("revision")) and scene.get("contextVersion", "").startswith("WebGL 2.0")
            and draw_matches(before, initial)
        )
        checks["three_scene_picking"] = scene.get("picked") == 0 and draw_matches(after, selected)
        checks["three_render_target"] = draw_matches(offscreen, selected)
    if report.get("three_only"):
        return checks

    for name, axis in (("webgl", 0), ("webgl2", 1)):
        expected = []
        for y in range(4):
            for x in range(4):
                expected.extend([255, 0, 0, 255] if (x, y)[axis] < 2 else [0, 255, 255, 255])
        d = done(name)
        checks[name + "_shader_pixels"] = d.get("rgba") == expected and d.get("glError") == 0
    gpu = done("webgpu")
    report["gpu_evidence"] = hardware_evidence(gpu.get("adapter", {}), report["windows_adapters"])
    checks["webgpu_compute"] = (gpu.get("readback") == [5, 11, 23, 35]
                                 and gpu.get("validationError") is False)
    checks["webgpu_physical_adapter_indicated"] = report["gpu_evidence"]["physical_adapter_indicated"]
    checks["webassembly_add"] = done("webassembly").get("add") == [42, -7]
    rtc = done("webrtc")
    checks["webrtc_local_echo"] = (rtc.get("echo") == "astra-local-echo"
                                    and rtc.get("iceServers") == 0 and rtc.get("mediaTracks") == 0)
    media = done("mse")
    queries = media.get("queries", {})
    checks["mse_source_buffer"] = (media.get("readyState") == "open" and media.get("sourceBuffers") == 1
                                    and set(queries) == {"h264", "av1", "vp9", "hevc", "aac", "opus"}
                                    and any(q["mse"] is True and q["mime"] == media.get("bufferType")
                                            for q in queries.values()))
    js = done("javascript")
    checks["javascript"] = js.get("value") == 42 and js.get("original") == 7
    css = done("css")
    checks["css_grid_has_color_mix"] = css.get("gridSize") == [72, 21] and css.get("colorMix") is True
    image = done("image")
    checks["image_decode"] = (image.get("size") == [32, 16]
                              and image.get("rgba") == [[*rgb, 255] for rgb in COLORS])
    checks["image_window_pixels"] = report["capture"]["matched"]
    motion = done("animation")
    checks["animation_progress"] = (motion.get("intermediatePositions", 0) >= 2
                                    and motion.get("finalOffset") == 96)
    return checks


def capture_image(browser, frame, out):
    deadline = time.monotonic() + 5
    evidence = {"matched": False}
    while time.monotonic() < deadline:
        for flags in (PW_RENDERFULLCONTENT, 0):
            try:
                capture = browser.capture(frame, flags)
            except OSError:
                continue
            samples = list(capture.samples())
            counts = [sum(all(abs(a - b) <= 8 for a, b in zip(pixel, rgb)) for pixel in samples)
                      for rgb in COLORS]
            evidence = {"matched": min(counts) >= 5, "swatch_counts": counts,
                        "size": [capture.width, capture.height], "flags": flags}
            if evidence["matched"]:
                capture.save(out / "capabilities.png")
                return evidence
        time.sleep(.15)
    return evidence


def exercise(args, profile, report, three_modules=None):
    with fixture(three_modules, args.three_only) as (url, reports):
        browser = Browser(Native(), args.exe, profile, args.out, restore=False)
        try:
            deadline = time.monotonic() + args.timeout
            frame = None
            while time.monotonic() < deadline:
                browser.ensure_running()
                if not frame:
                    frames = browser.frames()
                    if len(frames) == 1 and browser.address(frames[0]):
                        frame = frames[0]
                        browser.navigate(frame, url)
                try:
                    report["page"] = reports.get(timeout=.1)
                    break
                except queue.Empty:
                    pass
            else:
                raise SmokeFailure("Timed out waiting for " + ("fixture results" if frame else "Astra"))
            browser.ensure_running()
            state = browser.state(frame)
            if not state or state[1] != url:
                raise SmokeFailure("Unexpected active page after the capability checks")
            if not args.three_only:
                report["capture"] = capture_image(browser, frame, args.out)
            report["checks"] = assess(report)
        finally:
            browser.cleanup()
            report["process_exit_code"] = browser.process.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/capabilities"))
    parser.add_argument("--timeout", type=float, default=50)
    parser.add_argument("--three-build", type=Path,
                        help="Trusted local Three.js build directory with three.module.js")
    parser.add_argument("--three-only", action="store_true",
                        help="Run only the Three.js scene check (requires --three-build)")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Provide an Astra executable on Windows and a finite positive timeout")
    if args.three_only and args.three_build is None:
        parser.error("--three-only requires --three-build")
    three_modules = None
    if args.three_build is not None:
        try:
            three_modules = local_three_modules(args.three_build.resolve())
        except (OSError, ValueError) as error:
            parser.error(str(error))
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "executable": str(args.exe),
        "sha256": digest, "checks": {}, "status": "failed",
        "scope": [
            "WebGPU reports and Windows PCI identity are indicators. Vendor-only matches cannot identify a specific GPU.",
            "Media Source buffer creation and codec queries do not establish playback, DRM or hardware decoding.",
            "WebRTC tests an in-page data channel with no ICE servers or media capture. Calls and remote connectivity are untested.",
            "The spellcheck property and composition APIs do not establish dictionary behavior or actual IME input.",
        ],
    }
    if three_modules:
        report["three_only"] = args.three_only
        if args.three_only:
            report["scope"].clear()
        report["three_distribution"] = {
            name: hashlib.sha256(data).hexdigest() for name, data in three_modules.items()
        }
        report["scope"].append(
            "Three.js checks WebGL 2 instancing, scene picking with a synthetic DOM click, "
            "and offscreen render target pixels."
        )
    started = time.monotonic()
    try:
        if not args.three_only:
            report["windows_adapters"] = display_adapters()
        with tempfile.TemporaryDirectory(prefix="astra-capabilities-", ignore_cleanup_errors=True) as directory:
            profile = Path(directory).resolve()
            exercise(args, profile, report, three_modules)
        report["profile_removed"] = not profile.exists()
        if report["checks"] and all(report["checks"].values()) and report["process_exit_code"] == 0:
            report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report["failure"] = str(error)
        print(report["failure"], file=sys.stderr)
    report["elapsed_seconds"] = round(time.monotonic() - started, 2)
    path = args.out / "results.json"
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    for name, passed in report["checks"].items():
        print("PASS" if passed else "FAIL", name)
    print(f"Results written to {path}")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
