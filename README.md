<p align="center"><img src="https://raw.githubusercontent.com/FahadArfin/Astra-Browser/main/assets/astra.svg" width="76" alt="Astra"></p>
<h1 align="center">Astra Browser</h1>
<p align="center">A native Windows browser for busy tabs and live video. Built in Rust.</p>
<p align="center"><a href="https://fahadarfin.github.io/Astra-Browser/"><b>Take a tour</b></a> · <a href="https://github.com/FahadArfin/Astra-Browser/releases/latest"><b>Download for Windows x64</b></a> · <a href="https://github.com/FahadArfin/Astra-Browser/blob/main/USER_GUIDE.md">User guide</a></p>

![Astra on Windows with the Alpine night start page](https://raw.githubusercontent.com/FahadArfin/Astra-Browser/main/assets/new-tab.png)

## Get started

Choose a file from the [latest stable release](https://github.com/FahadArfin/Astra-Browser/releases/latest).

| Choose | What to do |
| --- | --- |
| **Setup.exe** · recommended | Run Setup and open **Astra Browser** from Start. |
| **Portable ZIP** | Extract into a fresh, writable folder. Double-click **Launch Astra Portable.cmd**. Your profile stays in that folder. |

Astra is an **unsigned evaluation build** for Windows x64. It uses [Microsoft Edge WebView2 Evergreen](https://developer.microsoft.com/microsoft-edge/webview2/) for websites. Keep your usual browser available and use a separate profile while testing. Share the original download, never a used profile folder.

## Try these first

- **Organize your tabs.** Drag to reorder, pull a tab out to make a window, or drop it at the edge of a page to split the view. Right-click a tab to name and color a group.
- **Keep a stream visible.** Float a playing video over another tab. On a supported YouTube or Twitch page, press **Ctrl+Shift+K** to switch between the site and its lightweight player.
- **Play directly in a tab.** In builds from 0.1.25, choose **… → Page → Play in native player** to open a public YouTube video or live Twitch channel with embedded mpv. From 0.1.26, enable automatic playback in **Settings → System and performance → Video playback**. Version 0.1.28 supports mouse controls, a sleep timer and playback of individual videos from YouTube playlist links. [Set up the optional tools](USER_GUIDE.md#native-player).
- **Reclaim memory.** Open **Settings → System and performance** to change when inactive tabs sleep and choose sites to keep awake.
- **Personalize Astra.** Enter `astra://settings` to preview colors and landscapes or switch to vertical tabs.

## Stay up to date

Open **… → About Astra and updates**. Choose **Check for Astra updates** for a one-time download, or **Turn on automatic downloads** to check shortly after launch and every six hours while Astra is open. Private windows skip these checks.

Astra verifies newer stable downloads against GitHub’s SHA-256 digest. When **Update ready** appears, open it and choose **Open downloaded update**. Save your work before running Setup. Portable users should extract the new ZIP into a fresh folder and follow [the upgrade instructions](https://github.com/FahadArfin/Astra-Browser/blob/main/packaging/QUICKSTART.txt). Installation always needs your approval.

## Go deeper

[Import, shortcuts and building from source](https://github.com/FahadArfin/Astra-Browser/blob/main/USER_GUIDE.md) · [RAM and GPU measurements](https://github.com/FahadArfin/Astra-Browser/blob/main/docs/RAM-AND-VIDEO.md) · [WebRust2 experiments](https://github.com/FahadArfin/WebRust2) · [Security and privacy](https://github.com/FahadArfin/Astra-Browser/blob/main/SECURITY.md) · [Known limitations](https://github.com/FahadArfin/Astra-Browser/blob/main/KNOWN_LIMITATIONS.md)
