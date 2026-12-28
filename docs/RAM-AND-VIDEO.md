# Where the memory goes

Astra uses a native Rust window and WebView2 Evergreen for web content. An empty start page can avoid launching a renderer. Opening a site starts a [browser process group](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model) with a browser broker, renderer processes, GPU services and utility processes. Site isolation can put frames from one page in different processes. One tab does not imply one renderer.

## Playing a video

A site chooses encoded segments, often with JavaScript and Media Source Extensions. It may retain network data, audio, buffered media, comments, recommendations, scripts, a live chat and layout data. These allocations can stay in system memory while the GPU decodes, scales, converts colors and presents frames. Uploading ordinary JavaScript objects to video memory would leave the CPU without the page state it needs.

One tightly packed 1920 × 1080 NV12 frame is about 2.97 MiB before alignment. A decoder typically holds several reference and output surfaces. That calculation gives the size of one picture, not the memory used by a player. Direct binding can avoid an extra copy of the decoded surface. A later composition step can still copy it. See [Chromium's Windows texture selection](https://chromium.googlesource.com/chromium/src.git/+/refs/heads/main/media/gpu/windows/d3d11_texture_selector.cc).

WebView2 and its driver select the working decoder and rendering path. D3D11 video decode can work alongside another graphics API. Changing the graphics backend to Vulkan offers no guarantee of a different decoder or fewer CPU allocations. Astra follows [Microsoft's guidance on WebView2 flags](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags) and ships without forced GPU or codec switches. The D3D12 support report describes what the driver advertises. The WebView2 player report describes the observed stream.

AV1 hardware decoding matters when the site actually sends AV1. A hardware encoder is useful when publishing or recording video. Transcoding a stream locally would first require decoding it. The site can send H.264 or VP9 based on its catalog, account, player and network.

## Controls for a streaming session

1. Turn on **Tools → Lean streaming** before launching several URLs. Only the selected startup page loads immediately. Reload any existing player pages to apply the artwork policy. You may see blank recommendation cards.
2. Keep a live player in the foreground. Close chat or secondary feeds you no longer need. Keep pages with unsaved work open. Background pages with active media or live chat can remain resident by design.
3. Check **Ctrl+Shift+U** for the active stream. Verify progress, dropped frames, codec and decoder. Open **Ctrl+Shift+G** to compare memory, capability estimates and skipped requests. A skipped request count cannot quantify RAM savings.
4. Use **Shift+Escape** to inspect the process group. Private working set is resident private RAM. Private commit is a separate measure of committed private memory. Dedicated GPU memory and shared GPU memory are distinct counters. Avoid adding these four numbers together.

The most reliable way to save memory is to avoid creating an unused page, then release inactive pages when safe. The [WebView2 performance guide](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/performance) describes lazy creation and suspension. A [low memory target](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2_19?view=webview2-1.0.4370.26) is a best-effort hint. It can cause paging and slower reactivation. Astra limits its own caches and diagnostic snapshots. WebView2 retains control over the player's compressed media buffer. Astra leaves active playback quality, site isolation and sandboxing intact.

## Reproducing a short comparison

Run tests/site_efficiency.py against a public player URL with --play --inspect-gpu --seconds 3 and a fresh output directory. Repeat with --lean. Add --extra-tabs 7 to each command for a separate startup comparison with seven local feed tabs. Use identical executable hashes, check how many pages loaded, and verify that both players progressed at the same resolution and codec. Ads and adaptive renditions can invalidate a comparison. Short samples show individual sessions and cannot establish steady-state consumption or a long-term leak.
