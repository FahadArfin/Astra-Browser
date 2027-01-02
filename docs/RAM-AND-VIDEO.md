# Where the memory goes

## Eight-tab comparison on a noninteractive station in 0.1.107

The optional [WebRust2 0.1.22 build](https://github.com/FahadArfin/WebRust2/actions/runs/53284066173) reuses shader programs on the same ANGLE context, parks unused framebuffer attachments after 500 ms without resizing the page, reduces texture atlas sizes and performs a second staggered script collection. The window target is bound before copying each view. These optimizations have not met the sub-1 GB target.

| Engine | Resident private RAM | Private commit | Dedicated GPU counters |
| --- | ---: | ---: | ---: |
| WebView2 | 1,252.1 | 1,722.5 | 550.4 |
| Shared Servo, balanced | 1,075.9 | 1,726.1 | 438.9 |
| Shared Servo, lean follow-up | 1,078.3 | 1,731.3 | 457.8 |

Values are median job totals in MiB on an RX 9070 XT. GPU sums may count shared resources twice. The paired run and lean follow-up used the same public X addresses, fresh signed-out profiles, eight switches beginning at 24 seconds and three samples at 35–37 seconds. All eight Servo tabs reported load completion and met a minimum document size and control check. This does not establish equivalent content across engines. Committed memory was within 4 MiB of WebView2 in the paired run. Prior tests ran on another desktop configuration, so historical changes cannot be attributed solely to this patch.

The benchmark checks the station is noninteractive before starting the application. It observes child window styles and uses the normal tab action without simulating mouse or keyboard input. Servo renders into its buffers even though Windows reports the entire desktop as invisible. A separate disposable verification run adds a distinct global variable, DOM marker and colored overlay per tab. On the fast cycle all eight state checks passed but only one tab matched its expected color. Allowing at least 1.8 seconds per switch in verification mode passed all eight checks before and after the GPU copy. Rapid repaint is unresolved. This checks same-origin page state and synthetic pixels, not cross-origin security, storage isolation, full-page correctness or physical display. The shared tabs still use one process and storage partition. Pooling remains opt-in.

~~~powershell
python benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode webview2 --mode servo-shared --cycle --tab-pool both --late-cycle --settle 35 --seconds 2 --regions --out pair.json
python benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode servo-shared --cycle --tab-pool both --late-cycle --settle 44 --seconds 2 --verify-slots --out markers.json
~~~

## Shared script execution and ANGLE output in 0.1.106

On this RX 9070 XT the delayed switch used **162.3 MiB less resident system RAM** with the [0.1.19 experiment](https://github.com/FahadArfin/WebRust2/actions/runs/53276934778). Private commit rose by 302.3 MiB. Lower residency alone does not prove lower overall memory pressure.

| Eight signed-out X tabs | Private resident RAM | Private commit | Largest dedicated GPU counter | Sum of dedicated GPU counters |
| --- | ---: | ---: | ---: | ---: |
| WebView2, delayed cycle | 1,272.1 | 1,751.5 | 532.6 | 560.0 |
| Servo, delayed cycle | 1,109.8 | 2,053.8 | 677.3 | 704.7 |
| WebView2, early cycle | 1,410.0 | 2,078.9 | 739.4 | 767.3 |
| Servo, early cycle | 904.9 | 1,342.8 | 275.8 | 304.2 |

Values are median job totals in MiB. GPU sums can count shared allocations twice. Fresh profiles ran sequentially on a hidden desktop. The delayed test switched at 24 seconds and sampled at 35–37 seconds. All eight Servo tabs reported X loads before switching. Each reached the presentation call. Both engines visited eight tabs and returned to the first. WebView2 recorded six distinct final URLs. Early switching began at nine seconds with samples at 21–25 seconds while Servo memory was still rising.

The opt-in host reuses a live event loop for eligible top-level public X documents with separate browsing-context groups and globals. It shares one ANGLE output across separate offscreen framebuffers. A separate diagnostic measured 1,134.9 MiB resident and counted 17 JavaScript runtimes versus 24 in the previous diagnostic. These include more than top-level pages. Content and timing vary.

These checks do not establish pixel parity, concurrent split-view performance, sign-in, playback or complete isolation.

```powershell
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode webview2 --mode servo-shared --cycle --tab-pool both --late-cycle --settle 35 --seconds 2 --regions --out delayed.json
```

## Switching through eight public X tabs in 0.1.105

**WebView2 still uses less system RAM.** Keep WebRust2 0.1.17 if already installed. The optional [0.1.18 host](https://github.com/FahadArfin/WebRust2/actions/runs/53274442287) reduces dedicated GPU allocations but did not improve resident RAM in the two ordinary runs.

| Engine and run | Private resident RAM | Private commit | Largest dedicated GPU counter | Sum of dedicated GPU counters |
| --- | ---: | ---: | ---: | ---: |
| WebView2 | 1,331.6 | 2,003.3 | 721.1 | 748.8 |
| Shared Servo 0.1.17, prior host | 1,678.1 | 3,624.3 | 1,607.9 | 1,632.1 |
| Shared Servo 0.1.18 | 2,035.4 | 3,363.9 | 1,352.7 | 1,381.9 |
| Shared Servo 0.1.18, repeat | 1,788.8 | 3,395.1 | 1,373.5 | 1,397.6 |

All values are medians in MiB across five job samples at 21–25 seconds on the RX 9070 XT. GPU counters can count shared allocations multiple times. Each fresh signed-out profile opened the same eight public addresses on a non-input Windows desktop and switched through every tab back to the first. The prior host ran before adding the new executable hash to Astra. The paired WebView2 and new Servo runs used the same final executable. Live content varies. No tabs were deliberately unloaded.

WebView2 visited eight visible render widgets with distinct controllers and retained the same eight controllers through sampling. Hidden widgets may lose their size or detach, so the cycle check tracks controller identity across the whole traversal. All eight navigations succeeded with six distinct final URLs. Each Servo run had eight docked views and eight X load markers. These checks do not establish matching pixels, signed-in behavior or playback.

The new shared host halves both picture tile dimensions and shrinks three atlas dimensions from 2048 to 1024. After 450 ms with the painter hidden it requests WebRender cache reclamation and processes asynchronous resource updates without presenting. The page, rendering context and script state stay alive. A separate diagnostic run measured 1,659.5 MiB resident with 24 runtimes, 403.4 MiB JavaScript malloc, 261.5 MiB used GC heap, 102.3 MiB JavaScript non-heap, 135.5 MiB WebRender images and 99.6 MiB layout. These counters can overlap and do not identify the cause of the entire gap. The interpreter trial used 1,760.2 MiB. Neither diagnostic was used as the ordinary comparison.

Run with a fresh output name and the intended verified host in WebRust2\tabs.

```powershell
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode webview2 --mode servo-shared --cycle --regions --out switched.json
```

## Eight public X tabs with compact shared rendering in 0.1.104

| Engine | Median private resident RAM | Largest dedicated GPU counter | Sum of dedicated GPU counters |
| --- | ---: | ---: | ---: |
| WebView2 | 1,191.1 MiB | 266.9 MiB | 297.3 MiB |
| WebRust2 0.1.17, balanced | 1,380.0 MiB | 763.4 MiB | 784.7 MiB |

The gap in this pair was 188.9 MiB. The previous pair showed a 669.4 MiB gap. Servo used 428.8 MiB less, while WebView2 used 51.7 MiB more. These are individual runs against a changing site. The readings are from one RX 9070 XT system, using the same executable for both engines, new profiles, a non-input desktop, the x-public addresses below and five samples at 21–25 seconds. Aggregate Servo allocation reporting was off for this comparison. Summed GPU counters can double-count shared allocations.

All eight Servo views reported a completed X load and retained their own window under one host. All eight WebView2 navigations succeeded with eight live widgets and six distinct final URLs. Login prompts, redirects or differences in rendered content can affect the result. Signed-in timeline playback and seeking remain unverified.

### What accounts for the difference?

Immediately after sampling, Windows reported 1,347.3 MiB of ordinary private writable pages for the Servo job versus 1,104.3 MiB for WebView2. Write-combined private pages measured 79.1 versus 22.2 MiB. Other regions partly offset these differences. These snapshots were taken sequentially and do not sum to the earlier medians. Windows protection flags cannot identify the owning library or prove that a particular allocation is video data.

Two separate diagnostic runs of the new host reported 18 JavaScript runtimes each and the following allocation sizes near 16 seconds. They used the prior settings and the new balanced policy respectively. The diagnostic runs measured 1,883.3 and 1,665.1 MiB of private resident memory. The reporting work and live page variance can affect totals.

| Servo counter | Prior policy | Balanced |
| --- | ---: | ---: |
| JavaScript malloc | 583.0 MiB | 342.9 MiB |
| JavaScript non-heap | 136.8 MiB | 96.8 MiB |
| Used GC heap | 261.6 MiB | 253.3 MiB |
| WebRender images | 139.5 MiB | 132.6 MiB |
| Layout trees | 106.4 MiB | 107.5 MiB |
| Image cache | 38.6 MiB | 37.5 MiB |
| HTTP cache | 2.9 MiB | 1.7 MiB |

These internal counters overlap Windows measurements. The largest observed reduction was in JavaScript allocations. The new host limits each young generation to 2 MiB, triggers a staggered one-time shrinking collection at script event boundaries without waiting for video, requests default heap cleanup once and hides background views from the painter. A separate steady run using the JavaScript interpreter measured 1,374.7 MiB. Astra keeps baseline compilation enabled given the small difference and potential CPU cost.

A separate balanced run switched through all eight tabs and back to the original, with one visible surface at each recorded transition. Its median rose to 1,729.4 MiB private RAM and 1,703.6 MiB summed dedicated GPU counters. Each view retains its rendering context. This check established window switching and load markers, without pixel or audiovisual validation.

### Reproduce

Use the [verified host build](https://github.com/FahadArfin/WebRust2/actions/runs/53271700767) in the tabs folder. Use new report paths for every run.

```powershell
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode webview2 --mode servo-shared --regions --out pair.json
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode servo-shared --tab-memory baseline --tab-report --regions --seconds 2 --out baseline.json
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode servo-shared --tab-report --regions --seconds 2 --out balanced.json
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode servo-shared --cycle --seconds 2 --out cycle.json
```

## One Servo engine for eight public X tabs in 0.1.103

| Runtime | Median private RAM | Largest dedicated GPU counter | Sum of dedicated GPU counters |
| --- | ---: | ---: | ---: |
| WebView2 | 1,139.3 MiB | 199.2 MiB | 228.0 MiB |
| WebRust2 0.1.16, separate engines | 2,401.3 MiB | 166.5 MiB | 800.0 MiB |
| WebRust2 0.1.16, shared engine | 1,808.7 MiB | 717.0 MiB | 738.4 MiB |

One shared engine used 592.6 MiB less private resident memory (24.7%) than eight isolated Servo engines. WebView2 still used 669.4 MiB less than shared Servo. Windows can attribute the same GPU allocation to several processes. The largest per-process value is a lower bound, and adding counters can overstate unique VRAM use. A change in process count affects both measures.

These are three short runs on the RX 9070 XT using the same Astra executable, a fresh profile per run, a hidden Windows desktop at 1280 × 800 and five samples from 21 to 25 seconds. Each measurement covers Astra and its job descendants. The x-public workload opens Home, Explore, RustLang, mozilla, NASA, SpaceX, Microsoft and github on x.com. It replaces the earlier login and search routes, so compare rows within this table. Run the following with a verified 0.1.16 tab host installed alongside Astra.

```powershell
python -B benchmarks/servo_tabs.py --exe .\astra.exe --workload x-public --mode servo-shared --mode webview2 --mode servo --out public-tabs.json
```

The shared run kept eight distinct views in a single host, with stable slots and window handles across samples, and persisted eight requested addresses at shutdown. All eight views reported a completed X load. Eight separate hosts stayed docked in the isolated run. WebView2 showed eight live widgets and eight successful requested navigations with six distinct final addresses. Redirects, sign-in prompts and different rendered content remain possible. These checks do not establish equivalent feeds, playback or signed-in performance.

A single engine shares its disposable AppContainer, process, storage and crash boundary across eligible X views. Each view has separate input and rendering state. Astra limits entry by URL and profile context. The [host](https://github.com/FahadArfin/WebRust2/commit/bf8f01b81cbdae5b2da00a8f454434f077f2e728) limits document navigations including redirects. Keep sensitive browsing in WebView2. Launch Astra with `ASTRA_SERVO_ISOLATE=1` for separate Servo processes.

## Eight X tabs in 0.1.102

In 0.1.102, Astra and WebRust2 share one read-only copy of the verified executable, ANGLE libraries and GStreamer runtime across up to 16 tab launches. Each tab keeps a separate AppContainer identity, process, JavaScript heap and writable data. The verified 0.1.15 build reduces the staged bundle from 285.5 MiB to 176.0 MiB by excluding 76 DLLs outside the observed and imported dependency set. All 47 media plugins remain. The change saves disk space and permits shared code pages. Private RAM is measured separately.

| Eight signed-out X tabs | Median private RAM | Dedicated GPU lower bound | Sum of dedicated GPU counters |
| --- | ---: | ---: | ---: |
| WebView2 | 1,153.9 MiB | 295.2 MiB | 322.8 MiB |
| WebRust2 0.1.8 before sharing | 2,347.9 MiB | 235.7 MiB | 723.1 MiB |
| WebRust2 0.1.8 with shared files and compact caching | 2,355.1 MiB | 308.5 MiB | 776.9 MiB |
| WebRust2 0.1.15 with sharing and compact JS | 2,097.8 MiB | 308.5 MiB | 771.6 MiB |

The compact build used 250.1 MiB less private RAM than the starting Servo run and 943.9 MiB more than WebView2. Windows reported about 41 to 111 MiB of executable pages shared with other processes in each of the eight compact hosts. These references overlap. The dedicated GPU sum can also count shared allocations more than once.

Each row uses one short run on the RX 9070 XT. WebView2 used the build just before the Servo-only docking retry change. Its eight requested addresses appeared in successful navigation history and all eight widgets remained live. Some signed-out addresses redirected. The compact Servo run used the retry fix and all eight hosts stayed docked. An earlier seven-host attempt, a WebView2 shutdown timeout and a WebView2 repeat with only one recorded navigation were excluded. Identical rendered content was not established, and the private RAM differences are observations from separate runs.

### What used the original 248 MiB?

A repeat on X Home with the 0.1.8 host measured 247.8 MiB median private working set for the whole job. The final sample was about 32.4 MiB for Astra and 215.5 MiB for WebRust2. A subsequent walk of the host’s memory regions found about 202.3 MiB of ordinary writable private pages, 12.5 MiB of write-combined private pages, 0.6 MiB of executable private pages and 4.1 MiB of private image pages. Sampling as the page runs introduces timing differences.

A separate sandboxed WebRust2 memory probe at about ten seconds attributed the following allocations on X Home. These are internal counters. They overlap the operating system measurements and include memory that may be outside the working set.

| Servo allocation | 0.1.8 | Compact 0.1.15 |
| --- | ---: | ---: |
| JavaScript malloc | 81.1 MiB | 49.9 MiB |
| Used garbage-collected heap | 25.4 MiB | 21.9 MiB |
| JavaScript outside the heap | 25.4 MiB | 15.0 MiB |
| HTTP response cache | 3.9 MiB | 3.0 MiB |
| Image cache | 4.4 MiB | 4.4 MiB |
| WebRender images | 5.4 MiB | 4.8 MiB |

The largest JS nursery reported 21 MiB of capacity before and 4 MiB after. The compact run used baseline compilers, one layout worker and smaller caches. It also included intervening host changes, so the comparison cannot isolate individual effects. A single docked X Home trial in the compact build measured 236.1 MiB for the whole job, including Astra.

### How to repeat the comparison

From the repository root, use x64 Python on Windows with a verified WebRust2 installation next to the test executable. Use fresh report filenames.

```powershell
python -B benchmarks/servo_tabs.py --exe C:\Astra\astra.exe --out eight.json
python -B benchmarks/servo_tabs.py --exe C:\Astra\astra.exe --workload x-home --mode servo --profile-memory --out home.json
```

Each run uses a hidden desktop and a disposable signed-out profile. The eight addresses cover Home, Explore, Search, the sign-in landing page and four public profiles. The trial explicitly starts all eight even though ordinary background Servo launches are lazy. Each engine gets 21 seconds to start, then five samples one second apart. WebView2 must show eight live widgets and eight successful requested navigations. Servo must have eight distinct docked processes at every sample. Docking cannot prove completed rendering. The workload does not exercise a signed-in timeline, autoplay or seeking.

## X Home engine trial in 0.1.101

Astra opened https://x.com/home in separate fresh profiles on a hidden Windows desktop at 1280 × 800. Each engine ran once with 12 seconds to start and five samples over the next four seconds. Values cover the entire Astra process tree.

| Engine | Median private working set | Dedicated GPU memory, lower bound | Sum of process GPU counters |
| --- | ---: | ---: | ---: |
| WebView2 | 296.1 MiB | 104.4 MiB | 126.8 MiB |
| Forced WebRust2 Servo | 248.1 MiB | 144.1 MiB | 165.5 MiB |

Shared allocations can appear in multiple process counters. The largest process gives a lower bound. The sum may double count. The forced run contained only Astra and WebRust2, with a 1272 × 710 child in the browser. Both runs exited normally. The hidden capture could not verify equivalent page contents. These are launch measurements only. The signed-in timeline, scrolling, smart autoplay and seeking remain unverified.

Astra uses a native Rust window and WebView2 Evergreen for web content. An empty start page can avoid launching a renderer. Opening a site starts a [browser process group](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model) with a browser broker, renderer processes, GPU services and utility processes. Site isolation can put frames from one page in different processes. One tab does not imply one renderer.

## Astra 0.1.20 and WebRust2 MSE 0.1.8

With the [0.1.20 portable package](https://github.com/FahadArfin/Astra-Browser/releases/tag/v0.1.20), two small loopback pages used 99.1 MiB of private resident memory across the entire browser job. After unloading the first and putting the other to sleep, Astra and six WebView2 processes still used 88.7 MiB. Unloading that final page left the native shell at 3.4 MiB. Both links remained in the tab strip. Selecting either reloaded it once. This measures an idle tab cleanup, outside video playback.

### Starting a separate player

For the lowest overhead when opening a public video in Astra, start with a blank tab, press **Ctrl+Shift+F9** and enter the link. This path starts Servo directly. The separate-window command keeps a loaded browser page in memory until you unload or close it. The optional **Move video to WebRust2 and unload tab** command combines both steps after confirmation and a foreground player check. Keep it open if you need its chat or other controls. One isolated check saw all six WebView2 subprocesses exit after unloading the sole source page while the Servo player continued running.

### Short playback samples with the pinned 0.1.8 player on a Radeon RX 9070 XT

These are medians over the measured playback window for the standalone player tree. Each row represents one short run. The Astra user interface and any other browser windows are outside these figures.

| Public player | Stream | Private resident RAM | Private commit | Dedicated GPU | Shared GPU | Sink drops |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| YouTube | 720p AV1 | 177.3 MiB | 475.2 MiB | 273.5 MiB | 6.8 MiB | 0 |
| Twitch | 1080p H.264 | 297.2 MiB | 557.3 MiB | 247.5 MiB | 13.8 MiB | 0 |

The hardware decoder placed video frames in D3D11 surfaces. ANGLE sampled the converter's GPU textures directly. The player counted 188 texture releases for YouTube and 375 for Twitch, with no observed CPU video readbacks, producer copies, ANGLE copies or fallback transfers. A matched YouTube control using a GPU copy recorded 183 producer copies and 171.4 MiB resident. These short sessions demonstrate fewer copies. They do not establish a reduction in system RAM from sharing alone.

Windows still keeps the site's JavaScript, DOM, network requests, media metadata, audio state and native libraries in system memory. Private commit measures a separate allocation obligation. Adding it to the resident figure would count some memory twice. Shared GPU memory also uses system RAM and can overlap other counters. AV1 hardware decode handles the compressed video. AV1 encoding has no role in viewing that stream.

Eligible media responses can bypass the extra replay copy. In these two sessions the peak input retained by the instrumented Rust MediaSource queue stayed below 0.7 MiB. That counter excludes other queues and the rest of the application. The next optimization target is live page and JavaScript memory. The optional player keeps D3D11 enabled and has no fixed VRAM target.

The [matching experimental release](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.8) was built from `7f9142a7cdddae5a81abd51fda0a2bf9d17e37dd`. These measurements used the compact media cache, startup garbage collection and direct converter sharing. Actual memory varies with the site's current player, ad state, codec and resolution.

## Astra 0.1.18 and WebRust2 MSE

The [matching optional player](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.5) opens the official public YouTube or Twitch player without a Chromium tab. Follow the [setup instructions](../README.md#play-a-public-stream-without-webview2). Type the public link, press **Ctrl+Shift+F9** before Enter and review the destination. The player has no browser sandbox. Avoid sign-ins and sensitive URLs.

### Short playback checks with WebRust2 MSE 0.1.5

The [0.1.5 player](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.5) samples a shared D3D11 texture directly on compatible ANGLE devices. A GPU copy into that shared texture remains. The player also stops keeping a duplicate replay buffer for eligible scripts when the response grows past 512 KiB.

| Official player | Private resident RAM | Private commit | Dedicated GPU | Shared GPU |
|---|---:|---:|---:|---:|
| YouTube 720p AV1 | 171.8 | 494.0 | 272.5 | 8.8 |
| Twitch 1080p H.264 | 248.6 | 563.8 | 245.5 | 13.8 |

All figures are MiB. Each row is the median of the final three one-second samples in a fresh muted player on a Radeon RX 9070 XT. Measurements exclude the launcher and measurement tools. Both sessions reported zero dropped frames, zero bridge readbacks and zero ANGLE-local copies. Twitch discarded nine oversized replay buffers. An earlier Twitch attempt measured 300.6 MiB of private resident RAM but failed the check for the selected video playing. Site conditions vary. These short runs do not establish a sustained reduction or a comparison at equal resolution.

### What changed in system RAM

* **Media sample ownership.** In a 42-sample MediaSource replay, the older GStreamer plugin still held all 42 compressed samples at shutdown. The fixed plugin delivered all 42 and retained zero. [The ownership regression](https://github.com/FahadArfin/WebRust2/blob/mse-v0.1.3/mse/tests/check-mse-sample-ownership.ps1) checks a specific source of growth. It cannot establish an upper bound for a long stream.
* **JavaScript.** The focused player requests one shrinking collection per active runtime after playback begins. With the 0.1.2 binary, switching this on reduced observed private resident memory from 202.0 to 180.0 MiB for YouTube 720p AV1 and from 323.4 to 266.0 MiB for Twitch 1080p H.264 in one paired run each. The corresponding private commit readings went from 507.1 to 485.2 MiB and from 604.2 to 589.8 MiB. In separate diagnostic runs, one YouTube runtime reported about 14 ms in collection and Twitch runtimes reported about 25 ms combined. A script can pause briefly. Set `WEBRUST2_STARTUP_GC=0` in the launching process for the control.
* **Reusable responses.** In focused mode, the 0.1.3 HTTP cache admits complete bodies and limits their retained capacity to 32 MiB per cache instance. One URL can occupy at most 512 KiB across its variants. Replaying 512 KiB caused one network request and 512 KiB plus one byte caused two. Replacing a cached small response with a large one forced the next request back to the server. Active readers, JavaScript, media buffers and metadata have separate lifetimes. A generated 14-second MediaSource check also observed the earliest buffered time advance twice after playback with a six-second back buffer. With eviction disabled the full interval remained. These controls apply to WebRust2. Evergreen WebView2 owns its own media buffers.

### Official player results with WebRust2 MSE 0.1.3

| Official player | Ordinary cache | Bounded cache | Private commit, bounded | Dedicated GPU, bounded | Shared GPU, bounded |
|---|---:|---:|---:|---:|---:|
| YouTube 720p AV1 | 176.8 | 176.2 | 480.5 | 277.0 | 6.8 |
| Twitch 1080p H.264, first pair | 262.1 | 308.9 | 590.0 | 255.2 | 13.8 |
| Twitch 1080p H.264, reversed order | 261.8 | 257.3 | 581.1 | 255.2 | 13.8 |

The two cache columns are private resident RAM in MiB. All figures are medians of three one-second playback samples near the end of short runs on Windows 11 with a Radeon RX 9070 XT. Each run used a fresh muted process, compact JavaScript, a one-time startup collection per eligible runtime and no heap diagnostics. Measurements exclude the Astra shell and observer. GPU counters may overlap other counters.

All six runs showed advancing frames, D3D11 hardware decoding, zero reported drops, no detected Chromium process and no video bridge readbacks. The bridge still copies textures on the GPU. The variation between Twitch runs is larger than the effect we can attribute to the cache. The limit bounds what the cache retains and can increase network traffic. It does not establish a lower steady working set.

### D3D11 and D3D12

The [decoder comparison](../benchmarks/D3D-DECODE.md) holds each clip constant while changing the decoder and output memory. Those counts include the decoder process alone. In the actual player, the GPU holds decoded surfaces and compositing resources. JavaScript objects, the DOM, networking, compressed segments and parts of the graphics driver still use system RAM. Private working set measures resident private pages. Commit measures the backing Windows has promised. Neither number should be added to GPU counters to estimate physical RAM.

## Astra 0.1.16 and WebRust2 MSE

Use the [matching optional 0.1.1 player](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.1) with the [setup steps](../README.md#play-a-public-stream-without-webview2). To avoid loading the watch page, type a supported link and press **Ctrl+Shift+F9** before pressing Enter, then review and confirm. The player has no browser security sandbox. Keep it to public test media.

### Short playback on a Radeon RX 9070 XT

| Official embed | Private RAM | Commit | Dedicated VRAM | Shared GPU | Video frames | Reported drops |
|---|---:|---:|---:|---:|---:|---:|
| YouTube 720p AV1 | 207.3 | 513.9 | 277.0 | 6.8 | 320 | 0 |
| Twitch 1080p H.264 | 314.0 | 596.0 | 255.2 | 13.8 | 476 | 0 |

The [Windows CI package](https://github.com/FahadArfin/WebRust2/actions/runs/52245829156) opened the same public links as the earlier comparison in fresh, muted player processes on a non-input desktop. Values in MiB are medians of three one-second samples with advancing playback. A single WebRust2 process was measured in each case. The launcher, any separate Astra windows and the observer are outside these figures. None of the sampled job processes or modules identified WebView2 or Chromium.

The native decoder and presentation counters advanced. The bridge performed 182 texture handoffs on YouTube and 499 on Twitch, including 3 and 25 redraws that reused an unchanged frame. New frames still use two GPU copies. The bridge recorded no fallback or video readback. This does not establish zero-copy scanout or count all driver traffic.

Compared with 0.1.0, private RAM rose 3.2 MiB on YouTube and fell 11.4 MiB on Twitch. Site content and startup timing vary. Treat this as a mixed result. Short measurements cannot show whether retained compressed samples accumulate over a long session.

### Where system RAM is still needed

D3D11 can keep decoded frames and color conversion in dedicated VRAM. The CPU still runs the player scripts, handles requests and controls video playback. In separate diagnostic runs, Servo identified one JavaScript runtime on YouTube and four on Twitch. It reported 35.0 and 66.0 MiB of JavaScript malloc allocations, respectively. The dedicated Twitch worker also reported 37.7 MiB of non-heap storage. This category can include code and mapped buffers. These are allocation counters. They may overlap and include memory outside the resident working set.

The player frees the network buffer after a successful XHR ArrayBuffer conversion and avoids retaining a duplicate response for eligible uncached requests. The traffic counters recorded 1,862,126 bytes on YouTube and 478,462 on Twitch over the run. Those totals are cumulative and cannot be subtracted from the RAM figures. A [local check](https://github.com/FahadArfin/WebRust2/blob/facdc0b70e4f0f757789a9b77f7db4de91d7c2a0/mse/tests/response_buffers.py) checked all 393,239 bytes in both modes, verified cache replay and exercised valid and invalid integrity metadata.

Astra now lists a live **WebRust2 Servo** row for each player launched by the browser. In a separate loopback menu check, unloading the original tab closed all six WebView2 processes. The player stayed visible in Task Manager until its window exited. A separate process can still hold other tabs open. Save edits and check the new player before unloading the original page. It ends the original session, including chat in that tab.

## Astra 0.1.15 and WebRust2 MSE

[WebRust2 MSE 0.1.0](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.0) runs official YouTube and Twitch players in a Rust window using Servo and GStreamer. It requires separate installation. Use it only for public test media because the host lacks a browser security sandbox. Starting directly with --webrust2-mse or pasting a link from a blank Astra window with **Ctrl+Shift+F9** avoids loading an extra page in WebView2. See [installation and commands](../README.md#play-a-public-stream-without-webview2).

### Same codec and resolution, three optimized native builds

The measurements below are in MiB. Private RAM means the resident working set private to the player process. Commit includes private allocations that may be paged out. Dedicated VRAM and shared GPU memory use [Windows graphics counters](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/). The columns can overlap. Adding them would double count some memory.

| Build | Player | Private RAM | Commit | Dedicated VRAM | Shared GPU | CPU |
|---|---|---:|---:|---:|---:|---:|
| [WGL](https://github.com/FahadArfin/WebRust2/actions/runs/52231728218) | YouTube 720p AV1 | 393.7 | 972.3 | 397.3 | 9.4 | 0.98% |
| [ANGLE](https://github.com/FahadArfin/WebRust2/actions/runs/52234640404) | YouTube 720p AV1 | 205.2 | 509.1 | 276.2 | 6.8 | 0.39% |
| [Release](https://github.com/FahadArfin/WebRust2/actions/runs/52240802523) | YouTube 720p AV1 | **204.1** | 509.0 | 276.2 | 6.8 | 0.59% |
| WGL | Twitch 1080p H.264 | 637.9 | 1029.7 | 334.3 | 12.4 | 0.88% |
| ANGLE | Twitch 1080p H.264 | 345.9 | 624.4 | 248.7 | 9.8 | 1.07% |
| Release | Twitch 1080p H.264 | **325.4** | 605.7 | 255.2 | 13.8 | 0.68% |

Each optimized GitHub package ran separately on Windows 11 with an RX 9070 XT. The [native streaming check](../tests/native_streaming.py) started a real muted window on a private, non-input desktop. It sampled the owned process tree and checked every observable process and module against known WebView2 and Chromium components. Each run contained one player process. The measurements exclude the observer and any separately open Astra window. Each row gives medians from the final three one-second samples during progressing playback. CPU is a fraction of whole-system capacity. The site chose quality. Live content and ads can change between runs.

The release showed D3D11 AV1 output for [YouTube](https://www.youtube.com/watch?v=8aGhZQkoFbQ) and D3D11 H.264 output for [Twitch](https://www.twitch.tv/crittervision). The final observations were 317 and 455 video frames, respectively, with zero reported drops. The bridge recorded 182 and 474 GPU texture handoffs, zero video-surface readbacks and zero fallback transfers. The separate [graphics checks](../GPU_VIDEO.md) inspect decoded pixels and resolution changes. No driver-wide zero-copy claim follows from those counters.

The WGL-to-release difference was **189.6 MiB on YouTube** and **312.5 MiB on Twitch**. The larger step coincided with switching the compositor to ANGLE over D3D11. Both builds already used D3D11 decoding. A separate graphics trace showed a large private address reservation around AMD OpenGL initialization. A reservation alone costs no equivalent amount of RAM. Parts became resident during playback. These observations suggest a driver and compositor contribution, without assigning every byte to the driver.

The release limits the young JavaScript heap to 4 MiB per runtime in focused mode, performs earlier garbage collection and avoids some optimizing compilers. This is a ceiling on the nursery only. The last two builds differed by 1.1 MiB on YouTube and 20.5 MiB on Twitch. One short run per build cannot separate tuning effects from site variation. The earlier WebView2 memory-saver result below was 320.3 MiB on Twitch. These data do not establish that Servo always beats the lightest WebView2 configuration.

### Why the GPU cannot take every byte

D3D11 can keep decoded surfaces, color conversion and compositor textures in GPU memory. The player still executes provider JavaScript, runs the DOM and layout, processes network responses, queues compressed media, and maintains audio, fonts and driver state in system memory. One separate diagnostic on the first ANGLE build found four JavaScript runtimes on Twitch. Servo reported 78.5 MiB in JavaScript malloc allocations, 27.1 MiB used in the garbage-collected heap and 57.7 MiB of non-heap JavaScript memory. These internal figures have different accounting from Windows resident bytes. They should not be added to the table.

Focused playback bounds individual append sizes, limits SourceBuffers, and trims older media on subsequent appends. These controls target compressed data. They cannot bound live page code or a driver allocation. A hardware AV1 encoder is useful for producing video. Watching an already encoded stream uses a decoder. The [mpv hardware decoding and demuxer settings](https://mpv.io/manual/stable/) and [Streamlink buffer controls](https://streamlink.github.io/cli.html) illustrate approaches for direct streams. WebRust2 keeps the sites' players, playback rules and controls, so a bare-file player's memory use is a different baseline.

### Release the original page

If the full site is already open, start the separate player and check it first. Choose **Tools → Unload video tab** or right-click the tab and choose **Tab memory → Unload tab**. Playback, calls and chat in the original page stop. Astra retains the link for a fresh reload and clears that tab's back history. Save edits first. The command does not unload protected tabs or pending transfers.

In [a two-page local check](../tests/unload_live.py) private RAM across the Astra process tree went from 97.5 MiB to 3.4 MiB two seconds after both tabs were unloaded. All seven WebView2 processes exited. The native shell remained open, and reselecting each tab reloaded its original URL once. A separate [menu-launch check](../tests/servo_switch_live.py) loaded a local capability page in Servo alongside a regular Astra tab. Unloading the original left both windows open and closed all six WebView2 processes. These are local lifecycle checks. The 3.4 MiB reading excludes video playback.

Press **F8** in the installed MSE window to see its own process metrics. The monitor is off at startup and samples on a worker while visible. Press F8 again to stop it. An unavailable reading is shown as a dash.

## Astra 0.1.14 and WebRust2 Player

For Twitch, try the private player with the experimental memory saver. For YouTube start with defaults. Click Play if necessary. Use plain public links without extra query parameters. URLs are visible in process arguments.

~~~powershell
./astra.exe --webrust2-player 'https://www.twitch.tv/crittervision' --memory-saver
./astra.exe --webrust2-player 'https://www.youtube.com/watch?v=8aGhZQkoFbQ'
~~~

These launch one fresh player without a restored session. From a running browser, **Tools → Open in WebRust2** also offers the streaming player for recognized links. The CLI avoids retaining other open tabs. The [standalone download](https://github.com/FahadArfin/WebRust2/releases/tag/player-v0.1.0) needs no Astra or Servo installation.

### What changed in RAM

Astra's Windows x64 release ran on an isolated desktop with real WebView2 windows. Each row uses a fresh session with a three-second sampling window. The total is median private working set for the entire job. Renderer and GPU process figures are separate snapshots taken immediately afterward. They are system RAM, in MiB. The GPU process still needs CPU-side objects, command buffers, metadata and driver allocations.

| Astra player | Setting | Total MiB | Renderers MiB | GPU process MiB | CPU | Frames advanced |
|---|---|---:|---:|---:|---:|---:|
| Twitch 1080p H.264 | Default | 386.4 | 229.6 | 73.1 | 1.85% | 112 |
| Twitch 1080p H.264 | Memory saver | 320.3 | 177.8 | 65.3 | 2.92% | 114 |
| YouTube 720p AV1 | Default | 207.1 | 86.9 | 68.7 | 1.17% | 93 |
| YouTube 720p AV1 | Memory saver | 214.1 | 91.2 | 69.9 | 1.56% | 93 |

The player reported D3D11 hardware decoding and direct NV12 texture binding on both services. No additional dropped frames appeared in the four intervals. Direct texture binding does not prove end-to-end zero-copy presentation. The runtime controls frame queues. Drivers and Windows decide which graphics allocations remain resident in VRAM. Moving JavaScript heaps, the DOM or the browser broker to VRAM is outside this interface.

Memory saver requests both V8 size optimization and memory saver mode. All four Twitch renderers and both YouTube renderers carried both switches in the respective saver runs. The standard controls carried neither. The flags do not impose a hard limit. Twitch used 66.1 MiB less in this pair, including a 51.8 MiB lower renderer snapshot. YouTube used 7.0 MiB more. Both CPU samples increased. Single short pairs cannot establish repeatability or long-session savings. The Twitch live content changed between runs. System RAM load was 74–76 percent.

Three runs missed the harness's four-second shutdown deadline after measurement. Two initial Twitch controls timed out verifying mute and were excluded. After allowing the menu to finish closing and extending the shutdown allowance, the Twitch control exited normally in 11.8 seconds. Disposable site profiles were removed.

### Standalone host

[WebRust2 Player 0.1.0](https://github.com/FahadArfin/WebRust2/blob/player-v0.1.0/player/README.md) runs the shared official embed with WebView2 in one Rust window. Compact JavaScript is on by default. At 720p Twitch measured 326.2 MiB with compact JavaScript versus 350.9 MiB with --standard-js. YouTube measured 208.5 MiB at 720p versus 214.1 MiB at 480p. YouTube selected different qualities, so the pair does not measure the effect of the flag. All four sampled standalone sessions showed frame progress, closed normally and removed their profiles. These runs requested D3D11 without inspecting the decoder. The standalone and integrated runs differ in window size and startup policy.

### Native Servo

The [direct Servo developer build](https://github.com/FahadArfin/WebRust2/actions/runs/52215841865) merges duplicate wakeups and redraw requests and suppresses hidden paints. On an isolated desktop a local page reported a computed width, responded to pointer and keyboard input and resumed after minimize and restore. The capture lacked visual detail, so this only establishes behavior. That stock build reported MediaSource as undefined. The separate patched MSE build above now supports streaming. A Servo process that fails to play the video cannot provide a valid RAM comparison.

## Astra 0.1.12 playback and WebRust2

To minimize RAM while streaming, launch the lightweight player directly. On Twitch, try **Tools → Compact JavaScript (experimental)** before loading a page. Restart Astra if the profile already has a WebView2 environment. For a one-time comparison, launch a fresh profile with --lightweight-player and repeat with --compact-js.

These are two settings in the same 0.1.12 executable. Both use WebView2. Values show default → compact in MiB. Whole-job private working set and dedicated GPU memory are medians over three seconds. The process columns are a later snapshot, so their sum will differ from the median.

| Lightweight player | Whole job RAM | Website renderers | GPU process RAM | Browser and helpers | Dedicated GPU memory |
|---|---:|---:|---:|---:|---:|
| Twitch 1080p H.264 | 352.8 → 308.4 | 227.1 → 172.9 | 67.9 → 68.1 | 52.0 → 52.3 | 199.2 → 214.2 |
| YouTube 480p AV1 | 211.0 → 211.0 | 87.8 → 89.4 | 73.6 → 69.0 | 45.8 → 46.4 | 177.5 → 186.9 |

Twitch used 44.4 MiB less RAM (12.6%) with compact JavaScript. CPU rose from 0.88% to 1.17% of total logical CPU capacity. YouTube's RAM was unchanged to one decimal place and CPU moved from 1.95% to 1.27%. These short samples cannot establish sustained savings or attribute a change in VRAM to moving allocations out of system memory.

A Windows 11 PC with a Radeon RX 9070 XT ran the players on an isolated desktop in fresh profiles. YouTube settled for six seconds and Twitch for twelve. Each pair matched dimensions at its endpoints. All four samples advanced with zero additional dropped frames. The decoder reported D3D11VideoDecoder with direct NV12 texture binding. Later presentation copies are unknown. The compact flag was present on both YouTube renderers and all three Twitch renderers in the compact runs only.

### What works in WebRust2

[WebRust2](https://github.com/FahadArfin/WebRust2) opens [Servo 0.9.0](https://github.com/servo/servo/releases/tag/v0.9.0) in a separate experimental window. For a single-engine session use `astra.exe --webrust2 https://example.org/`. The Tools command keeps the original tab open, which can keep two engines resident. Use public test pages only. The experiment lacks a production sandbox and shared sign-ins.

The menu check confirmed a Servo user agent and JavaScript layout. The direct launch opened YouTube and Twitch windows titled for the requested sites. Median private working sets of 227.5 MiB and 187.1 MiB describe page loading only. Playback could not be confirmed, so neither figure belongs in the streaming table. Offscreen captures showed too little detail to establish visual correctness.

A local H.264 MP4 advanced to 3.99 seconds at 640 × 360. The AV1 control returned [media error 4](https://developer.mozilla.org/en-US/docs/Web/API/MediaError/code). Hardware decoding was not established in Servo. The control pages lacked MediaSource and the encrypted media key-system API. Sites use [Media Source Extensions](https://developer.mozilla.org/en-US/docs/Web/API/Media_Source_Extensions_API) to feed adaptive streams. Keep WebView2 for streaming until actual playback and decoder behavior can be compared at equal quality.

The [developer build](https://github.com/FahadArfin/WebRust2/tree/main/native) links Servo directly into a Rust window. A separate Windows check confirmed CSS layout, mouse clicks, keyboard input and clean shutdown. This build uses OpenGL and omits the GStreamer media backend. Astra's optional runtime currently uses the upstream shell.

## Astra 0.1.11 built-in Compact JavaScript

Use **Tools → Compact JavaScript (experimental)** before opening a site, or restart the profile after changing the preference. For one launch use --compact-js. The GPU and memory report shows the requested state. The setting applies to the profile’s shared WebView2 environment. It leaves D3D11 and the provider’s quality controls alone.

Each row shows default → compact in MiB. The first column of numbers is the median private working set across the entire job during three seconds. The remaining columns are one separate in-app snapshot per run, taken afterward. They cannot be added to reproduce the median. Other includes the WebView2 browser and helpers. The native Rust host was 3.0–3.1 MiB.

| Lightweight player | Whole job | Website renderers | GPU process RAM | Other |
|---|---:|---:|---:|---:|
| Twitch 1080p, pair 1 | 354.9 → 311.6 | 230.6 → 171.5 | 66.2 → 75.1 | 53.1 → 52.9 |
| Twitch 1080p, pair 2 | 354.5 → 304.2 | 225.2 → 172.6 | 69.1 → 64.4 | 52.8 → 52.5 |
| YouTube 720p, pair 1 | 207.7 → 215.0 | 91.4 → 93.3 | 72.1 → 74.1 | 45.6 → 45.9 |
| YouTube 720p, pair 2 | 210.9 → 201.0 | 93.0 → 84.0 | 75.2 → 70.0 | 45.4 → 47.1 |

Twitch used 43.3 and 50.3 MiB less whole-job private RAM. Its largest difference was in the renderers. The second compact run used more CPU, rising from 0.88% to 1.27% of total logical CPU capacity. YouTube varied in both directions. Neither site showed a consistent reduction in GPU process RAM. Dedicated VRAM across all eight runs ranged from 190.9 to 204.7 MiB.

These Windows 11 runs used fresh profiles on an isolated desktop, the same viewport, a Radeon RX 9070 XT and the provider players. The JSConf talk settled for six seconds, CritterVision for twelve. Each pair was repeated in reverse order. The video size matched at both endpoints. All eight intervals advanced by 84–123 frames with zero additional drops. Startup drops are excluded. The native playback report identified D3D11VideoDecoder with direct NV12 texture binding for AV1 on YouTube and H.264 on Twitch. This establishes decoder output only. It cannot establish zero copies during presentation.

Both YouTube renderers carried the size switch in both compact runs. Twitch renderer enumeration was inconclusive in three post-sample checks. A separate compact Twitch launch confirmed the switch on both readable renderers. These observations do not predict sustained savings, behavior on other sites or the impact on eight loaded tabs. The flag is experimental and off by default.

## Where additional savings can come from

- **Renderers** hold page scripts, compiled code, layout, player state and some media buffers. Compact JavaScript targets V8. The lightweight mode avoids the surrounding site. Its outer document now skips draft listeners and mutation tracking while remaining ineligible for automatic unloading. The official iframe still runs its own player.
- **GPU process** private RAM includes CPU-side graphics and driver work. Dedicated video memory is counted separately. Astra limits preview readback and spaces costly resize requests. Those changes address background work and resizing. There is no evidence they shrink steady-state decoder memory. A GPU process still needs system RAM when decoded textures stay on the GPU.
- **Browser and helpers** include coordination, audio and network services. Reuse one profile when appropriate. Separate private sessions and separate profiles can start additional process groups. Disable unneeded extensions and defer unused tabs. Astra now defers download tracking and releases idle observers. A fixed memory ceiling here would require deeper runtime control.

## Earlier experiments on Astra 0.1.10

The most useful experimental change on this PC was to keep D3D11 and ask V8 to favor smaller allocations. From a source checkout with the release executable in dist, try a private player in PowerShell 7.

```powershell
.\tests\try_compact_player.ps1 'https://www.twitch.tv/crittervision'
.\tests\try_compact_player.ps1 'https://www.twitch.tv/crittervision' -Default
```

Use one window at a time and close it after the comparison. The script uses a fresh temporary data directory, a private window and a process-local setting. It leaves installed preferences alone. The original 0.1.10 comparison supplied a child-only environment variable. The helper in 0.1.11 uses the integrated --compact-js launch option. [Microsoft limits browser flags to development and diagnostics](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags). A future runtime may ignore or change these switches. [V8's optimize_for_size setting](https://chromium.googlesource.com/v8/v8/+/refs/heads/main/src/flags/flag-definitions.h) trades execution speed for memory. Check responsiveness, CPU and frame drops as well as RAM.

### Isolated Windows desktop comparisons

These are short observations of the actual Astra release on a Radeon RX 9070 XT. The tests used temporary regular profiles, the official lightweight player, a common viewport and three seconds of whole-job sampling. The active video dimensions were the same at both endpoints for every row. RAM is median private working set. CPU is the whole-job median percentage normalized across logical CPUs. Each row had advancing playback and zero new frame drops during the interval.

| Site | Setting requested | Private RAM (MiB) | CPU | Frames advanced |
|---|---|---:|---:|---:|
| YouTube 720p | Default | 218.3 | 1.56% | 86 |
| YouTube 720p | Compact JS | 195.2 | 1.56% | 86 |
| YouTube 720p | Vulkan | 218.6 | 1.85% | 85 |
| Twitch 1080p | Default | 361.0 | 0.78% | 106 |
| Twitch 1080p | Compact JS | 268.2 | 1.07% | 108 |
| Twitch 1080p | Vulkan | 363.4 | 2.93% | 110 |
| Twitch 1080p | 24 MiB MSE video limit | 355.2 | 0.49% | 109 |

The matched Twitch default and compact runs waited 12 seconds for adaptive quality. Earlier pairs switched from 360p to 1080p during sampling, measuring 366.5–371.0 MiB normally and 323.5–324.1 MiB with the V8 option. Savings vary by timing. The Twitch Vulkan and buffer experiments settled for six seconds. YouTube used six seconds for the two D3D11 runs and ten for Vulkan after a timeout. No timed-out or paused sample is counted. The [MSE switch](https://chromium.googlesource.com/chromium/src/+/refs/heads/main/media/base/media_switches.cc) requests a video buffer ceiling. The runtime did not confirm it took effect. A ceiling cannot release bytes that were never allocated. A smaller buffer can also increase stalls. These trials establish neither sustained savings nor a guaranteed limit.

### Vulkan graphics versus Vulkan Video

The [ANGLE graphics option](https://chromium.googlesource.com/angle/angle/+/ffb71dc28f9987650d79769f4f52fcefa42afd48/doc/DebuggingTips.md) produced an AMD Vulkan 1.4.367 WebGL renderer. The live codec counter dropped to zero under Vulkan. The test did not identify the decoder of each cross-origin stream. A controlled test with the same synthetic 1080p60 AV1 MP4 in a top-level page distinguished the paths directly.

| Graphics renderer | Observed decoder | Private RAM | Dedicated GPU memory | CPU |
|---|---|---:|---:|---:|
| D3D11 | D3D11VideoDecoder | 115.7 MiB | 131.4 MiB | 0.54% |
| Vulkan | Dav1dVideoDecoder, software | 175.0 MiB | 19.4 MiB | 2.83% |

In a separate native FFmpeg 9.0 test, the driver advertised [Vulkan Video AV1 support](https://docs.vulkan.org/refpages/latest/refpages/source/VK_KHR_video_decode_av1.html). Initialization succeeded, but allocating the first output frame returned VK_ERROR_OUT_OF_DEVICE_MEMORY. D3D11VA decoded all 180 frames of that short clip. The error alone cannot distinguish a driver or interoperability issue from memory exhaustion. No system or driver changes were applied.

Astra's Win32 tests can run on a separate Windows desktop without switching the user's desktop. They still create windows and require a desktop session. A separate headless Edge control decoded the generated video and advanced 61 non-dropped frames in about one second. It exercises Edge only. Use a visible display for final presentation, overlay and visual fidelity checks.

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

## Lightweight playback and further reductions

Astra 0.1.10 adds a separate player mode. Use **Ctrl+Shift+K** on an eligible page, or launch with --lightweight-player and the video URL. The new controller starts with a local document containing a single [YouTube embed](https://developers.google.com/youtube/terms/required-minimum-functionality) or [Twitch iframe](https://dev.twitch.tv/docs/embed/video-and-clips/). The app supplies its own origin. No video passes through a Rust proxy. The tab keeps its identity, mute setting, group and placement. The original controller closes before the replacement is requested. This gives up that tab's Back history, including the opportunity for Chromium to [keep a prior document alive](https://developer.chrome.com/docs/lighthouse/performance/bf-cache). The reverse action opens a canonical site link and can restart the program.

Only the official player and its own dependencies run in the iframe. This omits the surrounding chat, recommendations, comments, thumbnails and live page updates. The embedded player can still load provider scripts, ads and previews. It can also choose a different codec or resolution. It uses the same profile and normal site permissions. Embedded sign-in or playback can be restricted by the provider.

Astra reports buffer duration and gaps when the player exposes them. Duration cannot identify compressed bytes, decoder surfaces or system allocations. A browser can evict old segments and the provider can choose what to append to its [Media Source buffers](https://developer.chrome.com/blog/quotaexceedederror). Forcibly deleting buffered segments from another site's player risks stalls and repeat downloads. Astra leaves those decisions to the site and WebView2. To reduce demand further, try a lower quality in the provider's own player and leave unused tabs unloaded. Keeping chat open in another tab will restore some of the page cost.

## Reproducing a short comparison

Run tests/site_efficiency.py against a public player URL with --play --inspect-gpu --seconds 3 and a fresh output directory. Repeat with --lean. Add --extra-tabs 7 to each command for a separate startup comparison with seven local feed tabs. Use identical executable hashes, check how many pages loaded, and verify that both players progressed at the same resolution and codec. Ads and adaptive renditions can invalidate a comparison. Short samples show individual sessions and cannot establish steady-state consumption or a long-term leak.

## Astra 0.1.10 live playback

Use **Tools → Lightweight player** or **Ctrl+Shift+K**. These readings compare the normal site with starting the provider player directly. Both runs used a fresh profile with Lean streaming off. The logged-out pages played for three-second sampling windows on Windows 11 with a Radeon RX 9070 XT. Measurements are medians for the whole Astra process group. MiB means 1,048,576 bytes.

| Site and mode | Video dimensions | Private RAM | Private commit | Dedicated GPU memory | Frames advanced | Extra drops |
|---|---:|---:|---:|---:|---:|---:|
| YouTube full page | 854 × 480 | 577.1 | 855.5 | 246.6 | 88 | 0 |
| YouTube lightweight | 854 × 480 | 221.4 | 426.2 | 179.2 | 87 | 0 |
| Twitch full page | 1280 × 720 | 689.2 | 1080.0 | ≥240.9 | 105 | 3 |
| Twitch lightweight | 1920 × 1080 | 367.2 | 666.5 | 200.4 | 107 | 0 |

The YouTube talk used 355.7 MiB less private RAM in the player, about 62%. The CritterVision channel used 322.0 MiB less, about 47%. Twitch selected different resolutions. The full-page Twitch GPU reading is a lower bound because some process counters were unavailable. The first full-page Twitch visit never exposed a player in time, so the table uses the successful retry.

Where did the difference come from? A separate on-demand GPU report immediately after sampling showed renderer private RAM of 410.4 versus 95.6 MiB on YouTube and 607.2 versus 231.8 MiB on Twitch. The Rust host itself used about 3 MiB in each report. Both RAM and GPU allocations fell. The main opportunity here is avoiding page work, including chat and recommendations.

The YouTube runs used a temporary loopback inspector to start paused video before sampling. A separate switch test confirmed the keyboard action, 86 advancing frames at 720p in player mode, and a return to the matching full-site address. Closing the previous controller does not guarantee immediate eviction of shared caches.

These are short observations of individual sessions. System memory use was elevated, around 84–87%. Automatic quality, ads, buffering and concurrent activity can change the numbers. The frame deltas exclude initial startup. The runs cannot establish long-term savings, the absence of leaks or a comparison against another browser.

Separate embedded-frame checks on the same executable reported D3D11VideoDecoder with direct NV12 texture binding for AV1 on YouTube at 720p and H.264 on Twitch at 1080p. These checks used a loopback inspector in disposable profiles. The normal tab-level playback report can show no decoder for a cross-origin iframe. Direct binding describes the decoder output. Later compositor copies or overlay use remain unmeasured.

## Astra 0.1.9 on YouTube and Twitch

Short Windows 11 observations on a Radeon RX 9070 XT. RAM is the median private working set of Astra and its WebView2 processes, in MiB. Dedicated VRAM is reported separately. The two Twitch readings are lower bounds because Windows returned incomplete process-level GPU counters.

| Workload | Normal RAM | Lean RAM | Normal VRAM | Lean VRAM | Artwork skipped in Lean |
|---|---:|---:|---:|---:|---:|
| YouTube 854 × 480 | 585.2 | 572.5 | 243.6 | 217.1 | 10 |
| Twitch 1280 × 720 | 617.1 | 615.1 | ≥238.2 | ≥233.7 | 0 |
| YouTube 854 × 480 plus seven local startup feeds | 693.5 | 580.2 | 318.8 | 219.6 | 9 |

The largest change was 113.3 MiB at startup. All seven feed pages confirmed loading in normal mode. Lean streaming deferred all seven. The comparison measures the cost of loading background pages and artwork together. It cannot predict usage with eight loaded sites. The single-player results show small differences and a single pair cannot establish a sustained saving.

The YouTube samples advanced by 85–86 frames with zero additional drops during each measurement interval. WebView2 reported AV1 and direct NV12 binding. In three runs the page had multiple players and only the playing group could be attributed. Twitch used H.264 through D3D11 with direct NV12 binding. The Twitch runs advanced by 104 and 103 frames and each added two dropped frames. Startup drops are excluded. The first normal Twitch visit had no top-level media and was excluded. The table uses the one successful retry.

Each fresh profile loaded the same public JSConf talk or CritterVision channel, settled for six seconds and sampled for three seconds after the mute and play checks. The app requested no quality override. A brief run cannot rule out a preview, advertisement or subsequent quality change. These results provide no matched comparison with Edge or Chrome.

## X timeline playback in 0.1.100

Lightweight X asks for asynchronous decoding on timeline photos when the site leaves decoding unspecified. Smart Autoplay waits for rapid scrolling to settle before starting a new buffer and spaces consecutive cold starts by at least 850 ms. Manual play bypasses the delay. Existing buffered ranges stay available for seeking.

A live X Home sample on the RX 9070 XT showed 175.34 MiB of private renderer RAM at the initial snapshot and 194.71 MiB later in the same instrumented run. The initial sample had 16 posts, two videos and 13.1 seconds buffered ahead of playback. The distant video had no buffered data. This run did not capture simultaneous user scrolling and playback. The separate headless fixture verified media behavior during scrolling. The 150 MiB target remains open.

For a one-shot local profile, start a fresh Astra process with ASTRA_X_MEMORY_ONCE=1 and ASTRA_X_ALLOCATIONS_ONCE=1 and redirect stdout privately. Match the X renderer PID across reports. Trace values overlap and measure allocations differently from Windows private working set. The dump itself can affect subsequent readings. ASTRA_X_ACTIVE_TRIAL=1 limits additional sampling to the first 30 seconds and reports only qualifying foreground scroll and Smart Autoplay activity on unshared renderers.

This sample used ASTRA_COMPACT_CACHE_TRIAL=1 and ASTRA_GPU_RASTER_TRIAL=1 with the compact memory policy. The latter asks the shared WebView2 environment for D3D11 and GPU rasterization for that launch. The runtime may already enable acceleration. Windows counters showed activity on the RX 9070 XT video engine for the shared GPU process. Those counters cannot isolate a single tab or prove that the trial reduced RAM.
