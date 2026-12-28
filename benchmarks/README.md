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
| `empty` | One inert local blank document with a load beacon, so every browser initializes its web runtime. |
| `search` | One controlled search form fixture. |
| `five-social` | Five explicit public social pages with repeated tab selection and scrolling. |
| `ten-mixed` | Ten deterministic feed, documentation, store, and news pages with verified scrolling in the selected fixture and a load beacon from every tab. |
| `ten-idle` | The same ten documents, fully loaded and sampled with scripted scrolling disabled. |
| `thirty-mixed`, `fifty-tabs` | Thirty or fifty loaded mixed fixture tabs. |
| `hundred-restored`, `session-restore` | Seed and close a disposable profile with 100 or 10 fixture tabs. Relaunch, verify the previously visible tab and logical tab inventory, and count loaded tabs separately. |
| `twitch-live`, `kick-live` | Explicit public livestream URLs, with playback progression, a live timeline, and the requested resolution verified where exposed. |
| `youtube-4k60` | Explicit public video URL, verified at 3,840 × 2,160 with a median present rate of at least 55 frames per second. |
| `live-plus-social`, `simultaneous-streams` | Twitch with active scrolling across five social pages, or concurrent Twitch and Kick playback. |
| `idle-30m` | Ten loaded fixture tabs sampled for thirty minutes. |
| `endurance` | One hour of fixture scrolling and repeated tab selection. |
| `tab-churn` | Repeatedly open a fixture in a new tab, verify its load, and close it. |
| `memory-recovery` | Open five fixtures that each touch a 32 MiB JavaScript allocation, close them, and track private working-set recovery. |
| `cold-start`, `warm-start` | First launch of a new profile, or relaunch with the same disposable profile, origin, and page seeded and stored through a clean exit. The OS file cache remains in its current state. |
| `fullscreen` | Repeatedly enter and leave fullscreen, verifying changes in the benchmark window's native bounds. |

Use `--social-url` five times for public test pages. Use `--twitch-url`, `--kick-url`, and `--youtube-url` for authorized test content on those services. Network workloads use exact navigated URLs for page and video target checks. Redirects, playback in inaccessible frames, lease expiry, sign-in prompts, autoplay blocks, or missing resolution and live timeline evidence can make a run incomplete. Twitch and Kick default to a required 1,920 × 1,080 resolution and accept `--stream-resolution WIDTHxHEIGHT`. Keep test media, player options, and any site-specific ad treatment consistent across runs.

`--all` includes the thirty-minute and one-hour workloads for every repetition and browser. Use `--timeout` to allow more time for 100-tab setup. `--seconds` allows shorter observations and produces a distinct condition ID. A shortened idle or endurance run remains incomplete for the specified duration.

## Isolation and reproducibility

- The harness creates a distinct temporary profile per run. The session restore and warm startup cases reuse that profile for their seed and measured launch. Astra receives `--data-dir`, Firefox receives `-profile`, and Chromium browsers receive `--user-data-dir`. The harness checks for managed Chromium policies that can override profile or cache paths. [Edge UserDataDir policy](https://learn.microsoft.com/en-us/deployedge/microsoft-edge-policies/userdatadir).
- Each browser begins suspended and enters a kill-on-close Job Object before its threads resume. Every sample uses that job's live PID list, including renderers, GPU processes, and other in-job helpers. System services and pre-existing browser processes remain outside the measured tree. The harness requests a clean close from owned windows and waits on process handles before removing its verified temporary directory. A directory still locked after retries is recorded in `manifest.json`.
- The harness verifies outer window dimensions at 1,280 × 800 physical pixels. Browser chrome and the resulting content area can differ by product. `--unoccluded` centers the owned frame in the primary display work area and keeps it above other windows without activating it. Topmost placement has a separate comparison condition. Browser and GPU acceleration settings use their native defaults. Disposable profiles contain no user add-ons, and the Chromium launches disable extensions. Built-in tracking, content protections, and service-specific ads can differ by product.
- Loopback fixtures use one origin within an invocation with distinct per-run paths. Fresh-profile, warm-profile, and restored-session results have distinct condition IDs. The condition records foreground or background window ownership, the fixture selected in the owned frame's native title, and whether that fixture also reported a visible frame. A change in foreground ownership during sampling makes the run incomplete. The active fixture reports actual scroll movement during the measurement. Idle fixtures do not scroll. The manifest records host hardware and versions, foreground sample counts, actual window bounds, and background browser or development process counts.
- The measured footprint of an eager fixture workload requires a load beacon from every supplied page. Session restore has a separate contract. It permits lazy background loading and records the verified session tab count and the number of pages that completed loading before sampling. Astra's disposable session database supplies its logical tab inventory.

## Metrics and output

| File | Contents |
| --- | --- |
| `manifest.json` | Browser builds and paths, machine and driver information, condition recipes, run outcomes, background workload snapshots, and cleanup status. |
| `raw_samples.csv` | Timestamped readings by browser, workload, phase, run, and Job Object PID set. A blank represents an unavailable measurement. |
| `run_metrics.csv` | Per-run medians and observed peaks with units and status. |
| `summary.csv`, `report.html` | Median of comparable run medians, highest observed run peak, and charts. |

CPU time comes from Job Object totals, including owned processes that exit between samples. CPU percentage divides by the machine's logical CPU count. The manifest separates process identity and job membership from the sampled performance values. Private working set and private commit sum nonshared process quantities. Windows process counters lack a unique physical total for shared-plus-private process-tree pages, so `unique_tree_ws_bytes` is blank. A brief PID exit can also leave a memory sample blank when whole-tree coverage is incomplete.

GPU engine rates are the busiest observed owned engine, with dedicated decoder and combined video codec engines reported separately. Where the driver exposes a combined engine, its utilization alone cannot identify the decoder path. Exact attributed GPU-memory readings require unambiguous ownership. Lower-bound GPU memory uses the largest owned allocation row where Windows can attribute one allocation to multiple processes. [Windows GPU counters](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/).

Startup begins at the process creation call and ends when the owned main window first appears. Fixture page-load time uses `PerformanceNavigationTiming`. Session and tab switch times use the visible-frame beacon, including its loopback delivery. Fullscreen timing uses native bounds confirmation. Differences in native shortcuts and protocol activation include driver overhead. Video frame interval and dropped-frame readings come from the page's video element. A sleeping-tab restoration measurement requires verified suspension before activation, so that metric is currently unavailable.

`ok` indicates a verified workload. Incomplete and unsupported measurements remain visible in the CSV and are excluded from the comparable charts. The harness can verify the controlled pages and their timing, process ownership and counters, and eligible DOM playback. Broader website compatibility, a specific video decoder path, and the engineering targets require workload-specific evidence.

```powershell
python benchmarks/charts.py out/benchmarks/release-baseline/run_metrics.csv `
  --output out/benchmarks/release-baseline/report.html `
  --summary out/benchmarks/release-baseline/summary.csv
```

## Single-run timelines and GPU comparison

To inspect individual runs, including those excluded from comparisons, render each trial as a timeline using its raw readings and manifest. The timeline includes time-quartile medians and sample tables. To compare hardware and software decoding, first run the four paired trials for each of the three codecs described in [the media test instructions](../tests/README.md).

```powershell
python -B benchmarks/timeline.py out/benchmarks/release-duration
python -B benchmarks/codec_report.py docs/results/release/paired/results.json --output out/codec-report.html
```

Both reports run offline. In the [packaged build's GPU report](../docs/results/release/paired/report.html) use the codec selector or its arrow keys. With JavaScript disabled the report shows all three codecs in sequence.

## Endurance switch evidence

The Astra endurance driver checks the current native fixture caption, sends Ctrl+Tab only to the benchmark's own window, then independently checks the target caption and a rendered-frame beacon. `manifest.json` records each attempted switch with the source, target, actual selection, UTC time and frame latency. A missing frame or target leaves latency blank and marks the run incomplete. The next attempt starts from the observed selection. If the driver cannot identify the window's controlled fixture, it stops sending input. The console reports attempt and confirmation counts every twelve switches.

For a single run on each long scenario, use a fresh output directory. The `--smoke` option permits one repetition. The workload defaults still use 30 and 60 minutes respectively. Single observations do not qualify for the comparison charts.

```powershell
python -B benchmarks/runner.py --astra dist/astra.exe --browsers Astra --scenarios idle-30m endurance --smoke --runs 1 --settle 5 --interval 5 --out out/benchmarks/duration
python -B benchmarks/timeline.py out/benchmarks/duration
```
