# Local Windows validation

## Daily compatibility suite

Run this quick check on Windows with WebView2 and a fresh output path. The manual
**Build and test Astra** workflow runs it against its own release build too.

    python -B tests/isolated_checks.py --exe target/release/astra.exe --out out/daily --seconds 25 daily

The runner uses separate non-input desktops and disposable profiles. It checks
session cookies across restart, opener callbacks for sign-in and checkout,
actual file selection and upload, middle-click links and tab closure, and mouse side buttons.
Each check has its own timeout. A timeout or failure returns a nonzero exit.
See summary.json for the binary hash and times, and the corresponding log for details.

For focused follow-up, replace daily with a suite below and use a fresh output
path. Allow up to 60 seconds per case for multi-restart and graphics fixtures.

| Suite | Coverage |
| --- | --- |
| daily-accounts | Passkey capability, password preferences, origin permissions, notifications |
| daily-tabs | Crash recovery, sleeping safeguards, history menus, mouse wheel |
| daily-content | Extension lifecycle, print to PDF, floating video and automatic floating |
| daily-display | Direct2D memory, monitor transitions and frame motion on supported hardware |

For an additional WebAuthn test, install the optional test packages
`fido2==2.3.0` and `websockets>=15,<17` in a test environment and select
`passkey_ceremony_live`. This uses a virtual platform authenticator on localhost.
It checks registration, cancellation of conditional autofill where supported,
a conditional sign-in with an optional PRF input, an explicit sign-in and stale challenge rejection.
For a headless reference, use the same test with a disposable Edge profile. This does not test physical Windows Hello.

    python -B tests/passkey_ceremony_live.py --headless-edge --exe "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" --out out/edge-passkeys

These checks do not sign in to third-party accounts, authorize payments or perform
a Windows Hello ceremony. Physical file drops, driver resets, high-refresh presentation,
multi-monitor behavior and long-session memory still require suitable hardware or
a separate desktop run.


Use an interactive Windows 11 x64 desktop. These checks open and close windows. Run one benchmark at a time and avoid other GPU-heavy jobs. Each automation uses temporary data and the supplied executable. The lifecycle and visual checks seed settings in a closed test profile. A failure can leave test files in the Windows temporary directory. Do not point an existing browser at any of the generated data.

From the repository root in PowerShell 7, build and run the unit tests with `scripts/build.ps1`. That script runs locked workspace checks with Clippy warnings denied, rustfmt, the companion tests and the release build. Use Python 3.11 or newer. The primary controlled desktop tests use Win32, local HTTP fixtures and the WebView2 runtime. Web application automation uses Python Playwright for the isolated source Chromium instance. The media diagnostics need FFmpeg with libx264 and WebSockets 15 or 16.

```powershell
python -m venv .local/automation
$py = '.\.local\automation\Scripts\python.exe'
& $py -m pip install playwright 'websockets>=15,<17'
& $py -m playwright install chromium
& $py -B -m unittest discover -s benchmarks -p "test_*.py"
& $py -B -m unittest discover -s tests -p "test_*.py"
& $py -B scripts/tracker.py --check
& $py -B scripts/notices.py --check --fetch-vendor
```

The round-trip test can use an existing Chrome for Testing binary specified by an absolute `ASTRA_TEST_CHROMIUM` path. It loads the unpacked companion in a disposable source profile. Use Playwright Chromium or a developer-controlled Chrome for Testing binary.

## Native interface review

The Windows desktop workflow accepts `focus=interface` on the current build. It checks the integrated caption, menus, gesture controls, DPI, color contrast and motion in separate Windows guests. Captures stay inside the guests.

Use a fresh output directory. The two commands below create disposable profiles and use a separate Windows desktop. Neither command sends input to other applications.

```powershell
python -B tests/surfaces_live.py --exe target/release/astra.exe --out out/review
python -B tests/caption_paint_live.py --exe target/release/astra.exe --out out/caption
```

The first check captures the actual welcome screen, new tab, menu, Tools submenu, Extensions, Bookmarks, Downloads, all six Settings pages and About. Review the light and dark captures for spacing, text clipping, and contrast. Captured pixels alone are not an interaction test.

The caption check samples the selected tab at startup, after navigation and restore, during and after a menu, and while the owner is disabled by a Bookmarks dialog and after it returns. It runs without pointer motion. Use `--visible-display` only on an unattended desktop for a separate compositor check. The capture guard requires the test app to remain visible and unobstructed. A blocked capture is inconclusive.

```powershell
python -B tests/isolated_checks.py --exe target/release/astra.exe --out out/gestures --seconds 38 titlebar tabs_live sidebar_live appearance_live
```

This checks the native caption controls, drag-to-split on both edges, Escape cancellation, reordering, tear-off, menu and keyboard alternatives, sidebar persistence, theme changes and resize behavior.

## Short feature checks

The native tools check stays on loopback unless you pass `--live-translation`. That flag sends the fixed English greeting “Hello” to MyMemory and checks for a Spanish translation. It never submits fixture selection text. The screen sharing check changes the policy in the disposable profile and returns it to Ask without initiating capture.

Keep the checks you need in the list below and use their default time limits. Each writes `results.json` in its output directory. They use loopback fixtures and disposable profiles. Use a Windows test machine where managed WebView2 policy permits profile isolation. The benchmark harness refuses to launch when it detects managed profile or argument overrides or cannot verify those policies.

```powershell
$exe = (Resolve-Path 'dist/astra.exe').Path
$run = Join-Path 'out' ('short-' + [guid]::NewGuid())
foreach ($case in 'reload_stop','scroll_restore','session_layout','feed_render','modern_memory','webrtc_local','audio_formats','local_suggestions','streaming_workspace','paired_volume','find_page') {
    & $py -B "tests/$case.py" --exe $exe --out "$run/$case"
    if ($LASTEXITCODE) { throw "$case failed or could not run. See $run/$case" }
}
```

| Check | Scope |
| --- | --- |
| `reload_stop` | Uses the toolbar to cancel a held response, then reloads the same URL and verifies a fresh document load. |
| `local_suggestions` | Checks Google and YouTube Tab search, domain completion, explicit Ctrl+Down open-tab ranking, history and recalled local searches through the owned dropdown and a loopback proxy. |
| `streaming_workspace` | Pairs a player with an earlier companion, restarts and verifies the selected panes, request counts and restored IDs. |
| `paired_volume` | Changes the background tab’s media volume and reads both muted media elements back. |
| `find_page` | Reads the native Find field and invokes Next and Previous using Windows UI Automation, checking the document viewport each time. This requires the English control names. |
| `scroll_restore` | Checks saved top-level scroll position after restart with the Astra session retained and a fresh WebView2 data folder. |
| `session_layout` | Restarts one window and verifies saved tab order, pins, a tab group, workspaces and loading inactive tabs on selection. |
| `feed_render` | Verifies smooth-scroll progress, appended image cards and both GIF colors in captured window pixels. The check depends on Windows capturing WebView2's composed pixels. |
| `modern_memory` | Checks that hidden fixture heartbeats and muted playback progress across **Ctrl+Shift+F8** and reads Task Manager activity. Use `ram_delta.py` below to measure memory changes. |
| `webrtc_local` | Checks synthetic peer video and data-channel replies while hidden across **Ctrl+Shift+F8**, with a quiet tab as the reclaim control. Peers use no external ICE servers or capture devices. |
| `audio_formats` | Verifies decoded AAC and Opus audio, progressing iframe video and Media Session state in muted synthetic clips. Requires FFmpeg with `libx264`, `aac`, `libvpx` and `libopus`, plus ffprobe. |

Use `--sweep` on `modern_memory.py` to recheck activity after one 15-second maintenance interval. The shorter default checks immediately after cleanup.

## Opt-in desktop verification

Dispatch the Windows desktop workflow on main with the current successful Windows build run number. It verifies the uploaded artifact and its commit before launching any application. The default jobs check foreground controls, the clipboard and an isolated Edge migration. Each job uses a disposable GitHub-hosted Windows guest.

Select `focus=rich-clipboard` to check WebView2 clipboard transfers in a disposable guest. With trusted input, a loopback page copies formatted text and a two-pixel PNG, then pastes each into a WebView2 editor. The fixture checks the plain-text representation, applied bold formatting, PNG dimensions and both pixel values. The page receives clipboard data through the trusted paste gesture.

The default Edge job verifies three regular tabs and two selected preferences in one exported window. It reports `native_edge_tab_status=not_requested`. Set `verify_edge_native=true` to add a separate guest that requires an additional stock Edge New Tab and verifies its restoration as an Astra Start tab.

Enable `verify_display` for high contrast, motion and display scaling. Enable `verify_desktop_extras` for cross-process drag and drop, Japanese input, NVDA, a temporary URL handler and a synthetic login on a loopback page. Each extra runs in a separate guest. The candidate submits the synthetic login with trusted input, accepts the WebView2 Save prompt and checks for matching autofill after a broker restart. The fixture turns saving off, verifies the existing login still works, removes saved passwords and checks that both fields stay empty after another restart. These checks must stay on the disposable runners. A missing system feature or a fixture that never reaches the intended interaction leaves that outcome unverified.

## Native Settings and toolbar checks

Use distinct empty output paths for each run. These checks use disposable profiles on private desktops. Keep generated captures and per-run output local.

```powershell
$exe = 'target/release/astra.exe'
python -B tests/surfaces_live.py --exe $exe --out out/surfaces
python -B tests/toolbar_flyout_live.py --exe $exe --out out/flyouts
python -B tests/frame_edges_live.py --exe $exe --out out/edges
python -B tests/context_live.py --exe $exe --out out/context
python -B tests/travel_history_live.py --exe $exe --out out/travel
python -B tests/isolated_checks.py --exe $exe --out out/ui --seconds 45 appearance_live performance_settings tabs_live closing origin_security_live
```

The gallery captures both themes, all 12 Settings sections, narrow and restored layouts, and the direct Settings launch. The Appearance run checks accent selection, the wallpaper preview and the saved result after a restart. The toolbar check samples window bounds, opacity, hit regions and dismissal with Windows motion preferences intact. The frame check inspects the owned window edges in regular and private sessions.

## Native WebRust2 MSE playback in Astra 0.1.23

Install the [matching MSE release](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.8) beside the exact Astra executable. Use only public content in this experimental, unsandboxed host. Run the two network checks separately and use fresh output directories. A private desktop isolates window input. It leaves the real graphics and media paths active.

~~~powershell
$app = (Resolve-Path .\dist\astra.exe).Path
$hostExe = (Resolve-Path .\dist\WebRust2\mse\webrust2-mse.exe).Path
python -B tests/webrust2_routes.py --engine mse --exe $app --usage-title --playback
python -B tests/isolated_checks.py --exe $app --out out/switch-check --seconds 24 unload_live servo_switch_live
python -B tests/native_streaming.py --exe $hostExe --lightweight --startup-gc --compact-cache --d3d11-interop --require-d3d11-decode --url 'https://www.youtube.com/watch?v=8aGhZQkoFbQ' --out out/mse-youtube
python -B tests/native_streaming.py --exe $hostExe --lightweight --startup-gc --compact-cache --d3d11-interop --require-d3d11-decode --url 'https://www.twitch.tv/crittervision' --out out/mse-twitch
~~~

Use FFmpeg with libx264 for `--playback`. The test appends generated fragmented media through a SourceBuffer and checks advancing video with the live image and child-process policies in force. The direct route also checks the host digest, a silent loopback document's MediaSource capabilities, process and module provenance, F8 counter display and clean exit. The menu check establishes that the original WebView2 group exits while Astra and Servo stay open on loopback content. The menu check also reads the native Task Manager row after unloading the source and checks that closing the player removes the row. The separate network checks require video and D3D11 progress. Compare --stream-uncached and --no-stream-uncached with otherwise identical settings. An ad, access prompt or missing sample can prevent a valid result. Use --memory only for a separate diagnostic run because observation changes the workload. For a compositor check with generated color fixtures, see [the native tests](https://github.com/FahadArfin/WebRust2/tree/mse-v0.1.8/mse/tests).

## Isolated Windows integration checks

The short local checks below use a disposable profile. The address check uses search selection only and never touches the clipboard. The optional standalone clipboard check requires a new noninteractive window station and fails closed if Windows cannot create one. The HTTPS check uses a loopback proxy and an untrusted test certificate without changing the system trust store.

~~~powershell
python -B tests/isolated_checks.py --exe $app --out out/local-navigation --seconds 20 address_ops_live secure_navigation_live video_link_live
python -B tests/isolated_checks.py --exe $app --out out/activity --seconds 20 feed_pacing_live chat_connection_live
~~~

The separate pressure_live case needs --seconds 90 for the real minimum idle delay and sweep. It lowers the disposable profile's commit target without creating system memory pressure.

Use tests/isolated_checks.py --help for the current cases. Each runs on a separate non-input desktop with a job lifetime bound. Use an unused output directory. For example, one native-controller check is

~~~powershell
python -B tests/isolated_checks.py --exe $app --out out/pip-check --seconds 20 pip_live
~~~

The local migration case generates its own source exports. The recovery case interrupts only its own disposable Astra job. The engine case observes an actual idle period and needs a deadline of at least 35 seconds. The publisher extension checker is separate. Inspect its source pins, license and permissions before explicitly enabling any installation. The tests do not verify account logins or an extension's external service.

## Experimental Servo checks

Install [WebRust2 0.1.0](https://github.com/FahadArfin/WebRust2/releases/tag/v0.1.0) next to the exact astra.exe you are testing. Follow the setup in README.md. Use an unused output directory and one public HTTPS URL accepted by the public media harness or a numeric loopback page.

~~~powershell
python -B tests/webrust2.py --exe dist/astra.exe --url 'https://www.twitch.tv/crittervision' --out out/servo-twitch
~~~

The harness uses a separate Windows desktop. It verifies the job membership and direct parent chain, waits for an owned Servo window, samples the full job including any verified Windows console host and attempts a screenshot. To test a generated silent MP4 or WebM on a local fixture, replace --url and its value with `--clip path/to/clip.mp4`. The report records layout, media capabilities, playback position and errors. A working window or a lower RAM reading does not establish playback. Read the report and inspect the capture before interpreting the numbers.

## Local playback and feed restoration

Use a generated silent H.264 MP4 for the two-window check. Both commands run on an isolated Windows desktop with disposable profiles.

~~~powershell
python -B tests/global_pause.py --exe dist/astra.exe --clip test.mp4 --out out/pause.json
python -B tests/scroll_restore.py --exe dist/astra.exe --isolated-desktop --reflow --out out/regrowth
~~~

The media check requires two actively playing, muted videos in separate windows and a pause event from each after using the global menu. The feed check saves a vertical offset, restarts with a fresh WebView2 directory, then grows, collapses and regrows the document without issuing scroll commands on the restored page.

To check playback while moving an Astra window between two extended Windows displays, run the following command with FFmpeg and libx264 available. It uses a private desktop and generates a silent 1080p60 clip. It checks the same video document on both screens and after returning, including the frame callbacks, playback position and window bounds. These checks cannot measure physical scanout.

~~~powershell
python -B tests/video_monitor_move.py --exe dist/astra.exe --out out/monitor-move
~~~

To exercise a real WebGL2 game in a second Astra window while video plays, use a desktop at least 1400 × 700 pixels. The check uses the generated clip, the local Night Rail game and trusted arrow keys delivered only to the owned game WebView. It observes game input, score, frame progress and simultaneous D3D11 video decoding. It does not launch or measure a third-party game.

~~~powershell
python -B tests/video_game_live.py --exe dist/astra.exe --out out/video-game
~~~

## WebRust2 video measurements

Run on Windows in separate output directories, one player at a time. Use the regular lightweight control for comparison, then the equivalent --webrust2-player URL with default JavaScript, --compact-js or --memory-saver. The latter two request experimental V8 settings. Check renderer switch counts separately from frame and memory measurements. The standalone command requires the independent WebRust2 Player build, not the Servo launcher.

~~~powershell
python -B tests/site_efficiency.py --exe dist/astra.exe --url https://www.twitch.tv/crittervision --webrust2-player --memory-saver --inspect-gpu --settle 12 --seconds 3 --out out/twitch-saver
python -B tests/webrust2_standalone.py --exe dist/WebRust2/webrust2-player.exe --url https://www.twitch.tv/crittervision --settle 12 --seconds 3 --out out/standalone-twitch
~~~

## SponsorBlock playback

Use the two local cases for manual and automatic seeking with a generated H.264 fixture. The second serves the player in a real loopback iframe. Both use the production seek script.

~~~powershell
python -B tests/sponsorblock_fixture_live.py --exe dist/astra.exe --out out/segments-watch
python -B tests/sponsorblock_fixture_live.py --exe dist/astra.exe --out out/segments-frame --lightweight
~~~

For a public check, choose a public recording with a distinct Sponsor segment at least ten seconds long. The command contacts YouTube and shares a four-character hash prefix with SponsorBlock after testing the decline and consent prompts in a disposable profile. It starts the muted recording through its visible Play control, pauses and resumes that recording, and observes the time after native panel commands. An unavailable recording, sign-in gate or unfinished ad can leave this check inconclusive.

~~~powershell
python -B tests/sponsorblock_live.py --exe dist/astra.exe --out out/segments-public --video-id $publicId --direct-lightweight --verify-auto --allow-public-lookup
~~~

## Optional public media sampling

For an off-screen Astra run on Windows, use --isolated-desktop. A worker thread creates a temporary desktop, starts its own benchmark job there and restores its original desktop during cleanup. It never switches the interactive desktop. Use the same mode for each side of a comparison. The controlled clip test requires FFmpeg with av1_amf and ffprobe. The optional separate headless Edge smoke check uses Playwright and installed Edge.

```powershell
python -B tests/graphics_paths.py --exe dist/astra.exe --out out/graphics-paths --headless-edge
python -B tests/site_efficiency.py --exe dist/astra.exe --url 'https://www.twitch.tv/crittervision' --player --isolated-desktop --inspect-gpu --settle 12 --seconds 3 --compact-js --out out/compact-twitch
python -B tests/site_efficiency.py --exe dist/astra.exe --url 'https://www.youtube.com/watch?v=8aGhZQkoFbQ' --test-talk --inspect-gpu --seconds 3 --compact-js --out out/compact-youtube
```

Run `python -B tests/compact_preference.py --exe dist/astra.exe` to toggle the actual Tools item on a fresh isolated desktop, restart twice and check the renderer switch against a loopback page. For each control, omit --compact-js and use a new output folder. With --inspect-gpu the harness counts readable renderer command lines carrying the V8 size switch in the disposable job after sampling. It saves counts only. A missing result means that this check was inconclusive. The separate --experiment options compact-js, vulkan and small-buffer set child-only environment overrides and cannot be combined with the integrated switch or debugging options. The --test-talk path targets only the specified public talk after checking the player identity and mute state. Check resolution, player progress and the ANGLE renderer before interpreting RAM. The loopback clip check reports the decoder separately.

`site_efficiency.py` takes a direct public YouTube or Twitch HTTPS link without extra parameters. Use a silent test video or stream you control. The script samples the whole Astra job for five seconds per interval by default. `--play` opts into a native playback request after tab mute is verified. Sign-in and consent prompts remain untouched. Use --lean for the opt-in streaming policy and --extra-tabs 7 for an eight-tab startup with seven loopback feeds. Compare the loaded count separately from memory. Deferred tabs do no page work until activated. Compare a direct YouTube watch URL or Twitch channel with --player to load only the official player. Use --switch to verify Ctrl+Shift+K and the two owned confirmations in a disposable profile. That extra run includes a full page before playback, so measure direct launches separately. The optional --click-play uses Playwright and a temporary local debugging port to activate the requested paused YouTube video in its disposable profile. The --frame-decoder option separately checks the direct embedded frame after sampling and records only decoder details. Both inspection options require Playwright. Never point these tools at a personal browser profile.

```powershell
$url = Read-Host 'Enter the direct public URL for your silent test media'
& $py -B tests/site_efficiency.py --exe $exe --url $url --out "$run/site" --play
```

Add `--split` to measure playback beside a loopback document with both panes visible. Use `--scroll-split` for an animated article feed in the second pane with scrolling verified through viewport reports. Add `--background` to sample after switching tabs and requesting **Free memory now**, then return to the player. Add `--inspect-gpu` to capture the native GPU dialog outside the sample intervals. Use the same URL and options and a new output directory for each build. Check `report.json` for valid sample counts and playback status. Playback can be inconclusive even when collection succeeds. Progress between endpoints may include an ad, a preview or an interruption. GPU counters depend on Windows and the driver.

## Release checks

The package test confirms there is no conflicting Astra install or running Astra process first. It uses per-user installation and uninstallation with a disposable destination and temporary Start menu and uninstall registration. It preserves a test marker during removal, verifies checksums and exercises the installed and extracted copies with the smoke harness.

```powershell
$exe = (Resolve-Path 'dist/astra.exe').Path
$run = Join-Path 'out' ('check-' + [guid]::NewGuid())
foreach ($test in 'blank_privacy','native_tools','keyboard_nav','quick_sleep','zoom_live','notifications','auto_float','site_cookies','media_controls','content_filter','image_zoom','performance_settings','features') {
    & $py -B "tests/$test.py" --exe $exe --out "$run/$test"
    if ($LASTEXITCODE) { throw "Failed $test" }
}
.\tests\package.ps1 -DistDir dist -OutputRoot $run
& $py -B tests/portable_launcher.py --zip dist/Astra-Browser-0.1.6-win-x64-portable.zip --out "$run/launcher"
foreach ($name in 'smoke','features','tabflows','titlebar','visual','wizard','roundtrip','private','closing','lifecycle','performance_settings','capabilities','transfers') {
    & $py -B "tests/$name.py" --exe $exe --out "$run/$name"
    if ($LASTEXITCODE) { throw "Failed $name" }
}
& $py -B tests/decoder.py --exe $exe --out "$run/decoder" --runs 3
& $py -B tests/multitask.py --exe $exe --out "$run/multitask" --runs 3
& $py -B tests/video_switch.py --exe $exe --out "$run/transitions"
& $py -B tests/video_switch.py --exe $exe --out "$run/hold" --hold-fullscreen
```

- **Smoke** tests forced interruption and restoration of two windows. **Features** opens native controls and checks rendered zoom. Print preview submits no job. **Tabflows** uses ten named pages, a cacheable asset, native pointer input and menu selection.
- **Roundtrip** labels a source profile, selects one Chromium window, exports through the companion and imports the byte-identical JSON into Astra. **Wizard** separately imports a synthetic 100-tab fixture, checks recovery and rolls back. **Private** checks two ordinary and two private sessions. **Closing** cancels an edited form close before accepting it.
- **Visual** records dark, light, narrow, vertical and split layouts. Inspect screenshots manually. Fixed hit points assume the tested 100% scaling. **Lifecycle** observes an 80-second quiet period and records the tab strip before and after wake.
- **Capabilities** checks rendered WebGL pixels, a WebGPU compute operation, a local WebRTC data channel and other browser platform features. **Transfers** serves an inline PDF and accepts only a test upload to loopback.
- **Video switch** checks window bounds on F11, playback progression at 1080p60 and 1440p60, a local file change and a seek. The control leaves the window fullscreen after the seek. The optional `--codec av1` variant requires AMD AMF and ffprobe. Adding `--unoccluded` requests and verifies centered topmost placement. Check the transition and interval frame counts, since continued playback alone allows drops.
- **Decoder** observes the engine's media events using a temporary debugging endpoint confined to a benchmark job. **Multitask** synchronizes two visible web panes. [Playback](../docs/playback-check.md) also records known hidden-playback failures.
- [Public website checks](../docs/website-tests.md) are separate. These visit external pages and can encounter access challenges or consent steps. Never automate a sign-in or interfere with a personal browser for these checks.
- See the [benchmark manual](../benchmarks/README.md) for process-tree accounting, event verification, comparison requirements and long runs. Publishing raw diagnostics requires review for local path or private session data.

## Decoder comparison

Use the same isolated Windows environment with FFmpeg and ffprobe on PATH. The fixture generator needs the AMD AMF encoders for AV1, H.264 and HEVC and libvpx-vp9 for VP9. The shipping browser has no AMD-specific dependency. The comparison creates silent temporary clips and checks the encoded streams before playback.

```powershell
& $py -B tests/codec_comparison.py --exe $exe --out "$run/paired" --runs 4 --height 2160 --codecs av1 vp9 h264 --paired
& $py -B tests/codec_comparison.py --exe $exe --out "$run/four-codecs" --runs 3 --height 2160
```

The paired option alternates order and asks only the control job to disable hardware video decode. Verify the reported decoder, platform flag, counters and playback statistics. A missing GPU counter cannot prove software decoding. The second command includes HEVC. On the test PC the HEVC platform path failed the strict D3D11 name check, so that invocation returned 1 and retained its observations. See [GPU playback](../GPU_VIDEO.md) for details.

## Short memory and GPU checks

The following commands launch one disposable profile at a time. The comparison loads nine static articles in each build, waits in the baseline, and sends **Ctrl+Shift+F8** in the candidate. It checks every restored article with a new server title. The peak is the largest sampled value in each three-reading window. This does not measure the peak between samples.

~~~powershell
python -B tests/ram_delta.py --baseline dist/astra-0.1.4.exe --exe dist/astra.exe --out out/ram-delta
python -B tests/ram_report.py out/ram-delta
foreach ($case in 'navigation_buttons','tab_cleanup','mute_actions','restore_state','lazy_memory','reclaim_guards','reclaim_history','reclaim_split','task_actions','gpu_memory','tab_memory','performance_settings','quick_sleep') {
    python -B "tests/$case.py" --exe dist/astra.exe --out "out/$case"
    if ($LASTEXITCODE) { throw "$case failed" }
}
cargo test --locked -p engine live_thumbnail -- --ignored --nocapture
~~~

Run `python -B tests/preview_hover.py --exe dist/astra.exe --out out/preview-menu --menu` for the native **Show preview** command. It waits for an image on the same card, checks colors and dimensions, then disables previews and verifies suppression. The separate hover test uses the actual pointer position. Run `python -B tests/preview_hover.py --exe dist/astra.exe --out out/preview-hover` on an interactive desktop with a stationary pointer over clear space. The test places its own frame under the pointer. It checks the real popup pixels and the disabled setting. The live AV1 media test requires FFmpeg with an available AMF encoder and readable Windows GPU memory counters on the test hardware.

## Additional recovery and transfer checks

Run `python -B tests/renderer_recovery.py --exe dist/astra.exe --out out/renderer-check` to stop the single verified renderer of the disposable fixture. The test checks the job and profile, the surviving browser window, its error state, and a fresh page after F5. It reports unsupported when ownership cannot be established.

The transfers test defaults to upload and inline PDF only. Add `--test-local-download` to try an inert, random-name text attachment in the normal local Downloads folder. This check excludes redirected and cloud-managed folders and removes only the file with the expected identity and content. A skipped check is distinct from a pass.
