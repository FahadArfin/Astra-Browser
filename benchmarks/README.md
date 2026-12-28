# Windows browser benchmarks

Run the harness from a signed-in Windows desktop with Python 3.10 or newer. Build Astra in release mode and use the installed release channels of the comparison browsers. The default matrix runs `empty` and `ten-mixed` three times each across Astra, Edge, Chrome, Firefox, and Brave. The inventory shows which executables are available before any browser opens.

```powershell
cargo build --release -p astra --locked
python benchmarks/runner.py --inventory
python benchmarks/runner.py --out out/benchmarks/release-baseline
```

Use a new output directory on each invocation. `--astra`, `--edge`, `--chrome`, `--firefox`, and `--brave` accept explicit executable paths. `--browsers` and `--scenarios` select a subset. `--list` prints all workload names and their default measurement durations. Add `--smoke` to verify a setup with one run. The report requires at least three successful comparable runs before it includes a browser series.

```powershell
python benchmarks/runner.py --browsers Astra Edge Chrome Firefox `
  --scenarios empty search ten-mixed thirty-mixed fifty-tabs cold-start warm-start session-restore `
  --out out/benchmarks/controlled-release
```

Protocol-driven workloads need `websockets` 15 or 16. Chromium profiles expose CDP and Firefox profiles expose WebDriver BiDi. Astra tab shortcuts go to its owned native windows. Its media and social checks use the test WebView2 process's CDP endpoint. The harness verifies that each debugging listener is a loopback TCP socket owned by that benchmark's Job Object before connecting. [Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/), [Firefox WebDriver BiDi connection](https://developer.mozilla.org/en-US/docs/Web/WebDriver/How_to/Create_BiDi_connection), [WebView2 debugging environment](https://learn.microsoft.com/en-us/microsoft-edge/webview2/how-to/debug-visual-studio-code).

```powershell
python -m pip install "websockets>=15,<17"
```

## Workloads

| Scenario | Workload and verification |
| --- | --- |
| `empty` | One inert local blank document with a load beacon, so every browser initializes its web runtime. Each sample must confirm the blank fixture title in the sole visible browser frame owned by the benchmark. |
| `search` | One loopback search results tab with a fixed query and six preloaded results. Captures the idle results view and checks that the owned window keeps the tab selected. |
| `five-social` | Five explicit public social pages with repeated tab selection and scrolling. |
| `ten-mixed` | Ten deterministic feed, documentation, store, and news pages. Every tab must report loading. The selected page must report a visible frame and repeated scrolling during measurement. |
| `ten-idle` | The same ten documents, fully loaded and sampled with scripted scrolling disabled. |
| `thirty-mixed`, `fifty-tabs` | Thirty or fifty loaded mixed fixture tabs. |
| `hundred-restored`, `session-restore` | Seed and close a disposable profile with 100 or 10 fixture tabs. Relaunch, verify the previously visible tab and logical tab inventory, and count loaded tabs separately. |
| `twitch-live`, `kick-live` | Explicit public livestream URLs, with playback progression, a live timeline, and the requested resolution verified where exposed. |
| `youtube-1440p60`, `youtube-4k60` | Explicit public video URL. Requires video dimensions of 2,560 × 1,440 or 3,840 × 2,160 respectively, with at least two presented frame-rate samples and a median of at least 55 frames per second. |
| `live-plus-social` | Twitch with active scrolling across five social pages. |
| `simultaneous-streams` | Twitch and Kick in separate tabs. Both live players must advance their media clocks and show non-dropped frame progress across at least one shared interval between two measurement samples. |
| `idle-30m` | Ten loaded fixture tabs sampled for thirty minutes. |
| `endurance` | One hour of fixture scrolling and repeated tab selection. |
| `tab-churn` | Repeatedly open and load a fixture in a new tab, then close it. Astra verifies selection of the new fixture and return to the original tab. Other browsers verify that the new target disappears and the original target remains. |
| `memory-recovery` | Verify that each of five fixtures reports its retained 32 MiB JavaScript allocation after touching its pages. Close the five tabs, verify the remaining tab, and compare the last three whole-job private working-set samples from each phase. |
| `cold-start`, `warm-start` | First launch of a new profile, or relaunch with the same disposable profile, origin, and page seeded and stored through a clean exit. The OS file cache remains in its current state. |
| `fullscreen` | Verify at least two complete cycles. Each entry must match the owned window's monitor bounds. Each exit must restore the original native window bounds. |

Use `--social-url` five times for public test pages. Use `--twitch-url`, `--kick-url`, and `--youtube-url` for authorized test content on those services. Network workloads use exact navigated URLs for page and video target checks. Redirects, playback in inaccessible frames, lease expiry, sign-in prompts, autoplay blocks, or missing resolution and live timeline evidence can make a run incomplete. Twitch and Kick default to a required 1,920 × 1,080 resolution and accept `--stream-resolution WIDTHxHEIGHT`. The YouTube scenario specifies the dimensions the harness must observe. YouTube selects the stream quality. The measured rate comes from video frame callbacks and reflects presentation cadence. Keep test media, player options, and any site-specific ad treatment consistent across runs.

For `kick-live`, supply a signed-out public channel page. The probe observes the site's normal startup, video dimensions, live timeline, media clock and non-dropped frames for the same visible video element and source. At least two advancing intervals must include complete Job Object private working-set and private commit readings. A prompt that prevents playback leaves the trial incomplete. A 12-second trial with one-second sampling gives a short observation. Set the requested resolution to match the test condition.

For `live-plus-social`, supply a Twitch URL distinct from all five social URLs. The runner starts on the first social tab and cycles through the five pages in the supplied order. Each operation verifies movement in the named tab's visible top-level document. The manifest records the page's position in the supplied list and the number of pixels moved. Runs without a verified scroll on every page are incomplete.

`--all` includes the thirty-minute and one-hour workloads for every repetition and browser. Use `--timeout` to allow more time for 100-tab setup. `--seconds` allows shorter observations and produces a distinct condition ID. A shortened idle or endurance run remains incomplete for the specified duration.

## Isolation and reproducibility

- The harness creates a distinct temporary profile per run. The session restore and warm startup cases reuse that profile for their seed and measured launch. Astra receives `--data-dir`, Firefox receives `-profile`, and Chromium browsers receive `--user-data-dir`. The harness checks for managed Chromium policies that can override profile or cache paths. [Edge UserDataDir policy](https://learn.microsoft.com/en-us/deployedge/microsoft-edge-policies/userdatadir).
- Each browser begins suspended and enters a kill-on-close Job Object before its threads resume. Every sample uses that job's live PID list, including renderers, GPU processes, and other in-job helpers. System services and pre-existing browser processes remain outside the measured tree. The harness requests a clean close from owned windows and waits on process handles before removing its verified temporary directory. A directory still locked after retries is recorded in `manifest.json`.
- The harness verifies outer window dimensions at 1,280 × 800 physical pixels. Browser chrome and the resulting content area can differ by product. `--unoccluded` centers the owned frame in the primary display work area and keeps it above other windows without activating it. Topmost placement has a separate comparison condition. Browser and GPU acceleration settings use their native defaults. Disposable profiles contain no user add-ons, and the Chromium launches disable extensions. Built-in tracking, content protections, and service-specific ads can differ by product.
- Loopback fixtures use one origin within an invocation with distinct per-run paths. Fresh-profile, warm-profile, and restored-session results have distinct condition IDs. The condition records foreground or background window ownership, the fixture selected in the owned frame's native title, and whether that fixture also reported a visible frame. A change in foreground ownership during sampling makes the run incomplete. The active fixture reports actual scroll movement during the measurement. Idle fixtures do not scroll. The manifest records host hardware and versions, foreground sample counts, actual window bounds, and background browser or development process counts.
- The measured footprint of an eager fixture workload requires a load beacon from every supplied page. Session restore has a separate contract. It permits lazy background loading and records the verified session tab count and the number of unique fixture pages that reported a load by the start and the final sample. A change in that count makes the footprint run incomplete. Astra's disposable session database supplies its logical tab inventory.

For `ten-mixed`, the manifest records each scrolling fixture's beacon count and longest interval between measurement boundaries or scroll receipts. A comparable run requires at least two scroll beacons from the originally selected fixture, no scroll beacons from other fixtures, and a longest interval of at most two seconds. The condition ID includes this scroll rule.

## Metrics and output

| File | Contents |
| --- | --- |
| `manifest.json` | Browser builds and paths, machine and driver information, condition recipes, run outcomes, background workload snapshots, and cleanup status. |
| `raw_samples.csv` | Timestamped readings by browser, workload, phase, run, and Job Object PID set. A blank represents an unavailable measurement. |
| `run_metrics.csv` | Per-run medians and observed peaks with units and status. |
| `summary.csv`, `report.html` | Median of comparable run medians, highest observed run peak, and charts. |

CPU time comes from Job Object totals, including owned processes that exit between samples. CPU percentage divides by the machine's logical CPU count. The manifest separates process identity and job membership from the sampled performance values. Private working set and private commit sum nonshared process quantities. The memory sampler confirms job membership on each process handle because a PID may be reused after it appears in the job list. Windows process counters lack a unique physical total for shared-plus-private process-tree pages, so `unique_tree_ws_bytes` is blank. `unique_tree_ws_lower_bound_bytes` sums the private resident pages that could be read. Use `private_ws_processes_sampled` and `process_count` to check coverage. A process exit can still leave a private-memory sample blank when whole-job coverage is incomplete. Private working-set and private-commit medians and peaks qualify for comparison only when every measurement sample covers the whole job. A partial metric remains in the CSV with its observed values and coverage count. A working-set growth estimate also requires a complete working-set timeline.

GPU engine rates are the busiest observed owned engine, with dedicated decoder and combined video codec engines reported separately. Where the driver exposes a combined engine, its utilization alone cannot identify the decoder path. Exact attributed GPU-memory readings require unambiguous ownership. Lower-bound GPU memory uses the largest owned allocation row where Windows can attribute one allocation to multiple processes. [Windows GPU counters](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/).

Startup begins when the runner starts the browser process. The first visible native window sets `startup_window_ms`. Cold and warm runs also report `startup_first_frame_ms` when the selected fixture supplies a frame beacon by sampling start and the native title matches. Session and tab switch timings include visible-frame beacon delivery over loopback. The separate lifecycle check measures sleeping-tab restoration only after a verified suspension.

Fixture page-load times use `PerformanceNavigationTiming.loadEventEnd`. The manifest records timing coverage under `fixture_page_load_timing`. A missing timing for any completed fixture prevents aggregation. On restore, the sample covers only tabs that loaded before measurement began. This harness reports no page-load time for public pages and streams. Fullscreen timing starts at dispatch and ends at native bounds confirmation. The manifest records complete cycles and monitor dimensions. Different input and protocol paths can affect timings.

Video pacing uses the expected display times reported by the page's video-frame callbacks. Each poll reads up to 240 fresh callbacks after startup and settling. The runner calculates a separate p95 from at least 14 consecutive-presentation intervals per player and reports the highest p95 when every target qualifies. It records the number of qualifying samples in the manifest. Callback gaps that skip presentation counters do not supply individual frame intervals. The separate presentation rate uses the callback counter delta, and dropped frames use the video element's playback quality counters. Monitor scanout requires a display-level measurement. Media condition recipes keep these samples separate from legacy rolling-history results.

`video_buffer_ahead_seconds` records the smallest contiguous buffer ahead of the playhead across the tracked video tabs at each sample. A gap at the playhead yields zero even if a later range is buffered. `video_waiting_for_data_tabs` counts those tabs with an unpaused, non-seeking video below `HAVE_FUTURE_DATA` at the sample instant. Short rebuffering between samples can be missed. The two readings are blank when any tracked tab lacks an eligible observation for that metric.

`ok` indicates a verified workload. Incomplete and unsupported measurements remain visible in the CSV and are excluded from the comparable charts. The harness can verify the controlled pages and their timing, process ownership and counters, and eligible DOM playback. Broader website compatibility, a specific video decoder path, and the engineering targets require workload-specific evidence.

```powershell
python benchmarks/charts.py out/benchmarks/release-baseline/run_metrics.csv `
  --output out/benchmarks/release-baseline/report.html `
  --summary out/benchmarks/release-baseline/summary.csv
```

## Astra release regression check

Run the same workload for each Astra build in a fresh output directory. Use the same host, WebView2 runtime, window state and background load. Choose the full condition ID from `run_metrics.csv` and a release budget for one lower-is-better metric. This example allows a 4 MiB increase in median private working set across successful runs.

```powershell
python -B benchmarks/regression.py out/benchmarks/baseline out/benchmarks/candidate `
  --scenario ten-mixed --condition $conditionId --metric private_ws_bytes `
  --unit bytes --max-increase 4194304
```

The check requires independent completed batches, matching recorded host and workload conditions, and at least three valid runs per build for the exact metric and unit. It compares the median of run medians. Exit codes are `0` within budget, `1` over budget and `2` for inconclusive input. Use separate checks for each intended metric and condition. The manifests do not establish equality of runtime versions or background activity. Verify these conditions before the runs.

## Single-run timelines and GPU comparison

To inspect individual runs, including those excluded from comparisons, render each trial as a timeline using its raw readings and manifest. The timeline includes time-quartile medians and sample tables. To compare hardware and software decoding, first run the four paired trials for each of the three codecs described in [the media test instructions](../tests/README.md).

```powershell
python -B benchmarks/timeline.py out/benchmarks/release-duration
python -B benchmarks/codec_report.py docs/results/release/paired/results.json --output out/codec-report.html
```

Both reports run offline. In the [packaged build's GPU report](../docs/results/release/paired/report.html) use the codec selector or its arrow keys. With JavaScript disabled the report shows all three codecs in sequence.

See [the paired Direct3D playback check](PLAYBACK-CONTENTION.md) for a bounded offscreen render workload beside an isolated 1080p60 clip.

## Endurance switch evidence

The Astra endurance driver checks the current native fixture caption, sends Ctrl+Tab only to the benchmark's own window, then independently checks the target caption and a rendered-frame beacon. `manifest.json` records each attempted switch with the source, target, actual selection, UTC time and frame latency. A missing frame or target leaves latency blank and marks the run incomplete. The next attempt starts from the observed selection. If the driver cannot identify the window's controlled fixture, it stops sending input. The console reports attempt and confirmation counts every twelve switches.

For a single run on each long scenario, use a fresh output directory. The `--smoke` option permits one repetition. The workload defaults still use 30 and 60 minutes respectively. Single observations do not qualify for the comparison charts.

```powershell
python -B benchmarks/runner.py --astra dist/astra.exe --browsers Astra --scenarios idle-30m endurance --smoke --runs 1 --settle 5 --interval 5 --out out/benchmarks/duration
python -B benchmarks/timeline.py out/benchmarks/duration
```
