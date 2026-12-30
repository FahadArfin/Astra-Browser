# Astra security and privacy

**Treat this build as a local evaluation build.** Use a disposable Astra profile and public or synthetic data while evaluating it. The protections below describe the source and the intended behavior of the installed WebView2 Runtime. They have not been independently audited. A successful build alone establishes neither isolation nor safe handling of sensitive accounts.

## HTTPS-only navigation

Astra prefers HTTPS for inferred web addresses. An explicit HTTP link can load in the default mode. With **HTTPS-only** enabled, Astra upgrades eligible addresses, cancels insecure navigation and filters HTTP document requests before transfer. Numeric loopback addresses remain available for local tools.

Version 0.1.16 added a request filter because WebView2 can start a GET before [navigation cancellation](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2navigationstartingeventargs#get_cancel) takes effect. In a local redirect check, the destination received no additional HTTP GET after the setting was enabled. This is a document policy. It does not enforce HTTPS for all background requests, application traffic or the separate experimental players.

## WebRust2 boundary

In a regular window a supported video link or address can prefill a confirmation dialog. Cancel closes the prompt without starting the player. Astra accepts one reviewed address for an explicit experimental launch. The command allows HTTPS and numeric HTTP loopback addresses. It rejects detected credential URLs and maps the app-only lightweight player origin to an ordinary provider page. URL filtering is heuristic. The URL is visible to local processes. The Tools action is disabled in private windows.

Astra 0.1.23 pins the SHA-256 of the WebRust2 MSE 0.1.8 executable to `5ecfe9547ee686130aa0ccc32ae4f6a9a2a33f3a1fb55c63a280ca2edd74e2a3`. It also verifies 177 GStreamer runtime files and both ANGLE DLLs. Astra holds the verified files open during playback. It starts the Servo host suspended without a console or inherited handles and verifies the Windows image loading restrictions and [child process policy](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-process_mitigation_child_process_policy) before allowing it to run. Astra disables legacy Windows extension points and confines the host to a one-process Windows job. Closing the launcher's job handle terminates the player. The host cannot start further processes under that policy. The standard launch retains the current user's file and network access. Obtain the matching package from the publisher's release and install it in a trusted directory on a local drive. [WebRust2 MSE 0.1.8](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.8)

Astra also checks the Gecko launcher digest. That launcher relies on an installed Firefox. The stock Servo helper checks its original download.

The optional `--webrust2-mse-sandboxed` command isolates the entire pinned Servo MSE player in a disposable Windows AppContainer. Astra verifies the token and applies the Internet client capability before resuming the process. The launch accepts public HTTPS destinations. Direct YouTube video links can use the official lightweight embed. Twitch uses its regular website because the focused player depends on loopback. An isolated launch displayed a public document. Sandboxed streaming is still experimental.

The MSE and stock Servo hosts lack separate per-site content processes. They run outside Astra's WebView2 profile and its protections. Provider scripts, images and media execute in the Servo process. Start only public test pages. Avoid accounts, credentials and confidential URLs. With a focused Twitch stream, the MSE host serves a short-lived local wrapper on a loopback port. YouTube receives the application referrer for an official embed. The provider still sees your IP address and chooses its media and ads. Session cleanup can leave data behind if the host exits unexpectedly. Remove the optional runtime separately when uninstalling Astra.

## Compact JavaScript experiment

An opt-in preference or --compact-js requests one fixed V8 setting through WebView2 environment options. It accepts no arbitrary values and starts no debug server. Inherited js-flags switches are rejected unless the entire argument string matches the size experiment. Runtime and administrator policies can affect the result. [Microsoft advises against relying on flags in production](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags).

The on-demand playback report can temporarily attach to the identified provider iframe through WebView2’s local DevTools protocol. It does not open a network port. A missing frame target can leave the decoder unknown.

## Lightweight player privacy

When you explicitly switch players, Astra serves one local document from memory at https://io.github.fahadarfin.astrabrowser/ under its Windows app identifier. Only a validated provider and media ID or Twitch login enter the local address. The official embedded player receives the app origin and requests media directly using WebView2's usual network, cookie and permission rules. The local document has a restrictive content security policy and no scripts. Provider scripts run in the provider frame. Native media actions check the parent, frame identity and expected URL. The local URL can appear in session history, including the selected channel or video identifier.

## What leaves the computer

The optional streaming commands are unavailable in private windows. Selecting a provider and confirming a lookup contacts that provider directly over HTTPS, exposing your network address. No provider lookup is needed for normal playback.

- [SponsorBlock](https://github.com/ajayyy/SponsorBlock/wiki/K-Anonymity) receives a four-character SHA-256 prefix of the video ID. Astra selects that video from the returned set locally. Prefixes reduce disclosure but do not guarantee anonymity. The [SponsorBlock data license](https://github.com/ajayyy/SponsorBlock/wiki/Database-and-API-License) has noncommercial and attribution conditions. This integration is for local noncommercial evaluation.
- [Return YouTube Dislike](https://www.returnyoutubedislike.com/docs/usage-rights) receives the YouTube video ID to provide an estimated count. Astra does not submit votes.
- The emote picker requests public lists after confirmation and filters them locally. A BetterTTV or 7TV Twitch lookup by login or channel link sends the normalized login to FrankerFaceZ. When its response matches that login, the picker sends the resulting numeric Twitch ID to the selected provider. Each service receives your network IP address. Entering a numeric Twitch ID sends it directly to the chosen provider. **Copy code** or **Copy link** writes only the selected value to the Windows clipboard.

The host accepts only reviewed inherited browser switches and values. Unrecognized overrides stop WebView2 startup and prompt the user to clear `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`. Astra leaves WebView2 administrator policies to the runtime. Third-party permissions and profile overrides still need an independent security review. A certificate error cancels the connection. The local passkey readiness check does not use credentials.

**Astra uses Microsoft Defender SmartScreen.** SmartScreen collects and sends information to Microsoft to check websites and downloads for phishing and malware. Checks can include URLs and downloaded file names. Read the [Microsoft Privacy Statement](https://privacy.microsoft.com/privacystatement), [SmartScreen site checks](https://learn.microsoft.com/en-us/legal/microsoft-edge/privacy#smartscreen) and [download checks](https://learn.microsoft.com/en-us/legal/microsoft-edge/privacy#smartscreen-for-downloads). Astra requests [reputation checking](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2settings8) and leaves download prompts and warnings to the runtime. Treat unfamiliar downloads cautiously even when no warning appears.

The optional Encrypted sync command writes a passphrase-encrypted age file to a location you choose. Anyone with the file and passphrase can read the exported bookmarks, open addresses and appearance preferences. Use a trusted destination. The standalone website shortcut stores the origin and launches separate site storage.

Page translation submits the approved page URL to Google Translate. Reverse image search submits the approved image URL to TinEye. Review the address before confirming. Local QR codes encode the address for anyone who can see the screen.

Astra has no first-party analytics, advertising, cloud sync or crash upload service. [WebView2 collects required diagnostic data](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy). Optional collection follows the Windows diagnostic data setting under **Settings → Privacy & security → Diagnostics & feedback** on Windows 11. The engine requests custom crash reporting to suppress WebView2's default crash upload. Local crash dumps may contain private data. Windows and managed-device policies can affect these services.

Suggestions use local tabs, history and bookmarks. Submitting a search sends the query to the selected provider. Visiting or restoring a page contacts the site and potentially third parties it uses. Installed extensions can make their own requests. Tracking prevention starts at **Balanced** and can be adjusted in **Settings → Privacy and security**. It cannot prevent all tracking.

**Translate text** is an optional network service. Opening the dialog collects a limited selection from the top document for local review. A page can influence that text. Pressing **Translate** submits the visible text and language pair in an HTTPS query to [MyMemory](https://mymemory.translated.net/doc/spec.php), subject to its [service limits](https://mymemory.translated.net/doc/usagelimits.php). The provider can see the query and network address. Astra disables redirects, cookies and automatic authentication for this request and keeps translated text out of the browser history. Do not submit secrets or personal data. The command is disabled in private browsing.

## Optional local inspection

The built-in Settings tab and new tab page are native browser views. Their controls and landscape backgrounds run locally. Typing `astra://settings` into the address field opens Settings. Web content receives no new navigation scheme or script bridge. A direct tab or window close skips the generic page-edit check. Save work before closing.

At document start Astra attempts to register a local, read-only sleep eligibility flag. It records no form values, URLs or keystrokes. A top-level script, edit or detected DOM replacement permanently vetoes unloading for that document. The page can observe the flag. Missing setup also prevents suspension. Eligibility is advisory and cannot guarantee recovery of unsaved work. Restoring an unloaded page sends a new navigation request.

Tab previews use a scaled capture of the visible viewport. The in-memory preview can include sensitive page content. Private windows skip tab captures. Disable previews in **Settings → System and performance** to clear the cache and stop further captures.

The playback dialog requests a one-time media snapshot from the chosen WebView through its local DevTools interface. The dialog uses a fixed set of decoder and output labels. It has no network listener. The automatic floating option checks the old tab for a playing video during a foreground tab switch. These script observations are advisory and pages can influence them.

Host filtering is off by default. Enabling it routes page resource requests through an in-process WebView2 handler. It compares parsed HTTP and HTTPS hosts locally. This is a content preference with limited coverage. Site cookies reads names, domains, paths and flags from the profile's cookie manager, leaving values unread. Deleting a shared cookie affects other pages that use it. The native dialog checks the active page again after confirmation.

The native site banner uses [WebView2 notification events](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2_24) after the runtime makes its permission decision. Astra neither grants permission automatically nor fetches notification images. It checks the sender origin against the tab, bounds title and body text, removes directional control characters and throttles delivery. One banner is visible at a time. Clicking Open reports the click to the sending page and can activate that tab. Websites control the content and their response to a click. Treat unexpected requests cautiously. Older runtimes without the event interface may display their own UI.

When Task Manager opens, a local worker can query [Windows process metadata](https://learn.microsoft.com/en-us/windows/win32/cimwin32prov/win32-process) to distinguish network services and extension renderers. Queries are limited to WebView2 renderer and utility process IDs reported for this environment. The worker checks process creation times and retains only the roles and process keys. Command lines stay out of the display, cache and logs.

## Web content and trusted controls

| Boundary | Protection and remaining limits |
| --- | --- |
| Processes | Before opening a browser profile, Astra requires Windows to enforce no-read-up, no-write-up and no-execute-up on its process and primary-token objects. These mandatory rules restrict lower-integrity callers. Astra also verifies image-loading and legacy extension-point mitigations. Before navigation, tabs and extension panels check the live WebView2 broker's executable name, account, Windows session and privileges, then confirm the controller still reports that process. If Astra's token has restricting SIDs or mandatory no-write-up, its broker must retain the respective protection. The restricting SID check verifies presence. Astra and the WebView2 broker run under their Windows tokens and retain access to resources granted to those tokens. For regular browsing, launch Astra from the Start menu or File Explorer without elevation. WebView2 manages Chromium's [renderer sandbox](https://chromium.googlesource.com/chromium/src/+/main/docs/design/sandbox.md) and [site isolation](https://chromium.googlesource.com/chromium/src/+/main/docs/process_model_and_site_isolation.md). |
| Native interface | The Win32 address control and site dialogs are outside the page. Host objects and WebView web messaging are disabled. Browser commands use native events. Page titles, content and script results remain untrusted. A page can draw imitation controls, particularly in fullscreen. Exit fullscreen and check **Site information** before acting on a sensitive request. |
| Navigation | Inferred web addresses prefer HTTPS. Explicit HTTP and HTTP links are allowed. This leaves unencrypted traffic possible. Top-level navigation rejects unsupported schemes and embedded username or password fields. Astra cancels direct external launches. A top-level user gesture can request a one-time confirmation for mailto, tel, sms, discord, spotify, zoommtg, msteams or slack. Cancel is the default. Unsolicited pop-ups are blocked by default. Approved URLs open separately, which can break forms or sign-ins that require an opener window. |
| Certificates | WebView2 performs TLS validation. Astra installs no certificate bypass. An HTTPS address alone does not establish a valid connection or a trustworthy site. The optional certificate view uses public connection metadata from the active WebView and can be unavailable. Its DevTools monitoring calls start and stop event delivery without overriding certificate checks. |
| Permissions | WebView2 handles permission requests. **Site information → Site permissions** uses the current origin, including scheme and non-default port. It can request Ask, Block or Allow for camera, microphone, location, notifications and clipboard reading. Ask restores the runtime default. The source is rechecked before changing a stored decision. Screen selection and sharing depend on the runtime and OS. On supported runtimes [ScreenCaptureStarting](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2screencapturestartingeventargs) can block new screen sharing requests by top-level origin, including requests forwarded from frames. Ask leaves the native chooser in control. Changing the setting cannot stop a current capture or grant access. |

The optional `--require-unelevated` browser launch checks the native primary token before opening a profile or initializing WebView2. It requires medium integrity or lower and refuses tokens with elevation or UIAccess. Astra also requires the WebView2 broker to run at or below the host's privilege level. Both processes retain the access granted to their Windows tokens. [Windows token information](https://learn.microsoft.com/windows/win32/api/winnt/ne-winnt-token_information_class)

These boundaries follow [Microsoft's WebView2 security guidance](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/security) and [profile permission API](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2profile4). Developer tools can inspect sensitive content in the selected Astra tab. Never paste untrusted code into them or share unredacted diagnostics.

## Local storage and private browsing

- **Windows Sandbox browsing** places Astra and its WebView2 process group inside a disposable Windows guest. The preparer maps a single staging folder read-only to the guest and initializes it with `astra.exe`. The configuration requests Protected Client mode and disables clipboard, microphone, camera, printer and vGPU redirection. Before launching Astra with a guest-local private profile, guest startup checks the copied executable against the SHA-256 recorded at preparation. Verify the release before staging. If you use `-StagingParent`, choose a private local directory because the generated configuration and staging folder inherit its permissions. Networking is enabled by default and can expose local network resources. `-Offline` requests disabled guest networking and requires WebView2 Evergreen to be available in the guest at startup. Windows Sandbox policies and the installed client determine effective isolation. Close the guest to discard its profile and downloads. [Windows Sandbox configuration](https://learn.microsoft.com/windows/security/application-security/application-isolation/windows-sandbox/windows-sandbox-configure-using-wsb-file)
- **Regular profiles** default to `%LOCALAPPDATA%\Astra\profiles\<name>`. The portable launcher uses a `profile` data root beside the executable. Each named profile has its own WebView2 folder for cookies, cache and site storage. Astra checks the requested and effective engine folder, rejects redirected profile paths and uses a session writer lock. Profiles isolate browser state within the same Windows account. Other software running as that user may be able to read these files.
- **Session recovery** uses `session.sqlite3` for settings, window and tab state, recently closed items, bookmarks, history, extension inventory and the latest import rollback point. `session-backups.sqlite3` retains up to five snapshots. A damaged database can be retained as `session-unreadable.sqlite3`. An unclean exit can trigger a recovery prompt. Skip restoration if a page repeatedly crashes.
- **URL redaction** runs on the copies sent to SQLite for normal saves and import checkpoints. It removes recognized credential fields from saved tab, history, bookmark and home addresses. Affected tab and link titles are cleared. Restored links may therefore differ from the originals. Secrets can still occur in paths, unfamiliar parameter names, titles, exported files, screenshots or the engine's own records. The application database and recovery copies are ordinary SQLite files without application-level encryption. Keep profiles on a protected local drive, outside shared or synced folders. Avoid passing sensitive links on the command line.
- **Private browsing** starts with separate application state, no regular session store and extensions off. It creates a fresh directory under the data root's `private` folder and requires the runtime to confirm [InPrivate mode](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/multi-profile-support) before navigation. Cleanup runs on normal exit and may leave files after a crash or a persistent file lock. Private browsing cannot hide network activity from sites or administrators, prevent Microsoft service requests, or remove saved downloads, screenshots and clipboard contents.

### Clearing data

**Site information → Clear site data** requests storage removal for the displayed origin through the active Astra WebView. It may sign you out. If the origin changes, reopen the dialog. This action has no automatic fallback to clearing every site. Review permission decisions separately.

**Ctrl+Shift+Delete** and **Settings → Privacy and security → Clear browsing data** ask for confirmation. If the profile has no open WebView, Astra creates a temporary hidden controller after confirmation without navigating to a website. The command requests [WebView2 clearing](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/clear-browsing-data) for site data, disk cache, browsing history and download history. After the runtime reports success, Astra clears native history and recently closed items, saves the remaining state, then removes the import checkpoint, recovery snapshots and quarantined database. These steps can fail separately. Open tabs and bookmarks remain. Active pages can create fresh entries and later saves can create new backups.

Clearing just the history list can leave copies in a saved session. Downloaded files, local exports and operating-system backups require separate handling. The Windows uninstaller preserves the browsing profile.

## Optional Windows playback controls

Sharing playback with Windows is a per-document choice in regular profiles. It sends the current title, artist and play state to Windows. Media-session clients may display these fields. Navigation or disconnection ends sharing. Windows commands are pinned to that session and are not routed to another tab.

## Sign-in, migration and extensions

WebView2 manages sessions created by signing in within Astra. Password saving and general autofill are off by default. In a regular profile, **Tools → Passwords and autofill → Turn on WebView2 password saving** asks for confirmation and stores the choice in that profile. On supported sign-in forms, WebView2 can offer to save or update a password. WebView2 handles the prompt, storage and autofill. Turning off password saving stops new save prompts. Previously saved entries can still autofill until you use **Remove saved WebView2 passwords**. Windows Credential Manager and password manager extensions manage their own entries.

**Turn on WebView2 general autofill** is a separate opt-in to save and suggest form entries such as names, addresses, email addresses and phone numbers. Turning it off stops new saves and suggestions. **Remove saved WebView2 form data** clears those entries for the current profile. Private and Windows Sandbox guest profiles keep both preferences off. [WebView2 profile preferences](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2profile6)

Astra has no credential vault, custom cryptography or automatic login migration. The Site information check uses the page’s secure-context status and WebAuthn platform availability in an isolated script context. It does not enumerate credentials. Opening Windows passkey settings requires a separate confirmation. WebView2 and Windows handle actual credential ceremonies. Successful registration, sign-in and third-party password managers require separate verification.

[Google authentication can be blocked in embedded WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/browser-features#google-authentication). **Open in default browser** passes the current web address to Windows, including its query and fragment. The receiving browser can record it in ordinary history. Astra asks for confirmation when leaving private browsing. For a sensitive redirect, open the provider's home page directly in a supported browser. Its authenticated session stays there.

The [Chrome and Edge migration companion](extensions/companion/README.md) reads regular windows with the tabs and tab groups permissions. Bookmarks, history and extension inventory require optional access. It creates a local JSON export. It does not request cookies, password databases, encryption keys or debugging access. Both the exporter and importer filter recognized authentication parameters, but an arbitrary URL or title may still carry sensitive information. Keep the file local, review the preview and remove the file once migration is verified. Remove the companion when finished to revoke its access. Restoring imported pages causes normal web requests.

Extension support starts off and requires a restart to enable. Only install a trusted publisher's unpacked folder that other users cannot modify. The manager compares declared permissions and site access with a fresh review before requesting installation. This comparison cannot verify executable code or publisher identity. [WebView2 runs the extension immediately and references the original folder](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2profile7). Updates require manual review and reinstallation. An imported inventory never authorizes installation.

Astra remembers the installed ID and reviewed relative options and popup paths. The manager checks the profile and enabled inventory before displaying these pages. Their controllers are separate from ordinary tabs and block external navigation, additional windows and downloads. These restrictions do not constrain independently running background scripts. Reinstall after reviewing changes.

## Security updates

| Component | What to do |
| --- | --- |
| WebView2 Runtime | Microsoft services the shared Evergreen Runtime. Open **About Astra and updates** to compare the running and installed versions locally. Save work, close all Astra windows and restart to load a newly installed runtime. A continuously running environment can retain older code. Managed or offline machines may need administrator action. [Evergreen distribution](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution), [WebView2 release notes](https://learn.microsoft.com/en-us/microsoft-edge/webview2/release-notes/), [Microsoft Edge security updates](https://learn.microsoft.com/en-us/deployedge/microsoft-edge-relnotes-security) |
| Astra | In a regular window, choose **About Astra and updates → Check for Astra updates** or **Turn on automatic downloads**. Save your work before starting Setup. For portable copies, extract the ZIP into a fresh folder. [Official releases](https://github.com/FahadArfin/Astra-Browser/releases) |
| Extensions | Check publisher advisories and updates independently. Disable or remove an extension if its origin, permissions or ongoing maintenance are uncertain. |

**Maintainer procedure.** Review new engine advisories and [RustSec advisories](https://rustsec.org/) against the installed runtime and locked dependencies. Prioritize actively exploited and critical issues. Pause affected deployments until a fix or safe mitigation is verified. Review the dependency changes, rebuild with the locked dependency set and validate the exact package in fresh profiles. Exercise certificate failures, permissions, navigation, private isolation, migration, restore, upgrade and uninstall. Record the tested runtime and package hashes.

Astra checks the latest stable GitHub release on request. Opting into automatic downloads also checks shortly after startup and every six hours while the regular profile runs. Private windows skip these checks. A separate WinHTTP session uses HTTPS without browser credentials or cookies. It reads release metadata at api.github.com, downloads only a newer matching Windows package from github.com and allows one redirect to release-assets.githubusercontent.com. The latest download stays in the profile’s Updates folder. Astra checks the file against GitHub’s SHA-256 digest and checks the Windows Internet zone marker before staging it and before showing its folder in File Explorer. Independently verify the publisher before opening the package. Save your work, close Astra, install manually, and reopen Astra. The command below reads release metadata only.

Run the same check without opening a browser or profile. In PowerShell, pipe the Windows GUI executable's standard output to wait for it to complete. The command returns exit code 0 when it can report a valid release comparison and 1 on failure.

```powershell
.\astra.exe --check-for-updates | Out-Host
```

For a publisher-signed release, use a trusted copy of the source preparation script in PowerShell 7.3 or later on Windows. Supply the version you are running, the latest stable version you reviewed, an existing local NTFS download directory and an independently obtained publisher certificate fingerprint.

```powershell
.\packaging\prepare-update.ps1 -CurrentVersion $installedVersion `
    -Version $reviewedVersion -Package Portable -Destination $downloadDirectory `
    -PublisherCertificateSha256 $trustedPublisherFingerprint
```

Choose `Setup` for the installer or `Portable` for the ZIP. Confirm the operation after reviewing the version and destination. The script verifies the publisher signature and compares the signed package digest with GitHub's release metadata before it downloads the package. It checks the downloaded bytes, records the Windows Internet security zone and places the result and rollback instructions in a new directory. It prepares files for manual installation. Unsigned evaluation releases use the existing GitHub release page and file-integrity procedure.

Before installing, keep the previous verified package and back up the profile with all Astra windows closed. A regular profile defaults to `%LOCALAPPDATA%\Astra`. A portable profile lives beside the application, and `--data-dir` selects a custom location. For a portable update, extract into a fresh folder. To roll back, close the newer Astra, keep its data separately, and open the previous verified version with a copy of the pre-update profile. A newer build may change how it stores data. Treat the profile backup as private.

The local packaging script generates `SHA256SUMS`. Maintainers with a publisher certificate and its signing key available through a Windows certificate provider can pass the certificate as `-ManifestSigner` to `packaging/package.ps1`. The script produces `SHA256SUMS.p7s` alongside the checksums and verifies the signed file set before and after copying it to the distribution directory. Distribute both metadata files with the reviewed assets. Publish the publisher certificate's SHA-256 fingerprint through a separately trusted channel. Coordinate fingerprint changes when rotating the certificate.

For a release with publisher-signed checksums, save the four distribution files, `SHA256SUMS` and `SHA256SUMS.p7s` to one directory. Use a trusted copy of Astra's source verification script and supply the expected release version and independently obtained publisher fingerprint.

```powershell
.\packaging\verify-release.ps1 -DistDir .\downloads -Version $expectedVersion -PublisherCertificateSha256 $trustedPublisherFingerprint
```

To verify just the Setup or portable ZIP, place that file and both metadata files in the same directory and pass its exact release file name.

```powershell
.\packaging\verify-release.ps1 -DistDir .\downloads -Version $expectedVersion `
    -PublisherCertificateSha256 $trustedPublisherFingerprint `
    -FileName "Astra-Browser-$expectedVersion-win-x64-portable.zip"
```

The verifier uses the supplied fingerprint as its trust anchor and checks the signature and the complete manifest. By default it verifies all four release files. With `-FileName` it verifies only that file's contents. Maintain the trusted fingerprint independently of the downloads, including replacing it when the certificate expires or is revoked. Windows Authenticode is a separate check. Before public distribution, use a trusted publisher identity, [sign and timestamp the binaries](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool) and verify those signatures. Never suppress a Windows reputation warning to install an unverified package.

## Reporting a concern

Report privately to the project owner. Include the Astra build, Windows and WebView2 versions, expected behavior and minimal steps using a disposable profile. Omit personal URLs, exported sessions, credentials, database files, crash dumps and identifying screenshots.
