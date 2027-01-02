# Astra Browser 0.1.107 user guide

Astra is a local Windows x64 browser built in Rust. Its frame, address field, tabs, start page, menus, preferences, import wizard and task manager use Win32. Microsoft Edge WebView2 Evergreen renders websites. A new empty window starts without a web renderer.

**This is an unsigned evaluation build.** Keep your current browser installed. Try Astra with a separate profile and review the [known limitations](KNOWN_LIMITATIONS.md) before entrusting important sessions to it. Read [security and privacy](SECURITY.md). WebView2 uses Microsoft Defender SmartScreen and sends required diagnostic data to Microsoft. Astra has no first-party analytics.

[Download the latest Windows release](https://github.com/FahadArfin/Astra-Browser/releases/latest) · [Privacy and security](SECURITY.md) · [Limitations](KNOWN_LIMITATIONS.md)

This guide covers Astra 0.1.107. Check the version on the release page before following the WebRust2 setup steps.

![Astra 0.1.23 on Windows with the Alpine night new tab page](https://raw.githubusercontent.com/FahadArfin/Astra-Browser/main/assets/new-tab.png)

[How Astra uses RAM and VRAM, including YouTube and Twitch measurements](https://github.com/FahadArfin/Astra-Browser/blob/main/docs/RAM-AND-VIDEO.md)

## Everyday browsing in 0.1.107

**Returning to a tab.** With tab previews enabled, Astra can show a labeled picture of an unloaded page for up to 1.5 seconds while the site reloads. Wait for the live page before interacting. The image has to match the tab and address. Private windows, sensitive pages and evicted entries use the ordinary reload path. Memory pressure can clear the cache.

**Working with several tabs.** Ctrl+click to mark tabs and Shift+click for a range. Right-click a marked tab to group, move, bookmark or close the selection. Escape clears it. Double-click an empty stretch of the horizontal tab strip to open another tab. In the group editor, choose **Save and close group** to set a group aside. Reopen it from **Tabs and workspaces → Saved tab groups**. Choose **Organize tabs by site** to review suggested groups.

**Finding things again.** Press Ctrl+Shift+B to toggle the bookmarks bar. Choose **View → Bookmarks bar** to show it only on new tabs. Drag items to reorder them and pause over a folder to open it. The Bookmarks menu also has a reading list and a session-only undo for recent deletions. Recent completed downloads support copying their paths, revealing them in Explorer and dragging files into other apps.

**Site controls.** Open **Site information → Site settings** for page zoom, autoplay, notifications, popups and fullscreen preferences. Use **Site history** to search visits to one origin. For supported players, scroll over the tab speaker to adjust volume. Automatic native playback can return to the website after a startup failure.

**Page tools.** Use the Page menu to create a local QR code, request translation of an eligible public page or save a website shortcut. Website shortcuts open the site root in a separate window with its own site data. Cross-site logins may require an ordinary tab. Right-click selected text to search or copy a link to the passage.

**Moving to another device.** Use **Encrypted sync** in a regular window to save a passphrase-protected file in a folder you share between devices. On the other device, open the file from the same menu and review the additions. Transfer includes bookmarks, folders and open web addresses, with an optional appearance change. This is a manual transfer. It excludes browsing history, credentials and login sessions. Keep the passphrase separately.

## Set up Astra

On the first launch in a new data folder, choose **Personalize Astra** or skip straight to browsing with **Start fresh**. Updating Astra with the same profile folder skips setup.

1. Name your local profile. Optionally import selected bookmarks, history or tabs from an Edge or Chrome export. Google and Microsoft sign-in open the providers’ own pages after setup. Astra does not sync data across devices.
2. Choose the browser theme, new tab background, search engine, tab layout and session restore setting.
3. Pick home shortcuts. The site icons ship with Astra. Opening a new tab makes no requests to fetch them. Change your selection later under **Settings → Appearance → New tab page → Choose home shortcuts**.
4. Choose whether to block ads or trackers. **Astra Reading Time** is an optional bundled extension. It estimates minutes for articles of at least 220 words with a heading inside an article element. It reads page content locally and has broad site access. Finish setup and review the permissions before approving installation.

For a portable upgrade, keep the original data directory. Extracting into an empty directory with no previous profile creates a new installation.

## Browse in Windows Sandbox

With Windows Sandbox already installed, run these commands in PowerShell 7 from the verified Astra installation or portable folder. This experimental route requires a compatible Windows Sandbox client and guest runtime.

~~~powershell
$configuration = & '.\Prepare Astra Sandbox.ps1'
Invoke-Item -LiteralPath $configuration
~~~

Astra and WebView2 run in a disposable Windows guest with a fresh private profile. The guest needs its own WebView2 Evergreen Runtime. Only a read-only copy of `astra.exe` is shared with the guest. The launcher requests Protected Client mode and disables host clipboard, camera, microphone, printer and GPU sharing. The guest uses software rendering. It has network access by default, including your local network. To disable guest networking, add `-Offline` to the preparation command. This requires the guest to have WebView2 Evergreen at startup.

Reuse the same configuration to start a fresh session with the same Astra build. Close Windows Sandbox to discard the profile and downloads. After the guest is closed, you can delete the configuration's parent folder to remove the staged binary. Prepare a new configuration after updating Astra. [Windows Sandbox requirements and setup](https://learn.microsoft.com/windows/security/application-security/application-isolation/windows-sandbox/windows-sandbox-install/)

## Try WebRust2 in a tab

Astra supports the existing WebRust2 MSE 0.1.8 installation in steps 1 and 2 below. It also supports an optional compact full-page host from [WebRust2 build 53271700767](https://github.com/FahadArfin/WebRust2/actions/runs/53271700767). This separate developer build uses the same runtime libraries. Install the verified 0.1.17 bundle with its installer’s `-Destination` set to a new `WebRust2\tabs` folder beside Astra. Keep the existing `WebRust2\mse` installation for standalone video players. Astra checks the host and DLL hashes before launch. If the optional folder is present but fails verification, close Astra and move that folder aside to return to 0.1.8.

Open a public HTTPS address, select the site icon beside the address, then choose **Rendering engine**. The choice applies to the exact host in this profile. Save work in other tabs on that host first.

- **Automatic** restores normal Astra routing. **WebView2** keeps sites on the regular web engine.
- **Prefer Servo** allows WebView2 if the Servo host fails to start. A blank or incompatible page can still stay open in Servo.
- **Force Servo** stops on startup failure. To switch back, use the same site icon. If a link from a WebView2 page is blocked, enter the destination in the address bar.

Docked tabs can share read-only program files in batches of up to 16. Most sites use a separate process and storage for each tab. Eligible X tabs can share a host as described below. The compact full-page host uses baseline JavaScript and WebAssembly compilers, a smaller nursery for new objects and one layout worker. Pages may use more CPU or refetch media. See the [eight-tab measurements](docs/RAM-AND-VIDEO.md) before choosing a default.

Use public test pages only. With WebRust2 0.1.16 through 0.1.19 or 0.1.22, up to eight eligible public HTTPS x.com tabs in one regular Astra process use one Internet-enabled AppContainer. Each tab has its own window and input state. The tabs share cookies, storage and a crash boundary until the last shared tab closes. Cross-origin document navigation is restricted. Use WebView2 for full browsing and sign-in. To keep separate Servo processes, set `ASTRA_SERVO_ISOLATE=1` before starting Astra. The [experimental 0.1.18 host](https://github.com/FahadArfin/WebRust2/actions/runs/53274442287) reduced dedicated GPU allocations but used more resident RAM in switching tests. For experimental sharing use [host 0.1.22](https://github.com/FahadArfin/WebRust2/actions/runs/53284066173) with ASTRA_SERVO_TAB_POOL set to both in the launch environment. Restart without that variable to disable sharing. A busy script can delay other tabs. Rapid switching may miss a repaint. Keep pooling off for daily use. Version 0.1.18 clears disposable rendering caches after 450 ms in the background. Returning to a tab may require repainting. Like 0.1.17, it skips hidden paints and reclaims startup allocations while keeping baseline JavaScript compilation enabled. The earlier 0.1.16 and 0.1.15 hosts remain supported. Version 0.1.15 runs each tab separately. Your existing cookies and logins stay in WebView2. Local processes can see the launch URL. Most query strings and all fragments are excluded. The address shown is the launch address. Astra cannot track further navigation, verify the current connection or provide normal back and forward history inside this host. Avoid sign-ins and sensitive content. Private windows use regular routing.

## Play a public stream without WebView2

**Experimental, for public test videos only.** WebRust2 MSE runs official YouTube and Twitch embeds in a separate player built with Servo and GStreamer. The standard launch uses the current Windows user token with process and image controls. Avoid private URLs, sign-ins and credentials. Your URL appears in process arguments.

1. Locate the Astra 0.1.107 installation or extract its portable ZIP into a fresh writable folder on a local drive. This version requires WebRust2 MSE 0.1.8. If you upgraded an existing installation, close Astra and the Servo player, then move the old `WebRust2\mse` folder out of that installation for rollback. The MSE installer requires that target folder to be absent.
2. Verify the MSE ZIP before extracting it. Use the installer from x64 PowerShell 7.3 or later. Pass `-AstraDirectory` with the folder containing astra.exe. The installer checks the required GStreamer packages and puts the private runtime under `WebRust2\mse`. [MSE 0.1.8 download and checksum](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.8) · [Verification and setup](https://github.com/FahadArfin/WebRust2/blob/mse-v0.1.8/mse/package/INSTALL.md)
3. From the folder containing astra.exe, run one of these commands.

~~~powershell
.\astra.exe --webrust2-mse "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
.\astra.exe --webrust2-mse "https://www.twitch.tv/crittervision"
~~~

Click Play if prompted. The command starts only the selected host and its launcher. The focused player uses compact JavaScript, D3D11 video and ANGLE composition on supported systems. The site chooses playback quality.

On compatible hardware the WebRust2 MSE 0.1.8 player samples D3D11 converter textures directly. To compare the older GPU copy path, set `$env:WEBRUST2_ANGLE_CONVERTER_SHARE = '0'` in PowerShell before launching Astra. Focused playback limits each cache to 32 MiB of completed response bodies. Eligible scripts release the extra replay buffer when a response exceeds 512 KiB. Eligible streamed media responses skip the replay buffer entirely. These limits exclude active media buffers and JavaScript.

Astra requests one shrinking JavaScript garbage collection per eligible runtime after focused playback begins. For troubleshooting, close Astra and set `$env:WEBRUST2_STARTUP_GC = '0'` in PowerShell before launching Astra from that prompt. In a standalone MSE launch, set `$env:WEBRUST2_COMPACT_CACHE = '0'` before starting `webrust2-mse.exe --lightweight` to restore standard cache admission. Astra uses the compact cache for focused MSE playback.

- **From a blank Astra window**, press **Ctrl+Shift+F9** or choose **Tools → WebRust2 · Servo MSE** and paste a public link. You can also type the link in the address bar and press the shortcut before pressing Enter. Review the proposed address. The video opens without first loading the site in a WebView2 tab.
- **On a supported YouTube or Twitch link**, right-click and choose **Open video in WebRust2**. Review the public address and confirm. This option is unavailable in a private window.
- **From an open video page**, check that the separate player works. Then choose **Tools → Unload this video tab** in Astra to release the original page. This stops playback and chat in that tab, clears its back history and retains the link. Select the tab to load the site again.
- **In the Servo player**, press **F8** to display private system RAM, private commit, dedicated VRAM and shared GPU memory for its process. The first reading can take a few seconds. Press F8 again to switch it off. See [earlier memory and graphics measurements](https://github.com/FahadArfin/Astra-Browser/blob/main/docs/RAM-AND-VIDEO.md).

### Release the browser page while the player is open

On a direct public YouTube or Twitch video or channel, **Tools → Move video to WebRust2 and unload tab** offers to open the separate default Servo MSE player and unload that tab. Use an unpinned tab in a regular window with split view and **Keep awake** off. Save any work first. If the source tab is muted in Astra, the player starts with a request to mute playback. Playback can restart and you may need to click Play. When the verified player's window comes to the front within 20 seconds, Astra checks the original tab for changes, edits, downloads and capture activity before releasing the page. A player window does not guarantee that the provider will play a given video.

The original tab keeps its link and reloads when selected. Its live chat and in-tab back history close. Use the ordinary separate-window action to keep the original page open. Use the manual **Unload this video tab** command if you want to verify playback yourself first.

### Experimental AppContainer launch

Choose **Tools → WebRust2 · Servo MSE in AppContainer (experimental)** in a regular window to use the restricted player. The usual MSE launch uses your Windows user permissions.

Install the same pinned WebRust2 MSE 0.1.8 bundle. From the folder containing `astra.exe`, first try a public document.

~~~powershell
.\astra.exe --webrust2-mse-sandboxed 'https://example.org/'
~~~

Windows restricts the full Servo player in a disposable AppContainer. Astra copies the verified runtime to a session directory that the player can read and execute, then checks the sandbox token and process restrictions before starting Servo. Use public HTTPS links. To try video, pass a direct public YouTube watch URL to the same command. Direct YouTube links use the lightweight player. Twitch opens its public site because the lightweight Twitch wrapper uses loopback. The AppContainer route requires compatible Windows desktop, audio and graphics drivers, and playback depends on the provider and device.

**Another option** is the [Gecko launcher](https://github.com/FahadArfin/WebRust2/releases/tag/gecko-v0.1.0). Put the verified executable at `WebRust2\gecko\webrust2-gecko.exe` relative to astra.exe. It needs the standard Windows installation of Firefox. Select **Tools → WebRust2 · Firefox Gecko** or use --webrust2-gecko with a public video URL. Both optional launchers require the matching pinned versions. They never silently switch to WebView2.

## WebRust2 Player with WebView2

Astra includes the [WebRust2 Media library](https://github.com/FahadArfin/WebRust2/tree/0898cdbd1c7b69cdece91b4e15f18b2769344299/media). It creates a local, script-free page with one official YouTube or Twitch player. The media backend uses WebView2 with the standard Windows D3D11 path. It starts without loading Servo. No separate engine installation is required for this mode.

Open **Tools → Open in WebRust2 (experimental)**, review the public video or channel URL, and choose playback. Switching the current full page asks first, then releases its old controller. Inside Astra this uses the current browser profile. Use the command line for a single fresh private session without extensions, preview captures or restored tabs.

~~~powershell
.\astra.exe --webrust2-player "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
.\astra.exe --webrust2-player "https://www.twitch.tv/crittervision" --compact-js
.\astra.exe --webrust2-player "https://www.twitch.tv/crittervision" --memory-saver
~~~

Use plain public HTTPS links without extra parameters. The last option requests V8 memory saver in addition to size optimization for that private session. It may increase CPU use or stutter, and Evergreen can ignore it. The app never changes stream resolution to save memory. Leave out both flags to use runtime defaults. **Ctrl+Shift+U** shows playback and decoder details. **Ctrl+Shift+G** shows memory and the requested mode.

## Stock Servo preview

Astra can open a public page in a dedicated [WebRust2](https://github.com/FahadArfin/WebRust2) window. This uses [Servo 0.9.0](https://github.com/servo/servo/releases/tag/v0.9.0). It is an optional experiment. Ordinary browser tabs and WebRust2 Player use WebView2. The separate MSE build above adds streaming support to Servo.

1. Extract the portable Astra ZIP. Extract [WebRust2-win-x64.zip](https://github.com/FahadArfin/WebRust2/releases/download/v0.1.0/WebRust2-win-x64.zip) beside astra.exe. The archive adds a WebRust2 folder.
2. In PowerShell 7, from the directory with astra.exe, run the setup helper once. It fetches the official Windows runtime and verifies the archive before unpacking it.

~~~powershell
.\WebRust2\scripts\runtime.ps1 -Destination .\WebRust2\servo
.\astra.exe --webrust2 https://example.org/
~~~

Direct launch bypasses Astra profiles and WebView2. Choosing Servo in **Tools → Open in WebRust2 (experimental)** keeps your original tab open and lets you review the URL. Both engines can then use memory. The command is unavailable in private windows.

Use public test pages only. Servo has a separate session and different security properties. Avoid passwords, private links and accounts. Stock Servo 0.9.0 lacks Media Source Extensions. Choose the separate WebRust2 MSE build above for native streaming. Close the Servo window to end its session. To remove this preview, remove the optional WebRust2 folder after closing all Servo windows.

## Lightweight player

Open a YouTube video or a Twitch channel or recording, then choose **Tools → Lightweight player** or press **Ctrl+Shift+K**. Confirm to close the page and start the provider's embedded player in the same tab. Astra releases the old WebView, including its back history and unsaved edits. The player may start from the beginning. The usual chat, comments and surrounding feed are absent. You can also launch directly.

```powershell
.\astra.exe --lightweight-player "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
.\astra.exe --lightweight-player "https://www.twitch.tv/crittervision"
```

Press **Ctrl+Shift+K** again to return to the full site. Use this if the provider blocks embedding, the stream requires login or you need chat. Some players require a click to play. The lightweight view uses a local HTTPS document and a normal provider iframe. The site controls ads, playback eligibility, quality and buffering. **Ctrl+Shift+U** opens playback diagnostics.

## Lightweight X timeline

Choose **Settings → System and performance → Memory management → X timeline playback** and save. Reload X for image changes.

- **Smart Autoplay** starts one muted preview after at least 60% of the video stays visible for 160 milliseconds. A new deferred stream waits 360 milliseconds after scrolling to avoid buffering videos you pass. Returning to a loaded clip keeps the shorter delay. Previously played streams retain their seek history. Scroll away to pause it. A manual pause takes priority. Existing Lightweight X users start in this mode.
- **Maximum Savings** waits for a click or keyboard activation before starting eligible previews.
- **Standard** lets X manage playback and images. This preserves the previous behavior for profiles with Lightweight X off.

Both lightweight modes request smaller feed images, delay eligible video streams and can release untouched, muted MP4 previews more than 320 pixels offscreen after 1.25 seconds. Played or scrubbed streams keep their position. Sites may still fetch data independently. An empty, untouched inline composer permits a lower background memory target but never authorizes suspension or unloading. Site compatibility mode bypasses these changes.

On a loaded X timeline, press **Ctrl+Shift+G** to see Smart Autoplay status, JavaScript heap, DOM and media counters. When available, the report includes the main renderer PID, its private RAM and the number of other tabs sharing it. Shared process totals include those tabs. The heap can include other contexts in the same isolate. DOM counts include more than visible posts. Buffered seconds and frame sizes do not measure the decoder’s actual RAM or VRAM. The report does not include post text, media addresses or credentials.

For a one-time developer reading, launch a fresh Astra process with both `ASTRA_X_MEMORY_ONCE=1` and `ASTRA_X_ALLOCATIONS_ONCE=1` and keep X active for ten seconds. This requests a brief browser-wide memory trace and reports selected aggregate sizes for the X renderer to standard output. Astra does not save raw trace events. Private windows skip this check. To compare with Windows, run `python scripts/renderer_residency.py PID` using that renderer’s process ID. Allocator categories overlap and include shared resources. Adding them together will overstate private RAM. Use `ASTRA_X_SETTLED_ONCE=1` to sample after 24 seconds instead of eight. Use the value `aged` for a single reading at 72 seconds to check idle script compression. The report keeps effective sizes, raw sizes and script compression counters separate.

The video report separates paused and playing clips at the time of the sample. Interval counts use media events. Scrolling includes the 350 milliseconds after a scroll event, startup covers roughly the first second after playback starts or resumes, and steady playback covers the remaining intervals. A waiting event after playback begins counts as a stall outside of seeking. These timing groups are approximate and cannot identify a particular hardware or network fault.

For development comparisons with Compact JavaScript and Lean Streaming enabled, launch a fresh process with `ASTRA_COMPACT_CACHE_TRIAL=1`. This session requests compression of idle script text, fewer strong resource references and smaller allocator caches across all WebView2 tabs. These experimental options can increase CPU use or repeat requests. WebView2 may ignore them. Restart normally to return to the default cache policy. The trial does not clear your disk cache, cookies or site data.

With the same settings, `ASTRA_COMPACT_CODE_TRIAL=1` separately requests later compilation of infrequently used JavaScript and regular expressions, earlier collection of unused code, and more idle memory cleanup. The first use of a feature can take longer. Both trials affect all WebView2 pages in that process. Run `python tests/x_seek.py --compact-trials` for a short, isolated playback and seeking check in headless Edge. Use the live renderer reading to assess RAM on your own feed.

For a short retention comparison, launch a fresh regular session with redirected standard output and `ASTRA_X_RETENTION_TRIAL=1`. Keep the same X timeline selected for 36 seconds. Astra checks the same document and unshared renderer, taking private RAM and commit readings before sampling the DOM at roughly 8, 22 and 34 seconds. At 27 seconds it requests one garbage collection. This can briefly pause playback. Check for the completion line before interpreting the final reading. Navigation or switching tabs can interrupt measurement. Add `ASTRA_X_ALLOCATIONS_ONCE=1` for an allocator dump at each reading. Tracing adds overhead. The trial takes precedence over the single reading and never runs in private windows.

For a single local diagnostic, launch Astra with redirected standard output and the process environment variable `ASTRA_X_MEMORY_ONCE=1`. Around eight seconds after startup, Astra samples a visible regular X timeline once. This does not open or activate any tabs. Compatibility mode skips these diagnostics.

## Native player

For automatic playback, turn on **Settings → System and performance → Video playback → Automatically play YouTube, Twitch and Kick in the native player** and save changes. This is off by default. In regular windows, eligible public links in the active tab go to external tools without a prompt. Playback replaces the page, including chat and its back history. Use **… → Page → Play in native player** again for the full website. Private windows, pinned tabs, Keep awake tabs, split view, standalone playlists and timestamped links stay on the web. Astra cancels interrupted handoffs and can retry once after five seconds when the tab is active. If playback still fails, the website stays open. Press **F5** to try again.

To keep videos on the website automatically, open the site and clear **… → Tools → Automatic native player for this site**. Pages on the same origin, such as `https://www.youtube.com`, share the preference. Compatibility mode also keeps videos on the website automatically. You can still choose **… → Page → Play in native player** for a public video.

Open a public YouTube video, live Twitch channel, Kick channel or Kick replay and choose **… → Page → Play in native player…**. You can also choose the same command from a blank new tab and paste the public link at the prompt. Astra embeds mpv in the tab. Use the round play button, drag the volume slider, or click fullscreen. Choose **Settings (gear) → Quality** to switch to an available resolution. YouTube and Kick replays resume near the current position. Live channels reconnect to the stream. Higher resolutions can use more memory. The gear also offers a sleep timer and switches between fit and fill. Move the pointer over the timeline for a timestamp and, where available, a YouTube storyboard image or Twitch channel snapshot. Twitch previews can lag the live feed and do not provide rewind. Astra requests preview images from the provider on hover. Move away to fade the controls during playback. For seekable videos it also offers playback speed. The CC button appears when the stream includes a subtitle track and space allows. Scroll over the video or press **Up / Down** to change volume. Hold either arrow for a gradual adjustment. In seekable videos, tap **Left / Right** or the mouse Back / Forward buttons for a 10-second jump. Hold to repeat, or tilt the wheel horizontally to seek. Live streams show a LIVE indicator. YouTube watch links with a playlist open the selected video only. Return to the website to continue the playlist. With the player focused, use **Space** to pause or resume, **F** for fullscreen and **Esc** to exit fullscreen. This is an opt-in, signed-out session without access to your browser cookies. When you approve moving a video, Astra checks for unsaved edits and active transfers before unloading the source tab. Choose the same menu command again to return to the site. Switching tabs hides the video and keeps playback running. Closing the tab stops playback. Astra requests D3D11 hardware acceleration and uses smaller playback caches. Stream URLs can expire without automatic renewal. If playback stops for that reason, press **F5** to request a fresh stream.

Install current Windows versions of the tools for your provider.

- For both providers, install `mpv.exe`. [mpv for Windows](https://mpv.io/installation/)
- For Kick, use Streamlink for live channels and yt-dlp for public channel replays (`kick.com/channel/videos/UUID`). Restricted streams and unsupported links stay on the website in automatic mode.
- For YouTube, also install `yt-dlp.exe` and `node.exe`. [yt-dlp downloads](https://github.com/yt-dlp/yt-dlp/releases/latest) · [Node.js downloads](https://nodejs.org/en/download)
- For Twitch, also install `streamlink.exe`. [Streamlink for Windows](https://streamlink.github.io/install.html#windows)

Add the tools' folders to `PATH` using absolute paths, or install them under `%LOCALAPPDATA%\Astra\MediaTools`. Astra also looks for Streamlink in `%LOCALAPPDATA%\Astra\MediaTools\v\Scripts`.

To launch from PowerShell, replace `VIDEO_ID` with the ID of a public YouTube video, or pass a public live Twitch channel URL.

```powershell
.\astra.exe --native-player 'https://www.youtube.com/watch?v=VIDEO_ID'
```

## Compact JavaScript

**Slickdeals Lite** is on by default for the plain https://slickdeals.net/ homepage. It blocks external page scripts and frames, then displays 24 deals at a time from the site's HTML. Scroll or choose **Show more**. The tab remembers up to eight recently opened deal titles and paths in site session storage. Choose **Clear** to remove them.

Cards compare fixed dollar prices with the original price when available. Click the comment count to preview up to eight comments. Press **Esc** to return to the same spot or choose **Open full discussion** to reply and vote.

Use **Sign in** on the signed-out homepage to access the regular Slickdeals login form. Choose **Popular**, **Hot Deals**, **For You** or **Forums** to browse the regular site in the same tab. Use Back to return to Lite. Search results, deal details, comments and subsequent pages also use the regular site. Choose **Full site** for personalized features or turn off **Use Slickdeals Lite** under **Settings → System and performance** and reload. Site compatibility mode also skips Lite. With automatic sleep enabled, extra inactive homepage copies can sleep after 90 seconds or the configured delay, whichever is shorter. The regular discard deadline still applies.

With **Lean streaming** and **Compact JavaScript** both enabled, Astra requests V8 memory saver, earlier idle cleanup and reclamation of cold baseline code for all sites at engine startup. Restart after changing either setting. This experiment can increase CPU use or stutter and may be ignored by the runtime. Turn off Lean streaming to keep only compact JavaScript.

Choose **Tools → Compact JavaScript (experimental)** before loading the first site. If a site is already open, close all windows for that profile and reopen Astra. The checkmark shows your saved choice. **Ctrl+Shift+G** shows what Astra requested for the current session. Turn the option off the same way.

For one launch without changing the saved preference, start a separate profile or close the current one first.

~~~powershell
.\astra.exe --compact-js --lightweight-player "https://www.twitch.tv/crittervision"
~~~

This experiment applies to all sites in that WebView2 environment. It can increase CPU use or slow down scripts. It leaves the graphics backend and video quality selection unchanged. Microsoft may change or remove experimental flags. The option is off by default.

## Using less memory on video sites

Turn on **Tools → Lean streaming** and reload a YouTube watch page or Twitch channel. This opt-in setting skips recommendation thumbnails and channel preview artwork on those pages. Some cards will look blank. It leaves player video, audio, captions, scripts and chat on their normal paths. **Ctrl+Shift+G** shows how many artwork requests the filter skipped across loaded tabs. Counts describe requests, not bytes saved.

Lean streaming also defers extra launch URLs until you select them, lowers the native preview budget and allows quiet hidden pages to request lower memory after 15 seconds. Activity checks, sleep delays and exclusions still apply. **Tools → Free memory now** checks for idle tabs it can unload. Disable Lean streaming and reload to restore artwork. The launch option `--lean-streaming` turns it on for the selected profile. Use `--lazy` for a single launch with deferred background URLs only.

## Gaming mode

Turn on **Tools → Gaming mode** to reduce Astra's background work while another app is in the foreground and covers its monitor in fullscreen. Astra postpones tab preview refreshes and automatic update checks and starts fewer automatic tab sleep checks at a time. Playback, calls, transfers and session saves keep running. Normal scheduling returns when the fullscreen app loses focus. The setting is off by default.

## New in 0.1.23

- Open **Settings** from the menu, type `astra://settings` in the address bar or start Astra with `--settings`. Settings stays in a browser tab. Search all 12 sections from the top of the page. Narrow windows replace the sidebar with a category picker. Save and Reset appear when you have pending edits.
- Choose System, Light or Dark and select an accent in **Appearance**. The browser preview updates as you make changes. Select the hex value to pick another color. Choose **Alpine night**, **Alpine dawn** or **Solid color** for new tabs, or let the landscape follow your browser theme. **Preview in new tab** opens the actual start page. Press Ctrl+W to return. The artwork is bundled locally.
- Drag a tab along the strip to reorder it. Pull it away and its window follows the pointer while you hold the mouse button. Move onto another Astra tab strip in the same session to snap the tab into that window. Keep holding the mouse button to slide it past other tabs or pull it out again. Release to finish. Escape cancels the drag. Pulling the only tab moves its existing window. Drag a tab onto a group label or between its members. The colored line previews membership immediately. Hold a tab over a collapsed label for 400 ms to reveal the group. Keep holding to choose a slot. Move away for 320 ms and the group slides closed while you continue dragging. Move back before then to keep it open. To switch groups in one drag, pause on another collapsed label. The first group folds and the next opens, even if its label moves. Keep holding to choose where to insert the tab. Dropping inside keeps it open. Escape or dropping elsewhere restores the collapsed group. Release to join at that position. Drop outside the group on an ungrouped tab or in empty strip space to leave it. To create a new group, overlap two ungrouped, unpinned horizontal tabs by about a fifth and pause as both tabs tint blue. Wait until the colored line appears. Release to name the group. Drag the empty title bar to move the window. Alternatively, right-click a tab and choose **Move tab to group → New group**. Click the group name to slide the tabs closed or open. Astra follows the Windows animation setting. Drag the name along the tab strip to move the group as a unit, even while collapsed. Press Escape before dropping to cancel. Pull the label away from the strip while holding the mouse button. The group opens in a real window that follows your pointer. Release away from a tab strip to leave it separate. If the whole window belongs to that group, the window moves instead. Move the label onto another Astra tab strip in the same session. The group snaps into that window’s current workspace before you release. Keep holding the mouse button to reorder the whole group, then release to finish. Collapsed groups stay collapsed. Pinned tabs stay in their own section. If the active tab is inside, Astra switches to another visible tab or opens a new one. Automatic labels use the site shared by more than half the web tabs in the group. A tie uses a numbered label. Renaming a group keeps the name you chose. Clear the name in the editor to resume automatic naming. Right-click the name to edit the group directly below it. Press Enter or click elsewhere in Astra to save, or press Escape to cancel.
- Right-click **Back** or **Forward** to revisit a page in the current tab. Right-clicking an empty area no longer opens the browser menu. Click the three dots or press Alt+F for that menu.
- Bookmarks, Extensions, Downloads and Site information open next to their toolbar controls. Press Esc or click outside to dismiss them. The rounded panels follow the Windows animation preference.
- After an unexpected exit, choose **Yes** to restore your tabs or **No** to start fresh. Previous windows remain in **Reopen closed window** within the history limit. Press **Esc** or close the prompt to keep pages paused until selected.
- Closing tabs and windows no longer raises the generic unsaved-page warning. Save drafts before closing. Astra still checks for active downloads.

- Drag a tab to the left or right edge of a page. Release when the preview appears to place the tab on that side. Press Esc to cancel. To switch split view on or off without dragging, use **View → Split view** or `Ctrl+\`. Drag an empty part of the tab strip to snap the whole window with Windows.
- Native menus, the address suggestions, Settings, the new tab page and browser dialogs now follow the same appearance. Short lists open directly. Longer lists keep their search field.
- Select the puzzle piece → **Block ads**, then reload the page. This optional, profile-wide filter blocks requests to common ad servers in WebView2. It works without extensions and leaves your custom filters intact. It does not remove empty spaces or reliably block ads served by the video site itself.
- **Manage extensions** opens Settings. Enable extension support, save and restart Astra once. Under **Get extensions**, choose a publisher, download the Chromium Manifest V3 ZIP and choose **Install from ZIP**. Review permissions before installing. Astra keeps its unpacked copy in this profile. For an unpacked extension, choose **Install or update from folder** and keep the folder in place. Astra cannot install from the Edge or Chrome store. Publisher links do not guarantee compatibility.
- Select an installed extension in the puzzle-piece menu to open its available controls, disable it or remove it. Advanced tools and component information remain under **Settings → Extensions → Manage installed extensions**.
- Fixed the white edges of restored windows and a frame painting issue that could cover the tab strip with a second title bar until you moved the pointer.

![Astra Settings with the live browser preview, accent colors and layout controls](https://raw.githubusercontent.com/FahadArfin/Astra-Browser/main/assets/settings.png)

## Changes in 0.1.20

- To unload a background tab, press **Shift+Esc**, choose **Details**, select the tab and choose **Unload**. Astra checks for unsaved edits after confirmation. With split view open, you can release a third tab without closing either visible pane.
- **Ctrl+Shift+F9** accepts public YouTube and Twitch links without the scheme. Hidden Twitch chat releases Astra's optional emote display copies. The player window must belong to the pinned Servo host before a handoff can unload a page.
- Bookmarks and history remember the current list page. The Page menu keeps navigation available in narrow windows.
- The browser releases idle thumbnail decoding resources and uses smaller history and profile snapshots. **--require-unelevated** lets you refuse a browser launch with administrator privileges.

## Changes in 0.1.19

- On a Twitch popout chat, use **Media controls → Streaming tools → Show emote images in Twitch chat** to opt in to still BetterTTV or 7TV images. The dialog explains which channel information each service receives. Turn the feature off in the same menu.
- In the SponsorBlock panel, use **Jump to segment start** to watch a segment or **Undo last jump** to return to the previous position. Both commands turn off automatic skipping.
- Assign a shortcut to **Open password manager extension** to open the picker for supported extension actions.
- When closing with eligible downloads in progress, wait for completion or save a reference to a source tab for up to seven days. **Downloads** can reopen that page after session restoration. Start a new download from the site. Partial bytes do not transfer to the new request.
- Launch the optional WebRust2 MSE 0.1.8 player with direct sampling of shared D3D11 textures on supported hardware. Try the experimental AppContainer route for public HTTPS pages.
- Open an eligible public video in the separate Servo MSE player and [unload the original tab](#release-the-browser-page-while-the-player-is-open) when the player window comes to the front.
- Run `astra.exe --check-for-updates` with redirected output to compare versions, inspect file digests and check for a publisher signature. The command only reads release metadata.
- **Ctrl+Shift+G** now includes an on-demand D3D12 heap residency check and the current desktop color signal. Video playback stays on D3D11.

## Introduced in 0.1.18

- Launch the optional pinned WebRust2 MSE 0.1.5 player with stricter Windows process controls.
- View network response activity by tab. Check the list of duplicate tabs before closing them.
- Open supported extension actions from Astra, including a chooser for password manager action pages.
- Open eligible Reddit links in Old Reddit. On supported YouTube links, request a dislike estimate after reviewing the disclosure.
- Choose which SponsorBlock categories to skip for the current video. Close the segments window to stop automatic skipping.

## Introduced in 0.1.17

- Play public streams with the optional pinned WebRust2 MSE 0.1.3 host. Astra verifies its native libraries, enforces image-load and child-process policies and can show the player in Task Manager.
- Focused playback uses a bounded HTTP body cache and requests a one-time JavaScript collection. [Measured memory](https://github.com/FahadArfin/Astra-Browser/blob/main/docs/RAM-AND-VIDEO.md) and [the D3D11 and D3D12 comparison](https://github.com/FahadArfin/Astra-Browser/blob/main/benchmarks/D3D-DECODE.md) explain the scope and trade-offs.
- Review changed extension permissions, manage action and settings panels, and inspect extension renderer memory. Video statistics track recent resolution changes.
- Automatic floating video can keep the original page in a resizable companion. The source tab reuses its existing WebView. Page compatibility varies.
- Use **Copy clean link** in the page menu on supported links. Astra preserves the original command and suppresses cleanup for links it identifies as sensitive or signed.

## Introduced in 0.1.16

- **Task Manager** tracks the separate WebRust2 Servo player launched from Astra. The row covers the whole player process, including its scripts, graphics and media. Closing the player removes it.
- **HTTPS-only** intercepts HTTP document requests during redirects as well as checking navigation. The setting is optional and allows numeric loopback for local applications. [Scope and limits](SECURITY.md#https-only-navigation).
- **Hover and focus** follow the active monitor refresh rate. The frame disables fades in high contrast or when Windows animations are off.

## Also available

- **Task Manager → Details → Unload** releases the page while preserving its URL, title and tab position. It opens a blank native tab when you unload the active page. Save edits first. Pinned tabs, Keep awake tabs, split views and pending transfers are protected.
- **Extensions** opens settings and action pages declared by reviewed unpacked extensions. These are separate windows. Disabling or removing an extension closes its panels. Keep the installed folder intact.
- **Media controls** lets you choose a playing tab and share playback with Windows. It can send its title and artist to the system and respond to Play and Pause. Disconnect from the same menu. Sharing is off by default and unavailable in private windows.
- **Downloads** can keep Astra open while transfers are progressing. Cancel stops waiting and leaves your tabs open. If only paused, interrupted or unconfirmed transfers remain, Astra asks you to review them.
- In **About Astra and updates**, choose **Check for Astra updates** to fetch a newer stable package now, or **Turn on automatic downloads**. Checks run shortly after launch and every six hours while Astra stays open. You decide when to install.

## Launch on Windows

Use Windows 11 x64 with the [WebView2 Evergreen Runtime](https://developer.microsoft.com/microsoft-edge/webview2/). Windows 10 compatibility is unverified. Regular Astra pages use the installed runtime. The optional MSE host runs separately.

- Run **astra.exe** to use regular storage in `%LOCALAPPDATA%\Astra`. A first-run dialog offers import or a fresh start.
- For portable use, extract the entire ZIP to a writable directory and open **Launch Astra Portable.cmd**. This launcher keeps the data root in the adjacent `profile` folder. Opening the EXE directly uses regular local storage. Keep portable profiles private. Website sessions protected by Windows may not transfer between computers.
- For a per-user installation, run **Astra-Browser-0.1.107-win-x64-Setup.exe**. Remove Astra from Windows **Settings → Apps → Installed apps**. The uninstaller leaves browsing data intact. Setup does not change the default browser.

For an isolated trial from a PowerShell prompt in the extracted folder, run

```powershell
$trial = Join-Path $env:TEMP ("Astra-Trial-" + [guid]::NewGuid())
.\astra.exe --data-dir $trial
```

Supply a new empty directory or a previously initialized Astra root. Never use an Edge or Chrome profile as the data directory. Keep the same trial path to reopen that session. Use **Ctrl+N** for a second window in the same profile. A second process cannot concurrently write the same regular profile.

In a regular window, choose **Profiles** next to the Astra menu to open another profile or create one. On narrow windows, choose **… → Profiles**.

Use `astra.exe --require-unelevated` to require a browser launch under an unelevated Windows token. Profile windows and browser restarts started by Astra inherit this requirement.

Use `astra.exe --help` to see launch options and `astra.exe --version` to identify a copy of Astra. Both open a native dialog when standard output is unavailable. Pipe the output in PowerShell with `.\astra.exe --version | Out-String`.

## Import from a running Edge or Chrome profile

1. In the source profile open `edge://extensions` or `chrome://extensions`. Choose **Developer mode → Load unpacked** and select the package's **extensions\companion** folder. This is a manual change in the source browser. Astra does not edit its profile files.
2. Open **Astra Migration Companion** from the extensions menu. Windows, tabs and groups are included by default. You can label each source profile and choose individual windows. Optionally choose bookmarks, history or the extension list. Optionally choose **Search engine in Astra**, type your **Home page in Astra** and select **Default web zoom**. The companion asks Chromium for its default zoom, separate from individual site zoom levels. It never reads protected browser files. Review any requested permissions and select **Download export**.
3. In Astra choose **Import from Chrome or Edge** on a new tab or **… → Import browser data**. Select up to eight companion JSON exports together, or choose **Add exports from different folders**. For bookmarks alone, choose the separate **Edge Favorites** HTML option. Review the source windows, counts and categories, then merge or choose a fresh profile. Select the search engine, home page and default zoom preferences you want to apply. Each starts unchecked. Existing per-site zoom overrides take precedence. Conflicting source preferences are skipped. One import supports at most 16 MiB of JSON in total and the resulting session can contain at most 32 windows.
4. Check the transfer report and **Transfer details** for per-window counts and skipped items. Select a background tab to load it. A merge creates a local rollback point. The import wizard can return to that snapshot, replacing later changes to Astra's native state. Clearing browsing data removes that rollback point.

The export contains sensitive URLs, titles and optional history. Keep the JSON local, remove it after verifying the import, and remove the companion if you no longer use it. It skips private windows, unsupported links and recognized credential parameters. It cannot identify every secret in arbitrary URLs. Passwords, keys, cookies and live logins are outside the migration. Extension inventory records names and IDs. It does not install or enable extensions. See the [companion guide](extensions/companion/README.md).

### Sign in after importing

If a Google sign-in tab was left blank after account selection in an earlier build, close that tab and start again from the original site. The new Google tab stays connected to the requesting page and can close when Google finishes. Astra also recognizes common Microsoft, Apple, GitHub, Facebook, Twitch and Discord sign-in routes and same-site login paths. Automatic tab sleep gives the connected tabs up to five minutes for verification. Popup rules still apply.

Restored tabs carry page addresses. Existing sign-ins stay in their original browser profile.

- **Sign in to a website.** In a regular Astra window, choose **… → Sign in to open sites** and select the site. Open its home page and use the site's own sign-in flow, including its passkey prompt when supported. If the provider rejects sign-in in Astra, choose the organizer's default-browser option to open only the site's home address. A session created there stays in that browser. A session created in Astra stays in the active Astra profile, subject to the site's sign-in rules.
- **Use Edge or Chrome account sync in the source browser.** If you need bookmarks from another device, use the source browser's sync controls. Once the bookmarks appear in the source profile, include them in the companion export. Astra imports the selected local file and keeps its profiles local. [Edge sync settings](https://support.microsoft.com/en-us/edge/change-and-customize-sync-settings-in-microsoft-edge) · [Chrome bookmarks and history](https://support.google.com/chrome/answer/165139?hl=en)
- **Use your password manager's official app or web vault.** If your manager supports an unpacked Chromium extension in WebView2, enable **Settings → Extensions → Enable extensions**, save, and restart Astra. Use **Tools → Extensions** to review and install the publisher's package. Use **Tools → Passwords and autofill → Open password manager extension** to open a reviewed extension action. Vault and autofill compatibility depend on the package and runtime.
- **Choose the built-in options for your profile.** **Tools → Passwords and autofill** shows WebView2 password saving and general form autofill. Both are off by default and require separate confirmation to enable. You can remove saved passwords or general form entries from the same menu. Turning off password saving still allows previously saved passwords to autofill until you remove them. [Sign-in and extension security](SECURITY.md#sign-in-migration-and-extensions)

## Browse

- Right-click the address field to check the spelling of a search using Windows dictionaries.
- Open **Page → Reader mode** to read selectable article text from a supported page. Choose a **Text size** and **Font**, then close Reader to return to the original page.
- **Page → Print to PDF** creates a new file. Pick a different name if the destination already exists.
- Under **Settings → Appearance**, set a separate light or dark preference for websites. Each site chooses how to honor it.
- **Settings → Privacy and security** includes an optional tracker preset and exceptions. **Settings → Content filters** can import a limited subset of local domain-blocking rules after review.
- **Settings → Start, home and search** can require HTTPS for public top-level navigations. **Site information** shows origin details, storage estimates, site permissions and cookie scope.
- **About Astra** distinguishes the app version from WebView2. Restart to adopt an available runtime update. Updating Astra itself still requires a new package.

Tabs and window controls share the top row. Drop one HTTPS link on the tab strip and confirm the displayed origin to open a new tab. In a regular window, drop an HTTPS link on the toolbar's Bookmarks button or address-bar star to review its address, give it a name, and choose a bookmark folder. File drops are excluded. Drag the empty space beside the horizontal tabs to move the window, or double-click it to open a new tab. With vertical tabs, drag the gap between the menu and the window controls to move the window, or double-click it to maximize or restore. Press F11 for fullscreen.

Press **Ctrl+Shift+B** to show or hide the bookmarks bar in a regular window. Choose **Always**, **Only on new tabs**, or **Hidden** under **Settings → Appearance → Bookmarks bar**, or from **… → View → Bookmarks bar**. Select a bookmark to open it, a folder to browse its contents, or the chevron at the right edge to see bookmarks that did not fit.

Choose **Site information → Site settings → Page fullscreen → Keep browser controls visible** to keep fullscreen videos and other fullscreen web content inside the tab. **Fill the monitor** restores the usual behavior for this site. The choice applies the next time the site enters fullscreen. Press Esc to exit the site's fullscreen mode.

| Task | Control |
| --- | --- |
| Search or enter a URL | Ctrl+L. Suggestions use local history, recent searches, bookmarks and open tabs. |
| Open a standard web link in a background tab | Middle-click the link |
| Open, close, reopen | Ctrl+T, Ctrl+W, Ctrl+Shift+T |
| Change tabs | Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+1 through Ctrl+9 |
| Search tabs | Ctrl+Shift+A, then type to filter or press Down to list all tabs. Press Enter to switch. |
| Restore a specific closed item | In a regular window, choose **Tabs and workspaces → Recently closed…** or **History → Recently closed…**. Search by page title, address, group or workspace name. Select a tab, group or window to restore it. |
| Open a private window | Ctrl+Shift+N |
| Find, next match, previous match | Ctrl+F, F3 or Ctrl+G, Shift+F3 |
| Reload, hard reload | F5, Ctrl+F5 |
| History, downloads, bookmark, bookmarks | Ctrl+H, Ctrl+J, Ctrl+D, Ctrl+Shift+O |
| Print preview, Windows print dialog | Ctrl+P, Ctrl+Shift+P |
| Fullscreen, developer tools | F11, F12 |
| Inspect processes and tabs | Shift+Escape. Choose **Details** and select a loaded tab and choose **Playback** for decoder details. |
| Inspect the current video | Ctrl+Shift+U |
| View GPU memory and 4K60 codec estimates | Ctrl+Shift+G or **Tools → GPU and memory** |
| Release eligible background pages | Ctrl+Shift+F8 or **Tools → Free memory now** |
| Play or pause the current page | Ctrl+Shift+Space or the media play/pause key |
| Change the largest visible image | Alt+Plus to enlarge, Alt+Minus to shrink, Alt+0 to reset |
| Search Google or YouTube directly | Type google.com or youtube.com, press Tab, type your query and press Enter. Escape returns to the domain. Backspace also leaves an empty site search. |
| Live predictions | Under **Settings → Start, home and search → Address bar**, enable **Show live Google and YouTube suggestions**. After a pause, Astra sends partial searches to Google for Google searches and YouTube Tab searches. Use ↓ and Enter to choose a suggestion. Off by default and unavailable in private windows. |
| Show local matches | Press Ctrl+Down in the address bar for open tabs, bookmarks and history. Local matches stay on this device. |
| Move between page, address bar and browser controls | F6 or Shift+F6. Use Tab or arrow keys, Enter or Space to activate, and Escape to leave. |
| Translate selected text | Ctrl+Shift+Y or **Page → Translate text** |
| Change the default zoom | **Settings → Appearance**. Ctrl+0 removes the current site’s override. |
| Clear browsing data from a new tab | Ctrl+Shift+Delete |
| View shortcuts and customize them | F1 and **… → Settings** |

Choose **… → Side panel** in a regular window to browse History, Bookmarks, Downloads or the Reading list beside the page. Use **Search** to filter entries and **Manage** for the full library controls. Downloads shows files completed in the current Astra session. The panel reopens with its window when you restore a session. It hides temporarily in fullscreen or when the window is too narrow.

If a web app uses the same shortcut as Astra, open **Settings → Shortcuts** and change the browser command’s binding or enter **Disabled**. On supported WebView2 runtimes, the old key combination then reaches the focused page unless another Astra command uses it.

**Settings → Content filters** accepts up to 256 hosts, one per line. Domain rules also cover subdomains. IP addresses match exactly. Save and reload to block matching scripts, images and other page resources. Remove all rules to turn filtering off. Navigation remains available. Current runtimes support dedicated, shared and service worker requests. Older runtimes have narrower coverage.

**Translate text** lets you review or edit text before you press **Translate**. That button sends up to 500 UTF-8 bytes and the language pair to [MyMemory](https://mymemory.translated.net/doc/spec.php). Use public text and avoid personal information. Translation is unavailable in private windows.

**Google and Windows Hello.** Astra leaves Google's passkey suggestions enabled. Select a saved passkey directly from the email field. If Windows Hello reports an error, cancel and retry with **Next** after entering the email address. Windows Hello and the selected passkey provider perform authentication.

**Site information → Passkeys and Windows Hello** checks whether the site can use a platform authenticator. Use the website’s own sign-in flow for a passkey. If a saved passkey suggestion fails, cancel the prompt and use the site's explicit passkey option or another sign-in method.

Open Google Meet or Microsoft Teams in its own tab. Under **Site information → Site permissions**, review **Camera** and **Microphone** or choose **Reset camera and microphone to Ask** to clear saved choices. Retry in the meeting’s pre-join screen and respond to the device prompt. If the camera or microphone is still unavailable, check the selected device and its access in Windows privacy settings. For presenting, set **Screen sharing** to **Ask**, resume requests if paused, then use the meeting’s share control to open the WebView2 picker. Stop an active share from the meeting or close the sharing tab. Astra keeps tabs on recognized Meet and Teams sites awake during automatic tab sleep and **Free memory now**.

**Site information → Cookies** lists matching cookies for the current page. Select a cookie to review its domain and path before deleting it. A cookie shared by subdomains can affect multiple sites.

For a website you trust, open **Site information → Site permissions → Notifications** to review or change its permission. Non-persistent notifications can appear as an eight-second native banner in the browser. **Open** returns to the originating tab and reports the click to the site. **Dismiss** closes the banner. Private browsing suppresses banners. While a regular window is inactive or minimized, Astra can flash its taskbar button and defer up to eight notices for up to a minute. The originating page must remain open and permitted.

Use **Details → Find renderer** in Task Manager to select the largest measured renderer for the selected tab. Task Manager lets you sort the tab list by column, including **Hidden for** and **Playback**. Live audio indicators update while the dialog is open. The selected and foreground tabs can also report quiet playback. Use **Playback** or **DevTools** to inspect a live tab. Task Manager can identify WebView2 network services and dedicated extension renderers when Windows exposes their roles. Allow a refresh for CPU, GPU and process details. Task Manager's TCP column counts established IPv4 and IPv6 connections per process. The details show rates only where Windows supplies continuous counters. The **Renderer PID(s)** and **Renderer RAM** columns join active frames to the same process sample. RAM here means working set, including shared pages. A process serving multiple tabs shows **Shared**. A dash means the association or sample is unavailable. Inspect a process for UDP endpoint counts. The heading shows private commit, peak and the recent 15-minute change when enough samples exist. It flags sustained growth at a steady tab count when the process history meets the warning thresholds. Memory history stays in RAM for at most one hour. A warning is a reason to investigate.

Choose **Task Manager → Details → Investigate resources → Background tabs by renderer usage** to find the highest sampled renderer RAM and CPU readings among tabs that were hidden when Task Manager opened. Select a reading to locate its tab row. Both rankings require exclusive renderer mappings. Shared renderer readings stay on their process rows. **Sample coverage and attribution** shows how many tabs had readings.

Right-click a tab to pin, group, mute, suspend, move or duplicate it. Drag between Astra windows in the same profile. **… → View** controls vertical tabs, split view, compact mode and always-on-top. Use the streaming workspace in **Tabs and workspaces** to choose a player and a second page. Moving an existing tab retains its live controller. **Tools → Float tab above other windows** keeps a page visible in a resizable browser window. The website's own picture-in-picture API depends on its player and user-activation rules.

For automatic floating, select **Settings → Appearance → Float playing videos on tab switch**. With a video playing in the main page, switch tabs or open a new tab. Astra moves the live tab into a resizable window near the lower right of the monitor. This setting starts off. It skips split views, fullscreen, minimized windows and players inside embedded frames. Hold Shift while resizing to retain the current window proportions. Closing a detached single-tab float returns the live tab to its original window when that window still exists. This works for manual and automatic floating. Floating a single existing window in place keeps normal close behavior.

On this machine, ordinary muted file video paused in hidden WebViews even before the sleep timer. Keep video visible in a split or floating window when continuity matters. Tab-level **Keep awake** prevents Astra's automatic suspension. It cannot override a site's playback rules. Some authenticated Google flows, Twitch and extension features remain limited. The engine accepts supported unpacked extensions after opt-in and restart. No Web Store installation or extension toolbar compatibility is promised.

**Downloads** shows progress and offers pause or resume when WebView2 supports the action. If closing a tab or window could interrupt a download, you can review transfers or leave the page open. Resuming after restarting the browser is not guaranteed.

## Streaming tools

Use **Media controls** to pause main-page players across loaded tabs, mute one tab or mute other loaded tabs. Muting persists until you unmute the tab. Sleeping tabs stay asleep. Windows next and previous commands can follow visible YouTube playlist links when there is a single matching player.

Press **Ctrl+Shift+M** to set up a player and a companion page. On resume, choose which panes to keep awake. With **Tools → Media controls**, select a live tab to manage playback, switch to it or pause other tabs reporting audio. The encrypted media check reports capabilities only.

**Streaming tools** is available from that player menu in regular profiles. Each optional network lookup asks first. On supported YouTube watch pages, SponsorBlock can look up community segments for manual or opt-in automatic skipping. Automatic skipping applies only to the selected categories while the segments window is open for that video. Return YouTube Dislike can provide an estimate from a watch page or a supported link. The emote picker searches global codes from BetterTTV, FrankerFaceZ or 7TV. For a Twitch channel, enter its login, channel link or numeric Twitch ID. The picker copies the selected code when requested. It never posts to chat. These native tools do not install the named extensions. Read [what leaves the computer](SECURITY.md#what-leaves-the-computer) before using them.

## GPU playback and memory

Astra draws horizontal tabs and the toolbar on a shared D3D11 device with Direct2D, DirectWrite and DirectComposition. In Balanced and Performance modes, the surface stays in GPU memory between updates. Check **Tools → GPU and memory** for the active adapter and frame count.

For lower system RAM use, turn off **Settings → System and performance → Use GPU rendering for tabs and toolbar**. The GPU driver uses additional system memory. Vertical tabs, high contrast, maximum savings and lean streaming automatically use the existing drawing path. The address editor and web pages remain separate. This setting does not change D3D11 video playback.

**Free memory now** releases the live WebView for eligible background articles. Right-click a background tab and choose **Show preview** to inspect its cached image without opening the page. A down arrow means the page will reload on selection. A moon means the existing page is suspended. The command keeps selected tabs, split panes, pinned tabs, pages with navigation history and **Keep awake** tabs. It skips detected media, forms, downloads and other activity. A quiet page with scripts may get a [lower WebView2 memory target](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/winrt/microsoft_web_webview2_core/corewebview2?view=webview2-winrt-1.0.3351.48#memoryusagetargetlevel) while its scripts continue. Selecting it restores the normal target.

A crescent on a tab indicates a sleeping or unloaded page. Hover over it for details. Sleeping pages resume in place. Under elevated pressure, Astra protects up to three recently used suspended pages for five minutes past the sleep deadline. Fully unloaded pages reopen on selection using the browser cache where the site allows it. Astra tries to restore your scroll position. Manual unloading and critical pressure can still release those pages.

If a page fails to connect, select the warning icon beside the address to open **Site information**. Confirmed connection failures show troubleshooting steps for lost connectivity, name lookup, timeouts, unreachable sites and interrupted connections.

If a page breaks, choose **Site information → Compatibility mode** and confirm the reload. For this exact site (including protocol and port), Astra pauses automatic sleep and automatic native playback. Page requests skip optional Astra ad, tracker and artwork filters. Explicit blocks, worker filters and browser security settings still apply. Use the same switch to turn it off.

**Settings → System and performance** lets you switch off previews and opt into releasing already suspended tabs after sustained memory pressure. This option starts off. Astra waits for the configured idle delay, at least a minute of suspension and at least 30 seconds of elevated pressure. It rechecks one eligible sleeper per sweep. Critical pressure can still unload eligible awake pages at their sleep deadline. Reloading requires site access and may lose in-page state. Exclude sites with important unsaved work.

**GPU and memory** shows WebView2 GPU process memory and a short sample of engine activity on demand. The busiest instance of each engine type is shown separately. A combined video codec reading can include both encoding and decoding. Dedicated GPU memory and shared system memory have different costs. The separate DXGI section describes adapter capabilities and the host process budget. Do not add logical adapter capacities together. The 4K60 checks estimate codec support, smoothness and power efficiency. Use **Playback statistics** to check the path your current player actually selected.

Leave video format selection on automatic. On the tested Radeon RX 9070 XT, WebView2 selected hardware decoding for AV1, VP9 and H.264. See the [measurements with and without hardware decoding](GPU_VIDEO.md). The measurements cover short local playback. Websites choose from their own available streams.

To favor lower RAM use, open **… → Settings → System and performance**, choose **Maximum Memory Savings**, set **Sleep delay in minutes** to **5**, then save. Eligible background pages can enter low-memory mode before the sleep deadline. A five-minute delay is a suggested starting point. Use **Keep awake** for tabs that must stay active. Keep important video visible in split view or a floating window.

**Shift+Escape** opens Task Manager. Search by title or PID, filter by **Tabs & extensions**, **Browser** or **All tasks**, and click a column to sort. Each process appears once. Shared renderers and embedded players show process totals. Network covers sampled TCP traffic only. A dash means no separate reading is available. Choose **Details** for GPU counters, tab controls and extension diagnostics. Compare the private working set with dedicated and shared GPU memory separately. **Ctrl+Shift+U** shows page-reported dimensions, dropped frames, elapsed time, contiguous buffer duration and, when WebView2 can identify one player, its decoder, codec and texture format. The separate canPlayType list describes playback capabilities. **Tools → Media controls** can also target another live tab and seek by ten seconds within its available playback range. **Set volume** accepts a whole number from 0 to 100 for the selected media player. Browser tab mute remains independent.

## Build and inspect

The source tree requires Rust 1.101.0 (pinned in `rust-toolchain.toml`) for `x86_64-pc-windows-msvc`, rustfmt, Clippy, Visual Studio C++ build tools, Windows SDK, PowerShell 7, Node.js 20+ and Python 3.11+ for automation. The PowerShell script uses the locked Cargo dependency graph, two build jobs by default, and a hash-checked NSIS compiler for packaging.

```powershell
.\scripts\build.ps1 -Jobs 2
python tests/smoke.py --exe dist/astra.exe --out out/smoke
python tests/wizard.py --exe dist/astra.exe --out out/wizard
python tests/private.py --exe dist/astra.exe --out out/private
```

The public source includes the benchmark harness, native runtime tests and packaging scripts. See the [test guide](https://github.com/FahadArfin/Astra-Browser/blob/main/tests/README.md) in the source tree. Development profiles, screenshots and raw browsing traces stay local.
