//! WebView2 media and lifecycle operations on the controller's UI thread.
//! Page observations are advisory. The owner must also check the tab's current
//! navigation, visibility, permissions, transfers and keep-awake settings.

use serde::Deserialize;
use std::{cell::Cell, rc::Rc, sync::OnceLock};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, TrySuspendCompletedHandler,
};
use windows::core::{w, Interface, BOOL, HSTRING};

mod playback_color;

#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Only a fresh, successful probe_sleep can authorize sleep.
    pub safe_to_sleep: bool,
    pub playing: bool,
    pub has_video: bool,
    pub summary: String,
    pub scroll: Option<i32>,
}

/// Read only the top-level vertical offset. An in-progress restore retains
/// its original target until the viewport arrives and settles.
pub const SCROLL_SAMPLE: &str = r#"
    () => {
        try {
            const root = document.scrollingElement;
            if (root && !document[Symbol.for('astra.scrollRestore')]) {
                const y = window.scrollY;
                const available = Math.max(0, root.scrollHeight - root.clientHeight);
                if (Number.isFinite(y) && y >= 0 && y <= 2147483647 && y <= available + 1) {
                    return Math.round(Math.min(y, available));
                }
            }
        } catch {
            // An unavailable offset should not interfere with lifecycle checks.
        }
        return null;
    }
"#;

// A restored feed may need to reach its current end several times to load more.
// Back off when progress stalls and spend the retry budget only while visible.
const RESTORE_SCROLL: &str = r#"
    (url, target) => {
        if (!document.scrollingElement || location.href !== url || window.scrollY !== 0
            || navigator.userActivation?.hasBeenActive) return;

        const restoreKey = Symbol.for('astra.scrollRestore');
        if (document[restoreKey]) return;
        let expectedY = 0;
        let lastReached = -1;
        let settleUntil = 0;
        function availableY() {
            const root = document.scrollingElement;
            return root ? Math.max(0, root.scrollHeight - root.clientHeight) : null;
        }
        function positionMatches() {
            const currentY = window.scrollY;
            if (Math.abs(currentY - expectedY) <= 1) return true;
            const available = availableY();
            // Layout can shrink the document and clamp our last position.
            if (available === null || available >= expectedY
                || Math.abs(currentY - available) > 1) return false;
            expectedY = currentY;
            lastReached = -1;
            settleUntil = 0;
            return true;
        }
        function advance() {
            const available = availableY();
            if (available === null) return false;
            const next = Math.min(target, available);
            if (next !== lastReached && next > expectedY) {
                window.scrollTo({ left: window.scrollX, top: next, behavior: 'instant' });
                expectedY = window.scrollY;
                // A startup overlay can block scrolling without changing document height.
                lastReached = Math.abs(next - expectedY) <= 1 ? next : -1;
            }
            return Math.abs(target - expectedY) <= 1;
        }

        let started = performance.now();
        let lastProgress = started;
        let pausedAt = document.hidden ? started : null;
        let delay = 160;
        const listeners = new AbortController();
        const options = { capture: true, passive: true, signal: listeners.signal };
        document[restoreKey] = true;
        let timer;
        function stop() {
            clearTimeout(timer);
            listeners.abort();
            delete document[restoreKey];
        }
        function retry() {
            if (document.hidden) return;
            const now = performance.now();
            if (now - started >= 20000 || now - lastProgress >= 5000
                || location.href !== url || !positionMatches()) {
                stop();
                return;
            }

            const previousY = expectedY;
            const reached = advance();
            if (expectedY > previousY) {
                lastProgress = now;
                delay = 160;
            } else if (!reached) {
                delay = Math.min(delay * 2, 1000);
            }
            if (reached) {
                // A lazy feed can briefly reach the target before its placeholders collapse.
                settleUntil ||= now + 500;
                if (now >= settleUntil) {
                    stop();
                    return;
                }
                timer = setTimeout(retry, Math.min(160, settleUntil - now));
                return;
            }
            settleUntil = 0;
            timer = setTimeout(retry, delay);
        }
        function visibilityChanged() {
            clearTimeout(timer);
            const now = performance.now();
            if (document.hidden) {
                pausedAt ??= now;
                return;
            }
            if (pausedAt !== null) {
                const hiddenFor = now - pausedAt;
                started += hiddenFor;
                lastProgress += hiddenFor;
                if (settleUntil) settleUntil += hiddenFor;
                pausedAt = null;
            }
            retry();
        }

        for (const type of ['wheel', 'pointerdown', 'touchstart', 'keydown']) {
            window.addEventListener(type, event => { if (event.isTrusted) stop(); }, options);
        }
        document.addEventListener('scroll', event => {
            if (event.isTrusted && event.target === document && !positionMatches()) stop();
        }, {
            passive: true, signal: listeners.signal,
        });
        window.addEventListener('pagehide', stop, options);
        window.addEventListener('popstate', stop, options);
        window.addEventListener('hashchange', stop, options);
        window.navigation?.addEventListener('navigate', event => {
            if (!event.destination.sameDocument || event.destination.url !== url) stop();
        }, options);
        document.addEventListener('visibilitychange', visibilityChanged, options);
        if (!document.hidden) retry();
    }
"#;

/// Apply a saved top-level vertical offset to the matching document only.
/// Let the site's media player keep control of playback position.
pub fn restore_scroll(core: &ICoreWebView2, url: &str, offset: i32) {
    if offset <= 0 {
        return;
    }
    let Ok(url) = serde_json::to_string(url) else {
        return;
    };
    // ExecuteScript can activate the document, making a fresh load look like
    // the user already interacted with it. Keep the early-input veto intact.
    let args = serde_json::json!({
        "expression": format!("({RESTORE_SCROLL})({url}, {offset})"),
        "userGesture": false,
        "returnByValue": true,
        "silent": true,
        "allowUnsafeEvalBlockedByCSP": false
    });
    let args = HSTRING::from(args.to_string());
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        let _ = core.CallDevToolsProtocolMethod(w!("Runtime.evaluate"), &args, &done);
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Command {
    PlayPause,
    Play,
    Pause,
    Stop,
    SeekForward,
    SeekBack,
    NextTrack,
    PreviousTrack,
    VolumeUp,
    VolumeDown,
    SetVolume(u8),
}

// Only the small, static subset with document-start clearance can sleep.
// Complex pages may have invisible state, so at most request a memory hint.
// The probe is read-only. No form contents are returned to the host.
const SLEEP_PROBE: &str = r#"
(sampleScroll, lightweightX = false) => {
    if (document.visibilityState !== 'hidden' || document.readyState !== 'complete'
        || document.designMode !== 'off' || !document.body || document.hasFocus()
        || window.onbeforeunload || window.__rustBrowserUnedited !== true
        || document.pictureInPictureElement
        || window.documentPictureInPicture?.window || document.fullscreenElement) return null;
    const session = navigator.mediaSession;
    if (session?.metadata || session?.playbackState !== 'none') return null;

    // Detect mounted chat during the bounded scan even if the site's SPA
    // changed routes while leaving its chat panel connected.
    let youtubeChat = false, youtubeWatch = false, youtubeLive = false, twitchChat = false;
    let kickBlockers = '';
    const page = window.location;
    if (page?.protocol === 'https:' && !page.port) {
        const host = page.hostname.replace(/\.$/, '');
        const youtubePlayer = ['www.youtube.com', 'm.youtube.com', 'youtube.com'].includes(host);
        youtubeChat = youtubePlayer || host === 'studio.youtube.com';
        youtubeWatch = youtubePlayer && (page.pathname === '/watch' || page.pathname === '/watch/');
        youtubeLive = youtubePlayer && /^\/live\/[A-Za-z0-9_-]+\/?$/.test(page.pathname);
        twitchChat = ['www.twitch.tv', 'm.twitch.tv', 'twitch.tv', 'dashboard.twitch.tv'].includes(host);
        if (host === 'kick.com' || host === 'www.kick.com') {
            kickBlockers = ',#channel-chatroom [data-testid="chat-input"]';
            // A signed-out viewer can still receive live messages. Kick's
            // replay pages share the message list, so only use it on channel
            // and channel chat routes. An active composer can survive routing.
            if (/^\/[A-Za-z0-9_-]+(?:\/chatroom)?\/?$/.test(page.pathname)) {
                kickBlockers += ',#channel-chatroom #chatroom-messages';
            }
        }
    }

    // A pagehide/unload callback cannot run from a memory target change.
    // Never suspend such pages, even with static clearance.
    const exitHandler = !!(window.onpagehide || window.onunload);

    // A single same-origin YouTube replay frame may share a low memory
    // target with its paused page. It must pass the same bounded scan.
    const frames = window.frames.length;
    if (frames && (frames !== 1 || !youtubeWatch)) return null;
    function replayDocument(frame) {
        const container = 'ytd-live-chat-frame,ytm-live-chat-frame';
        if (frame.hasAttribute('srcdoc')
            || !(frame.closest(container) || frame.getRootNode().host?.closest(container))) return null;
        const child = frame.contentDocument;
        const view = child?.defaultView;
        if (!view || view.location.origin !== page.origin
            || view.location.pathname !== '/live_chat_replay' || child.URL !== frame.src
            || child.visibilityState !== 'hidden' || child.readyState !== 'complete'
            || child.designMode !== 'off' || !child.body || child.hasFocus()
            || view.frames.length || view.onbeforeunload || view.onpagehide || view.onunload
            || child.pictureInPictureElement || view.documentPictureInPicture?.window
            || child.fullscreenElement) return null;
        const media = view.navigator.mediaSession;
        return !media?.metadata && media?.playbackState === 'none' ? child : null;
    }

    // A results page may mirror its committed query in the search box.
    // Compare locally, once per probe. No trust in the site for any other
    // check, including the rest of the tree and muted preview players.
    let query;
    function committedSearch(el) {
        if (!el.value.length || el.value.length > 2048
            || (el.defaultValue.length && el.defaultValue !== el.value)) return false;
        if (query === undefined) {
            query = null;
            const loc = window.location;
            if (!loc || loc.search.length > 8192) return false;
            const youtube = ['https://www.youtube.com', 'https://m.youtube.com',
                'https://youtube.com'].includes(loc.origin) && loc.pathname === '/results';
            const twitch = ['https://www.twitch.tv', 'https://twitch.tv'].includes(loc.origin)
                && loc.pathname === '/search';
            if (!youtube && !twitch) return false;
            const values = new URLSearchParams(loc.search).getAll(youtube ? 'search_query' : 'term');
            if (values.length === 1) query = values[0];
        }
        return el.value === query && (el.type === 'search' || el.name === 'search_query'
            || el.matches('[role~="searchbox" i],[role~="combobox" i]'));
    }

    // With preload=none a feed can select a resource without requesting
    // even its metadata. Limit this case to a dormant muted video. Never
    // start a request, decode a frame, pause a player or modify the source.
    function dormantPreview(el) {
        return el instanceof HTMLVideoElement && el.preload === 'none'
            && el.autoplay === false && el.muted === true && el.ended === false
            && el.readyState === HTMLMediaElement.HAVE_NOTHING
            && el.networkState === HTMLMediaElement.NETWORK_IDLE
            && el.currentSrc.startsWith('https://') && el.currentTime === 0
            && el.played.length === 0 && el.buffered.length === 0
            && el.getVideoPlaybackQuality().totalVideoFrames === 0;
    }

    // Never treat an incomplete scan as clearance. Count text and comment
    // nodes too, and share both limits across all open shadow trees.
    let blockers = 'iframe,frame,object,embed,canvas,select,progress,[contenteditable],[shadowrootmode]'
        + kickBlockers;
    if (twitchChat) {
        blockers += ',.chat-room,[data-a-target="chat-room-component-layout"],[data-a-target="chat-scroller"]'
            + ',[data-test-selector="chat-scrollable-area__message-container"]';
    }
    const roots = [document];
    let remaining = 65536, elements = 0;
    let canSleep = !lightweightX && !frames && !exitHandler && window.__rustBrowserSleepClear === true;
    let replay = null;
    while (roots.length) {
        const root = roots.pop();
        const inReplay = replay !== null && (root === replay || root.ownerDocument === replay);
        const element = inReplay ? replay.defaultView.Element : Element;
        const walker = document.createTreeWalker(root);
        for (let el; (el = walker.nextNode());) {
            if (--remaining < 0) return null;
            if (!(el instanceof element)) continue;
            if (++elements > 32768) return null;
            // EditContext can attach a native editing session to a plain element.
            if (el.editContext) return null;
            const name = el.localName;
            if (name === 'iframe' && frames && !replay) {
                replay = replayDocument(el);
                if (!replay) return null;
                roots.push(replay);
                continue;
            }
            // On an opted-in X timeline the empty inline composer may coexist
            // with a LOW target. Never authorize suspension or discard here.
            const emptyComposer = lightweightX && name === 'div' && el.isContentEditable
                && el.getAttribute('role') === 'textbox' && el.getAttribute('data-testid') === 'tweetTextarea_0'
                && root.activeElement !== el && !el.shadowRoot && !el.hasAttribute('shadowrootmode')
                && el.textContent === '' && !el.querySelector('img,video,audio,[data-contents="false"]');
            if (typeof name !== 'string' || (el.matches(blockers) && !emptyComposer)) return null;
            if (youtubeChat) {
                // A live composer can outlast the player and its live flags.
                if (name === 'yt-live-chat-message-input-renderer') return null;
                if (name === 'ytd-live-chat-frame' || name === 'ytm-live-chat-frame') {
                    if (youtubeLive || el.hasAttribute('is-live')) return null;
                } else if ((name === 'ytd-watch-flexy'
                    && (el.hasAttribute('is-live') || el.hasAttribute('is-live-now')))
                    || (el.id === 'movie_player' && el.classList.contains('ytp-live'))) {
                    // A live MSE stream can report a finite duration, even
                    // when the player exposes no chat or native audio.
                    return null;
                }
            }
            const shadow = el.shadowRoot;
            if (shadow) {
                canSleep = false;
                roots.push(shadow);
            }
            if (inReplay) {
                // Replay frames do not have the top document's edit watch.
                if (el.matches('form,input,textarea,audio,video,[is],'
                    + '[role~="textbox" i],[role~="searchbox" i],[role~="combobox" i]')) return null;
                continue;
            }
            // A live transcript can receive messages with no visible player
            // or composer. aria-live="off" only suppresses announcements.
            // Check the primary role while retaining the bounded shadow scan.
            const hasRole = el.hasAttribute('role');
            if (hasRole && /^[\t\n\f\r ]*log(?:[\t\n\f\r ]|$)/i.test(el.getAttribute('role'))) return null;
            if (name === 'input') {
                canSleep = false;
                if (!(el instanceof HTMLInputElement) || root.activeElement === el) return null;
                if (el.type === 'text' || el.type === 'search') {
                    if ((el.value.length || el.defaultValue.length) && !committedSearch(el)) return null;
                } else if (el.type === 'checkbox' || el.type === 'radio') {
                    if (el.indeterminate || el.checked !== el.defaultChecked) return null;
                } else if (!['hidden', 'submit', 'button', 'reset'].includes(el.type)) return null;
            } else if (name === 'textarea') {
                canSleep = false;
                if (!(el instanceof HTMLTextAreaElement) || root.activeElement === el
                    || el.value.length || el.defaultValue.length) return null;
            } else if (hasRole && !emptyComposer
                && el.matches('[role~="textbox" i],[role~="searchbox" i],[role~="combobox" i]')) {
                // Collapsed filter menus often wrap a separate input. The
                // input and any shadow descendants still need their own scan.
                canSleep = false;
                if (root.activeElement === el || el.isContentEditable
                    || el.matches('[role~="textbox" i],[role~="searchbox" i]')
                    || el.getAttribute('aria-expanded') !== 'false') return null;
            }
            if (name === 'video' || name === 'audio') {
                canSleep = false;
                // Native silence alone misses muted playback and live previews.
                if (!(el instanceof HTMLMediaElement) || el.paused !== true || el.seeking
                    || el.srcObject !== null || el.mediaKeys || el.error
                    || (el.remote && el.remote.state !== 'disconnected')) return null;
                if (Number.isNaN(el.duration)) {
                    const empty = el.networkState === HTMLMediaElement.NETWORK_EMPTY
                        && !el.currentSrc && !el.hasAttribute('src');
                    if (!empty && !dormantPreview(el)) return null;
                } else if (!Number.isFinite(el.duration) || el.duration <= 0) return null;
            }
            if (!canSleep) continue;
            if (elements > 4096 || name === 'script' || name === 'form'
                || name.includes('-') || el.hasAttribute('is')) canSleep = false;
            if (canSleep && el.hasAttributes()) {
                if (el.attributes.length > 128) return null;
                if (el.getAttributeNames().some(attr => /^on/i.test(attr))) canSleep = false;
            }
        }
    }
    if (!elements || (frames && (!replay || youtubeLive))) return null;
    if (!canSleep) return { target_only: true };
    return { sleep_scroll: sampleScroll() };
}
"#;

// Keep control and statistics on the same source. PiP and fullscreen reflect
// explicit user intent. On ordinary pages a visible player can remain primary
// when paused, even if a muted teaser elsewhere in the page is still running.
pub(crate) const PRIMARY_PLAYER: &str = r#"
    const isPlaying = m => !m.paused && !m.ended;
    const isPreview = m => m.loop && (m.muted || m.volume === 0);
    const primaryArea = 160 * 90;
    function visibleVideoArea(m) {
        if (!(m instanceof HTMLVideoElement)
            || m.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) === false) return 0;
        const rect = m.getBoundingClientRect();
        const width = Math.max(0, Math.min(innerWidth, rect.right) - Math.max(0, rect.left));
        const height = Math.max(0, Math.min(innerHeight, rect.bottom) - Math.max(0, rect.top));
        return width * height;
    }
    function youtubeWatchPlayer() {
        if (location.pathname !== '/watch'
            || !['https://youtube.com', 'https://www.youtube.com'].includes(location.origin)) return null;
        const ids = new URLSearchParams(location.search).getAll('v');
        if (ids.length !== 1 || !/^[A-Za-z0-9_-]{11}$/.test(ids[0])) return null;
        const video = document.querySelector('ytd-watch-flexy[video-id] #movie_player video.html5-main-video');
        // The History API can change the address before the watch view updates.
        if (!(video instanceof HTMLVideoElement) || video.error || isPreview(video)
            || video.readyState < HTMLMediaElement.HAVE_METADATA
            || video.closest('ytd-watch-flexy')?.getAttribute('video-id') !== ids[0]) return null;
        return video;
    }
    function primaryPlayer(selector, eligible) {
        const pip = document.pictureInPictureElement;
        if (pip && (!eligible || eligible(pip))) return pip;
        const fullscreen = document.fullscreenElement;
        // A loaded watch player can answer without enumerating recommendations
        // or forcing a geometry read for each preview.
        const watch = youtubeWatchPlayer();
        if (watch?.matches(selector) && (!fullscreen || fullscreen.contains(watch))
            && (!eligible || eligible(watch))) return watch;
        let best = null;
        let bestRank = 0;
        let bestArea = 0;
        for (const m of document.querySelectorAll(selector)) {
            if (!(m instanceof HTMLMediaElement) || (eligible && !eligible(m))) continue;
            if (!(m.readyState || m.currentSrc || m.srcObject || m.getAttribute('src')
                || m.querySelector('source[src]'))) continue;
            const active = isPlaying(m);
            const audible = active && !m.muted && m.volume > 0;
            const area = visibleVideoArea(m);
            const preview = isPreview(m);
            let rank = 1;
            if (fullscreen?.contains(m)) rank = 6;
            else if (area >= primaryArea && !preview) rank = 5;
            else if (audible) rank = 4;
            else if (area && !preview) rank = 3;
            else if (active) rank = 2;
            if (rank > bestRank || (rank === bestRank && area > bestArea)) {
                best = m;
                bestRank = rank;
                bestArea = area;
            }
        }
        return best;
    }
"#;

/// One-shot transport routing check using the same player as the command.
pub fn hardware_probe_script() -> HSTRING {
    HSTRING::from(format!(
        "(() => {{ {PRIMARY_PLAYER} const player = primaryPlayer('video,audio');
            return !!player && isPlaying(player) && !isPreview(player); }})()"
    ))
}

/// Select before checking playback so a running teaser cannot replace a paused
/// primary player. Live streams may only have their current frame buffered.
pub fn auto_float_script() -> HSTRING {
    const PLAYING_VIDEO: &str = r#"
        if (document.fullscreenElement || document.pictureInPictureElement
            || window.documentPictureInPicture?.window) return false;
        const video = primaryPlayer('video,audio');
        if (!(video instanceof HTMLVideoElement) || video.disablePictureInPicture
            || !isPlaying(video) || isPreview(video)
            || visibleVideoArea(video) < primaryArea || video.seeking || video.playbackRate <= 0
            || video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA
            || video.videoWidth <= 0 || video.videoHeight <= 0) return false;
        const quality = video.getVideoPlaybackQuality();
        return quality.totalVideoFrames > quality.droppedVideoFrames;
    "#;
    HSTRING::from(format!("(() => {{ {PRIMARY_PLAYER} {PLAYING_VIDEO} }})()"))
}

/// Pins the shell and optional provider document for an automatic float result.
pub struct AutoFloatProbe {
    document: crate::DocumentStamp,
    provider: Option<crate::player_frame::Inspection>,
}

impl AutoFloatProbe {
    pub fn is_current(&self) -> bool {
        self.document.is_current()
            && self
                .provider
                .as_ref()
                .is_none_or(crate::player_frame::Inspection::current)
    }
}

pub fn probe_auto_float(
    view: &crate::View,
    url: &str,
    script: &HSTRING,
    handler: &ICoreWebView2ExecuteScriptCompletedHandler,
) -> windows::core::Result<AutoFloatProbe> {
    use windows::Win32::Foundation::E_ACCESSDENIED;

    let document = view.document_stamp().ok_or(E_ACCESSDENIED)?;
    let core = &view.core;
    let provider = if url.starts_with(model::player::ROOT) {
        let expected = model::player::local(url).ok_or(E_ACCESSDENIED)?.embed();
        let provider = crate::player_frame::Inspection::begin(core)?.ok_or(E_ACCESSDENIED)?;
        if provider.embed().as_deref() != Some(expected.as_str()) {
            return Err(E_ACCESSDENIED.into());
        }
        crate::player_frame::execute(core, script, handler)?;
        Some(provider)
    } else {
        unsafe { core.ExecuteScript(script, handler)? };
        None
    };
    Ok(AutoFloatProbe { document, provider })
}

// Only the user-requested statistics dialog needs codec and playback details.
const PROBE: &str = r#"
    const player = primaryPlayer('video,audio');
    const video = player instanceof HTMLVideoElement ? player : null;
    const mediaSession = navigator.mediaSession;
    const sessionState = mediaSession?.playbackState;
    const metadata = mediaSession?.metadata;
    const sessionText = (value, limit) => typeof value === 'string'
        ? value.slice(0, limit).replace(/[\uD800-\uDFFF]/gu, '\uFFFD') : '';
    const session = metadata || sessionState === 'playing' || sessionState === 'paused'
        ? {
            state: sessionState === 'playing' || sessionState === 'paused' ? sessionState : 'none',
            title: sessionText(metadata?.title, 120),
            artist: sessionText(metadata?.artist, 80),
            album: sessionText(metadata?.album, 80)
        } : null;
    const playing = player ? isPlaying(player) : sessionState === 'playing';
    const seeking = !!player?.seeking;
    const pip = !!(document.pictureInPictureElement || window.documentPictureInPicture?.window);
    const quality = video?.getVideoPlaybackQuality?.();
    const frames = quality ? [quality.droppedVideoFrames, quality.totalVideoFrames] : null;
    const volume = Number.isFinite(player?.volume)
        ? { percent: Math.round(player.volume * 100), muted: player.muted } : null;
    // A live MSE player can expose a finite duration. Use the first-party
    // YouTube player's live markers when present, without calling site APIs.
    const youtube = location.hostname === 'youtube.com' || location.hostname.endsWith('.youtube.com');
    const live = !!player && (player.duration === Infinity || (youtube && !!video
        && !!video.closest('#movie_player.ytp-live, ytd-watch-flexy[is-live] #movie_player')));
    let ahead = null;
    let buffer_coverage = null;
    let bufferSample = null;
    let behind_live = null;
    if (player) {
        const ranges = player.buffered;
        const t = player.currentTime;
        if (ranges.length && Number.isFinite(t)) {
            let total = 0;
            let behind = 0;
            let contiguous = null;
            for (let i = 0; i < ranges.length; i++) {
                const start = ranges.start(i);
                const end = ranges.end(i);
                total += end - start;
                behind += Math.max(0, Math.min(t, end) - start);
                if (t >= start && t <= end) contiguous = end - t;
            }
            ahead = contiguous === null ? null : seconds(contiguous);
            bufferSample = aheadSample(ranges, t, contiguous);
            const total_tenths = seconds(total * 10);
            const behind_tenths = seconds(behind * 10);
            if (total_tenths !== null && behind_tenths !== null) {
                buffer_coverage = {
                    total_tenths, behind_tenths, ranges: ranges.length,
                    gap_at_playhead: contiguous === null
                };
            }
        }
        if (live) {
            const seekable = player.seekable;
            // Only a contiguous seekable window has a meaningful distance.
            const last = seekable.length - 1;
            if (last >= 0 && t >= seekable.start(last)) {
                behind_live = seconds(seekable.end(last) - t);
            }
        }
    }
    let adaptation = null;
    try { adaptation = observeAdaptation(video, bufferSample, frames); } catch { /* Keep basic diagnostics available. */ }
    const test = player || document.createElement('video');
    const codecs = [
        'video/mp4; codecs="av01.0.05M.08"', 'video/webm; codecs="vp9"',
        'video/mp4; codecs="avc1.42E01E"',
        'video/mp4; codecs="hvc1.1.6.L93.B0"', 'video/mp4; codecs="hev1.1.6.L93.B0"',
        'video/mp4; codecs="hvc1.2.4.L93.B0"', 'video/mp4; codecs="hev1.2.4.L93.B0"',
        'audio/mp4; codecs="mp4a.40.2"', 'audio/webm; codecs="opus"'
    ].map(type => {
        const confidence = test.canPlayType(type);
        return confidence === 'maybe' || confidence === 'probably';
    });
    return {
        media: !!player,
        playing,
        session,
        ended: !!player?.ended,
        stream: live || !!player?.srcObject,
        live,
        seeking,
        buffering: !!player && playing && !seeking
            && player.readyState < HTMLMediaElement.HAVE_FUTURE_DATA,
        pip, codecs,
        position: seconds(player?.currentTime),
        duration: live ? null : seconds(player?.duration),
        ahead,
        buffer_coverage,
        adaptation,
        behind_live,
        volume,
        resolution: video ? [video.videoWidth, video.videoHeight] : null,
        frames,
        playback_color: playbackColor(video)
    };
"#;

// Keep the observer outside the one-shot probe scope so its callbacks do not
// capture the selected player, metadata, or other temporary diagnostics.
const PLAYBACK_WINDOW: &str = r#"
    const seconds = value => Number.isFinite(value) && value >= 0 && value < 4294967295
        ? Math.floor(value) : null;
    // TimeRanges are ordered and disjoint. Later ranges cannot fill a gap at
    // the playhead, and players such as WebRTC may expose no ranges at all.
    function contiguousAhead(ranges, time) {
        let first = 0;
        let last = ranges.length - 1;
        while (first <= last) {
            const i = first + Math.floor((last - first) / 2);
            if (time < ranges.start(i)) {
                last = i - 1;
            } else {
                const end = ranges.end(i);
                if (time <= end) return end - time;
                first = i + 1;
            }
        }
        return null;
    }
    const aheadSample = (ranges, time, ahead) => ranges.length && Number.isFinite(time)
        ? seconds((ahead ?? 0) * 10) : null;
    // Start only on inspection. One player per document, no polling or
    // frame callbacks. Intrinsic size changes can include manual switches
    // and cannot establish bitrate or the site's adaptation policy.
    const key = Symbol.for('astra.browser.playbackWindow.v1');
    const limit = 120000;
    const sameSource = (state, media) => state.src === media.currentSrc
        && (state.srcObject ? state.srcObject.deref() === media.srcObject : !media.srcObject);
    function sampleResolution(state, media, now) {
        const width = media.videoWidth;
        const height = media.videoHeight;
        if (!width || !height || (width === state.width && height === state.height)) return;
        if (state.changes < 65535) {
            const previousPixels = state.width * state.height;
            const pixels = width * height;
            state.changes++;
            if (pixels > previousPixels) state.increases++;
            if (pixels < previousPixels) state.reductions++;
        }
        // Keep only the latest three transitions. Read the playhead on change,
        // using the same event-driven sampling as the aggregate counters.
        const changes = state.recentChanges ??= [];
        if (changes.length === 3) changes.shift();
        changes.push({
            from: [state.width, state.height],
            to: [width, height],
            elapsed_ms: Math.floor(now - state.start),
            position_tenths: seconds(media.currentTime * 10),
            during_seek: state.seeking
        });
        state.width = width;
        state.height = height;
    }
    function sampleBuffer(state, sample) {
        if (sample !== null) state.minAhead = Math.min(state.minAhead ?? sample, sample);
    }
    function seekableWindow(media) {
        if (!Number.isFinite(media.duration)) return null;
        const ranges = media.seekable;
        if (ranges.length !== 1) return null;
        const start = ranges.start(0);
        const end = ranges.end(0);
        return start >= 0 && end > start && Number.isFinite(end) ? [start, end] : null;
    }
    function seekableAdvance(start, end) {
        if (!start || !end) return null;
        const left = seconds(end[0] - start[0]);
        const right = seconds(end[1] - start[1]);
        return left > 0 && right > 0 ? [left, right] : null;
    }
    function report(state, at, frames, currentWindow) {
        const pending = at - (state.waitingSince ?? at);
        let frame_delta = null;
        if (frames && state.startFrames) {
            const dropped = frames[0] - state.startFrames[0];
            const total = frames[1] - state.startFrames[1];
            if (dropped >= 0 && total > 0 && dropped <= total) frame_delta = [dropped, total];
        }
        return {
            elapsed_ms: Math.floor(at - state.start),
            changes: state.changes, increases: state.increases, reductions: state.reductions,
            start_resolution: state.startResolution,
            end_resolution: [state.width, state.height],
            recent_changes: state.recentChanges,
            waits: state.waits, wait_ms: Math.floor(state.waited + pending),
            longest_ms: Math.floor(Math.max(state.longest, pending)),
            min_ahead_tenths: state.minAhead,
            frame_delta,
            seekable_advance: seekableAdvance(state.startWindow, currentWindow)
        };
    }
    function stopObservation(state) {
        clearTimeout(state.timer);
        if (document[key] === state) delete document[key];
        state.controller.abort();
    }
    function handleObservationEvent(event) {
        const state = this;
        const m = event.currentTarget;
        if (m !== state.ref.deref()) return stopObservation(state);
        if (!event.isTrusted) return;
        const type = event.type;
        if (type === 'pause' || type === 'ended' || type === 'error'
            || type === 'emptied' || type === 'loadstart') return stopObservation(state);
        const t = performance.now();
        if (t - state.start >= limit || !m.isConnected || m.error || m.ended
            || m.paused || m.playbackRate <= 0 || document.hidden
            || !sameSource(state, m)) return stopObservation(state);
        if (type === 'seeking' || type === 'seeked') state.seeking = true;
        if (!m.seeking && (type === 'resize' || type === 'playing' || type === 'seeked')) {
            sampleResolution(state, m, t);
        }
        if (type === 'seeked') {
            // A seek inside buffered data can resume without another playing event.
            state.seeking = m.seeking;
            state.running = !m.seeking && m.readyState >= HTMLMediaElement.HAVE_FUTURE_DATA;
            return;
        }
        if (type === 'resize' || type === 'ratechange') return;
        if (!m.seeking && (type === 'playing' || (type === 'waiting' && state.running))) {
            const ranges = m.buffered;
            const time = m.currentTime;
            // A confirmed rebuffer can exhaust every range. Only count an empty
            // snapshot as zero if this player previously exposed buffered data.
            if (type === 'waiting' && !ranges.length && state.minAhead !== null) {
                sampleBuffer(state, 0);
            } else {
                sampleBuffer(state, aheadSample(ranges, time, contiguousAhead(ranges, time)));
            }
        }
        // Count one waiting episode per uninterrupted run of playback.
        // Initial loads, seeks and paused time are excluded.
        if (type === 'waiting') {
            if (!m.seeking && state.running) {
                state.waitingSince = t;
                state.waits = Math.min(65535, state.waits + 1);
                state.running = false;
            }
            return;
        }
        if (state.waitingSince !== null) {
            const duration = t - state.waitingSince;
            state.waited += duration;
            state.longest = Math.max(state.longest, duration);
            state.waitingSince = null;
        }
        state.running = !m.seeking && type === 'playing';
    }
    function observeAdaptation(target, bufferSample, frames) {
        const now = performance.now();
        const activeVideo = document.visibilityState === 'visible' && target?.isConnected
            && !target.paused && !target.error && !target.ended && target.readyState
            && target.playbackRate > 0;
        const prior = document[key];
        if (prior) {
            // Consume once. Reading a report must not start another observation.
            stopObservation(prior);
            const elapsed = now - prior.start;
            if (activeVideo && prior.ref.deref() === target && sameSource(prior, target)
                && elapsed >= 0 && elapsed < limit) {
                // The browser may have updated the dimensions before delivering resize.
                if (!target.seeking) {
                    sampleResolution(prior, target, now);
                    sampleBuffer(prior, bufferSample);
                }
                return report(prior, now, frames, prior.startWindow && seekableWindow(target));
            }
        }
        if (!activeVideo || target.seeking || !target.videoWidth || !target.videoHeight) return null;
        const controller = new AbortController();
        const options = { passive: true, signal: controller.signal };
        const source = target.srcObject;
        const url = target.currentSrc;
        const state = {
            ref: new WeakRef(target), start: now, controller, timer: 0,
            handleEvent: handleObservationEvent,
            src: url, srcObject: source ? new WeakRef(source) : null,
            startResolution: [target.videoWidth, target.videoHeight],
            width: target.videoWidth, height: target.videoHeight,
            running: target.readyState >= HTMLMediaElement.HAVE_FUTURE_DATA && target.played.length > 0,
            changes: 0, increases: 0, reductions: 0,
            recentChanges: null, seeking: false,
            waits: 0, waitingSince: null, waited: 0, longest: 0,
            minAhead: bufferSample,
            startFrames: frames,
            // Snapshot a candidate dynamic timeline only at observation endpoints.
            startWindow: (source || url.startsWith('blob:')) ? seekableWindow(target) : null
        };
        try {
            Object.defineProperty(document, key, { value: state, configurable: true });
            state.timer = setTimeout(stopObservation, limit, state);
            window.addEventListener('pagehide', state, options);
            document.addEventListener('visibilitychange', state, options);
            // A single-page player can reuse its video node across titles.
            if (window.navigation) {
                window.navigation.addEventListener('currententrychange', state, options);
            } else {
                window.addEventListener('popstate', state, options);
                window.addEventListener('hashchange', state, options);
            }
            for (const type of ['pause', 'ended', 'error', 'emptied', 'loadstart',
                'resize', 'waiting', 'playing', 'seeking', 'seeked', 'ratechange']) {
                target.addEventListener(type, state, options);
            }
        } catch {
            stopObservation(state);
            return null;
        }
        return report(state, now);
    }
"#;

// Only accept bounded, typed telemetry. Media Session text is labeled as site data.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    media: bool,
    playing: bool,
    session: Option<WebSession>,
    #[serde(default)]
    ended: bool,
    stream: bool,
    #[serde(default)]
    live: bool,
    #[serde(default)]
    seeking: bool,
    buffering: bool,
    pip: bool,
    codecs: [bool; 9],
    resolution: Option<[u32; 2]>,
    frames: Option<[u32; 2]>,
    position: Option<u32>,
    duration: Option<u32>,
    ahead: Option<u32>,
    buffer_coverage: Option<BufferCoverage>,
    adaptation: Option<Adaptation>,
    behind_live: Option<u32>,
    volume: Option<Volume>,
    playback_color: Option<playback_color::Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebSession {
    state: WebPlaybackState,
    title: String,
    artist: String,
    album: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WebPlaybackState {
    None,
    Paused,
    Playing,
}

fn media_session_text(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' |
                    '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Adaptation {
    elapsed_ms: u32,
    changes: u16,
    increases: u16,
    reductions: u16,
    start_resolution: [u32; 2],
    end_resolution: [u32; 2],
    recent_changes: Option<Vec<ResolutionChange>>,
    waits: u16,
    wait_ms: u32,
    longest_ms: u32,
    min_ahead_tenths: Option<u32>,
    frame_delta: Option<[u32; 2]>,
    seekable_advance: Option<[u32; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolutionChange {
    from: [u32; 2],
    to: [u32; 2],
    elapsed_ms: u32,
    position_tenths: Option<u32>,
    during_seek: bool,
}

impl Adaptation {
    fn valid_recent_changes(&self, changes: &[ResolutionChange]) -> bool {
        let count = usize::from(self.changes);
        if changes.len() != count.min(3) || changes.is_empty() {
            return false;
        }
        (changes.len() < count || changes[0].from == self.start_resolution)
            && changes[changes.len() - 1].to == self.end_resolution
            && changes.iter().all(|change| {
                !change.from.contains(&0)
                    && !change.to.contains(&0)
                    && change.from != change.to
                    && change.elapsed_ms <= self.elapsed_ms
            })
            && changes
                .windows(2)
                .all(|pair| pair[0].to == pair[1].from && pair[0].elapsed_ms <= pair[1].elapsed_ms)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BufferCoverage {
    total_tenths: u32,
    behind_tenths: u32,
    ranges: u32,
    gap_at_playhead: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Volume {
    percent: u8,
    muted: bool,
}

fn clock(seconds: u32) -> String {
    if seconds < 3600 {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
    }
}

fn snapshot(json: &str, audio: Option<bool>, tab_muted: Option<bool>) -> Option<Snapshot> {
    if json.len() > 3072 {
        return None;
    }
    let o: Observation = serde_json::from_str(json).ok()?;
    if o.volume.as_ref().is_some_and(|volume| volume.percent > 100) {
        return None;
    }
    let playing = o.playing || (!o.media && audio == Some(true));

    let mut parts = vec![if o.seeking {
        "Seeking"
    } else if o.buffering {
        "Buffering"
    } else if playing {
        "Playing"
    } else if o.ended {
        "Ended"
    } else if o.media {
        "Paused or ended"
    } else if o
        .session
        .as_ref()
        .is_some_and(|s| matches!(s.state, WebPlaybackState::Paused))
    {
        "Media Session paused"
    } else {
        "No top-level media"
    }
    .to_owned()];
    if o.stream {
        parts.push("Stream".into());
    }
    if o.live {
        // Live MSE sites such as Twitch can publish a synthetic seekable
        // end years in the future. Suppress uncertain offsets beyond a day.
        parts.push(
            match o.behind_live.filter(|&offset| offset <= 24 * 60 * 60) {
                Some(0) => "Live edge".into(),
                Some(seconds) => format!("Live · {} behind live edge", clock(seconds)),
                None => "Live".into(),
            },
        );
    }
    if o.pip {
        parts.push("PiP".into());
    }
    if let Some(volume) = o.volume {
        let mute = if volume.muted { " (muted)" } else { "" };
        parts.push(format!("Volume {}%{mute}", volume.percent));
    }
    if tab_muted == Some(true) {
        parts.push("Tab muted".into());
    }
    if let Some([width, height]) = o.resolution {
        if width > 0 && height > 0 {
            parts.push(format!("{width}×{height}"));
        }
    }
    if let Some([dropped, total]) = o.frames {
        parts.push(format!("{dropped}/{total} frames dropped"));
    }
    if let Some(position) = o.position {
        let mut elapsed = clock(position);
        if let Some(duration) = o.duration {
            elapsed.push_str(&format!(" / {}", clock(duration)));
        }
        parts.push(elapsed);
    }
    if let Some(ahead) = o.ahead {
        parts.push(format!("{ahead} s buffered ahead"));
    }
    if let Some(buffer) = o.buffer_coverage {
        if !o.media || buffer.ranges == 0 || buffer.behind_tenths > buffer.total_tenths {
            return None;
        }
        if buffer.gap_at_playhead {
            parts.push("No buffered range at playhead".into());
        }
        let range_label = if buffer.ranges == 1 {
            "range"
        } else {
            "ranges"
        };
        parts.push(format!(
            "Buffered media {:.1} s total ({:.1} s before playhead, {} {range_label})",
            f64::from(buffer.total_tenths) / 10.0,
            f64::from(buffer.behind_tenths) / 10.0,
            buffer.ranges,
        ));
    }
    let mut recent_changes = None;
    if let Some(sample) = o.adaptation {
        let [start_width, start_height] = sample.start_resolution;
        let [end_width, end_height] = sample.end_resolution;
        let directional_changes = u32::from(sample.increases) + u32::from(sample.reductions);
        if sample.elapsed_ms > 120_000
            || sample.wait_ms > sample.elapsed_ms
            || sample.longest_ms > sample.wait_ms
            || directional_changes > u32::from(sample.changes)
            || [start_width, start_height, end_width, end_height].contains(&0)
            || (sample.changes == 0 && sample.start_resolution != sample.end_resolution)
            || (sample.waits == 0 && sample.wait_ms != 0)
            || sample
                .recent_changes
                .as_ref()
                .is_some_and(|changes| !sample.valid_recent_changes(changes))
            || sample
                .frame_delta
                .is_some_and(|[dropped, total]| total == 0 || dropped > total)
            || sample
                .seekable_advance
                .is_some_and(|advance| advance.contains(&0))
        {
            return None;
        }
        if sample.elapsed_ms == 0 {
            parts.push(
                "Keep playing in this tab and reopen statistics within 2 minutes for buffer health, resolution changes and rebuffering".into(),
            );
        } else {
            parts.push(format!(
                "{:.1} s observed",
                f64::from(sample.elapsed_ms) / 1000.0
            ));
            if sample.changes == 0 {
                parts.push("Resolution changes 0".into());
            } else {
                parts.push(format!(
                    "Resolution changes {} ({} up, {} down, {} same pixel count) · {start_width}×{start_height} → {end_width}×{end_height}",
                    sample.changes,
                    sample.increases,
                    sample.reductions,
                    u32::from(sample.changes) - directional_changes,
                ));
            }
            parts.push(format!(
                "Rebuffers {} ({} ms total, {} ms longest)",
                sample.waits, sample.wait_ms, sample.longest_ms,
            ));
            if let Some([dropped, total]) = sample.frame_delta {
                parts.push(format!(
                    "Dropped {dropped}/{total} frames during observation"
                ));
            }
            if let Some(min_ahead) = sample.min_ahead_tenths {
                parts.push(format!(
                    "Lowest sampled buffer ahead {:.1} s",
                    f64::from(min_ahead) / 10.0,
                ));
            }
            if let Some([start, end]) = sample.seekable_advance {
                parts.push(format!(
                    "Seekable window advanced (start +{start} s, end +{end} s)"
                ));
            }
            recent_changes = sample.recent_changes;
        }
    }
    let codecs = [
        "AV1",
        "VP9",
        "H.264",
        "HEVC Main (hvc1)",
        "HEVC Main (hev1)",
        "HEVC Main 10 (hvc1)",
        "HEVC Main 10 (hev1)",
        "AAC",
        "Opus",
    ]
    .into_iter()
    .zip(o.codecs)
    .filter_map(|(name, supported)| supported.then_some(name))
    .collect::<Vec<_>>();
    if !codecs.is_empty() {
        parts.push(format!("canPlayType: {}", codecs.join(", ")));
    }
    let mut summary = parts.join(" · ");
    let has_video = o.media && o.resolution.is_some();
    if let Some(color) = o.playback_color.filter(|_| has_video) {
        color.append(&mut summary);
    }
    if let Some(changes) = recent_changes {
        use std::fmt::Write as _;

        summary.push_str("\nRecent resolution changes");
        for change in changes {
            let [from_width, from_height] = change.from;
            let [to_width, to_height] = change.to;
            let elapsed = f64::from(change.elapsed_ms) / 1000.0;
            let _ = write!(
                summary,
                "\n{from_width}×{from_height} → {to_width}×{to_height} · +{elapsed:.1} s"
            );
            if let Some(position) = change.position_tenths {
                let _ = write!(
                    summary,
                    " · media {}.{}",
                    clock(position / 10),
                    position % 10
                );
            }
            if change.during_seek {
                summary.push_str(" · after seek");
            }
        }
    }
    if let Some(session) = o.session {
        let state = match session.state {
            WebPlaybackState::Playing => "Playing",
            WebPlaybackState::Paused => "Paused",
            WebPlaybackState::None => "Unspecified playback state",
        };
        summary.push_str(&format!("\nSite Media Session · {state}"));
        for (label, value) in [
            ("Title", media_session_text(&session.title, 120)),
            ("Artist", media_session_text(&session.artist, 80)),
            ("Album", media_session_text(&session.album, 80)),
        ] {
            if !value.is_empty() {
                summary.push_str(&format!("\n{label} · {value}"));
            }
        }
    }
    Some(Snapshot {
        safe_to_sleep: false,
        playing,
        has_video,
        summary,
        scroll: None,
    })
}

// A failed COM call can return immediately without invoking the handler.
fn once<T>(callback: impl FnOnce(T)) -> impl Fn(T) + Clone {
    let pending = Rc::new(Cell::new(Some(callback)));
    move |result| {
        if let Some(callback) = pending.take() {
            callback(result);
        }
    }
}

/// Lightweight native audio activity. This also observes audio from frames.
pub fn playing_audio(core: &ICoreWebView2) -> Option<bool> {
    let audio = core.cast::<ICoreWebView2_8>().ok()?;
    let mut value = BOOL::default();
    unsafe { audio.IsDocumentPlayingAudio(&mut value) }.ok()?;
    Some(value.as_bool())
}

fn tab_muted(core: &ICoreWebView2) -> Option<bool> {
    let audio = core.cast::<ICoreWebView2_8>().ok()?;
    let mut value = BOOL::default();
    unsafe { audio.IsMuted(&mut value) }.ok()?;
    Some(value.as_bool())
}

fn execute_probe(
    core: &ICoreWebView2,
    run: impl FnOnce(&ICoreWebView2ExecuteScriptCompletedHandler) -> windows::core::Result<()>,
    read: impl Fn(&str, &ICoreWebView2) -> Option<Snapshot> + 'static,
    callback: impl FnOnce(Option<Snapshot>) + 'static,
) {
    let done = once(callback);
    let failed = done.clone();
    let view = core.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        done(status.ok().and_then(|_| read(&json, &view)));
        Ok(())
    }));
    if run(&handler).is_err() {
        failed(None);
    }
}

/// Playback diagnostics only. Never use this result to put a page to sleep.
pub fn probe(core: &ICoreWebView2, callback: impl FnOnce(Option<Snapshot>) + 'static) {
    let color_script = playback_color::SCRIPT;
    let script = HSTRING::from(format!(
        "(() => {{ {PLAYBACK_WINDOW} {color_script} return (() => {{ {PRIMARY_PLAYER} {PROBE} }})(); }})()"
    ));
    execute_probe(
        core,
        |handler| crate::player_frame::execute(core, &script, handler),
        |json, view| snapshot(json, playing_audio(view), tab_muted(view)),
        callback,
    );
}

fn sleep_snapshot(json: &str, audio: impl FnOnce() -> Option<bool>) -> Option<Snapshot> {
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum SleepObservation {
        SleepScroll(Option<i32>),
        TargetOnly(bool),
    }
    if !json.starts_with('{') || json.len() > 64 {
        return None;
    }
    let (safe_to_sleep, scroll) = match serde_json::from_str(json).ok()? {
        SleepObservation::SleepScroll(scroll) if scroll.is_none_or(|offset| offset >= 0) => {
            (true, scroll)
        }
        SleepObservation::TargetOnly(true) => (false, None),
        _ => return None,
    };
    if audio() != Some(false) {
        return None;
    }
    Some(Snapshot {
        safe_to_sleep,
        playing: false,
        has_video: false,
        summary: String::new(),
        scroll,
    })
}

/// None vetoes all actions. A result without safe_to_sleep permits only a
/// low memory target, subject to the owner's inactivity and safety checks.
/// Never reuse a previous success.
pub fn probe_sleep(
    core: &ICoreWebView2,
    capture_scroll: bool,
    lightweight_url: Option<&str>,
    callback: impl FnOnce(Option<Snapshot>) + 'static,
) {
    static X_HINT: OnceLock<HSTRING> = OnceLock::new();
    static WITH_SCROLL: OnceLock<HSTRING> = OnceLock::new();
    static WITHOUT_SCROLL: OnceLock<HSTRING> = OnceLock::new();
    let timeline = lightweight_url
        .and_then(model::navigation::web_url)
        .as_ref()
        .is_some_and(crate::lightweight_x::is_timeline);
    let script = if timeline {
        X_HINT.get_or_init(|| HSTRING::from(format!("({SLEEP_PROBE})(() => null, true)")))
    } else if capture_scroll {
        WITH_SCROLL.get_or_init(|| HSTRING::from(format!("({SLEEP_PROBE})({SCROLL_SAMPLE})")))
    } else {
        WITHOUT_SCROLL.get_or_init(|| HSTRING::from(format!("({SLEEP_PROBE})(() => null)")))
    };
    execute_probe(
        core,
        |handler| unsafe { core.ExecuteScript(script, handler) },
        move |json, view| {
            sleep_snapshot(json, || playing_audio(view)).filter(|s| !timeline || !s.safe_to_sleep)
        },
        callback,
    );
}

/// The owner must keep the controller hidden and recheck its state on completion.
pub fn suspend(
    core: &ICoreWebView2,
    still_clear: impl FnOnce() -> bool,
    callback: impl FnOnce(bool) + 'static,
) {
    let Ok(view) = core.cast::<ICoreWebView2_3>() else {
        return callback(false);
    };
    // The native audio read can service capture and navigation callbacks.
    if playing_audio(core) != Some(false) || !still_clear() {
        return callback(false);
    }
    let done = once(callback);
    let failed = done.clone();
    let handler = TrySuspendCompletedHandler::create(Box::new(move |status, suspended| {
        done(status.is_ok() && suspended);
        Ok(())
    }));
    if unsafe { view.TrySuspend(&handler) }.is_err() {
        failed(false);
    }
}

pub fn resume(core: &ICoreWebView2) {
    if let Ok(view) = core.cast::<ICoreWebView2_3>() {
        let _ = unsafe { view.Resume() };
    }
}

fn apply_memory_target(
    enable: bool,
    set: impl FnOnce(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) -> bool,
    read: impl FnOnce(&mut COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) -> bool,
) -> bool {
    let requested = if enable {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };
    // A missing write to the out parameter must not look like NORMAL (zero).
    let mut actual = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(-1);
    set(requested) && read(&mut actual) && actual == requested
}

/// True confirms the runtime's selected target only. Reclamation is asynchronous.
pub fn low_memory(core: &ICoreWebView2, enable: bool) -> bool {
    let Ok(view) = core.cast::<ICoreWebView2_19>() else {
        return false;
    };
    apply_memory_target(
        enable,
        |level| unsafe { view.SetMemoryUsageTargetLevel(level) }.is_ok(),
        |actual| unsafe { view.MemoryUsageTargetLevel(actual) }.is_ok(),
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipOutcome {
    Opened,
    Closed,
    NoVideo,
    VideoNotReady,
    PlayerDisabled,
    PolicyDisabled,
    ActivationRequired,
    Unavailable,
}

const TOGGLE_PIP: &str = r#"
    try {
        if (document.pictureInPictureElement) {
            await document.exitPictureInPicture();
            return document.pictureInPictureElement ? 'unavailable' : 'closed';
        }
        const siteWindow = window.documentPictureInPicture?.window;
        if (siteWindow && !siteWindow.closed) {
            siteWindow.close();
            return siteWindow.closed ? 'closed' : 'unavailable';
        }
        const video = primaryPlayer('video');
        if (!video) return 'no_video';
        if (video.disablePictureInPicture) return 'player_disabled';
        if (typeof video.requestPictureInPicture !== 'function') return 'unavailable';
        if (!document.pictureInPictureEnabled) return 'policy_disabled';
        if (video.readyState < HTMLMediaElement.HAVE_METADATA || !video.videoWidth)
            return 'video_not_ready';

        await video.requestPictureInPicture();
        return document.pictureInPictureElement === video ? 'opened' : 'unavailable';
    } catch (error) {
        switch (error?.name) {
            case 'NotAllowedError': return 'activation_required';
            case 'SecurityError': return 'policy_disabled';
            case 'InvalidStateError': return 'video_not_ready';
            default: return 'unavailable';
        }
    }
"#;

/// Toggle the page's video overlay and await the browser's actual decision.
/// ExecuteScript serializes a Promise instead of waiting for it. Evaluate with
/// awaitPromise and let WebView2 enforce the document's ordinary activation.
pub fn toggle_pip(core: &ICoreWebView2, callback: impl FnOnce(PipOutcome) + 'static) {
    #[derive(Deserialize)]
    struct Reply {
        result: Option<RemoteResult>,
    }

    #[derive(Deserialize)]
    struct RemoteResult {
        value: Option<PipOutcome>,
    }

    let done = once(callback);
    let failed = done.clone();
    let handler =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
            let outcome = if status.is_ok() && body.len() <= 512 {
                serde_json::from_str::<Reply>(&body)
                    .ok()
                    .and_then(|reply| reply.result)
                    .and_then(|result| result.value)
            } else {
                None
            };
            done(outcome.unwrap_or(PipOutcome::Unavailable));
            Ok(())
        }));
    let args = serde_json::json!({
        "expression": format!("(async () => {{ {PRIMARY_PLAYER} {TOGGLE_PIP} }})()"),
        "awaitPromise": true,
        "returnByValue": true,
        "silent": true,
        "userGesture": false,
        "allowUnsafeEvalBlockedByCSP": false
    });
    let args = HSTRING::from(args.to_string());
    if unsafe { core.CallDevToolsProtocolMethod(w!("Runtime.evaluate"), &args, &handler) }.is_err()
    {
        failed(PipOutcome::Unavailable);
    }
}

fn command_script_for_page(cmd: Command, expected_url: Option<&str>) -> String {
    let set_volume;
    let (selector, action) = match cmd {
        Command::PlayPause => (
            "video,audio",
            "if (isPlaying(m)) m.pause(); else await m.play();",
        ),
        Command::Play => ("video,audio", "if (!isPlaying(m)) await m.play();"),
        Command::Pause => ("video,audio", "if (isPlaying(m)) m.pause();"),
        Command::Stop => (
            "video,audio",
            "m.pause();
            if (!m.srcObject && m.seekable.length === 1 && m.seekable.start(0) === 0
                && Number.isFinite(m.duration) && m.duration > 0
                && m.seekable.end(0) === m.duration && m.currentTime !== 0
                && !m.closest('#movie_player.ytp-live, ytd-watch-flexy[is-live] #movie_player')) {
                m.currentTime = 0;
            }",
        ),
        Command::SeekForward => ("video,audio", "seek(10);"),
        Command::SeekBack => ("video,audio", "seek(-10);"),
        Command::NextTrack | Command::PreviousTrack => return String::new(),
        Command::VolumeUp => ("video,audio", "m.volume = Math.min(1, m.volume + 0.1);"),
        Command::VolumeDown => ("video,audio", "m.volume = Math.max(0, m.volume - 0.1);"),
        Command::SetVolume(percent) => {
            set_volume = format!("m.volume = {} / 100;", percent.min(100));
            ("video,audio", set_volume.as_str())
        }
    };
    let guard = expected_url.map_or_else(String::new, |url| {
        let url = serde_json::Value::from(url);
        format!("if (location.href !== {url}) return;")
    });
    format!(
        "(async () => {{
            {guard}
            {PRIMARY_PLAYER}
            const m = primaryPlayer('{selector}');
            if (!m) return;
            function seek(delta) {{
                // Stay in the active seekable range, including a live DVR window.
                const t = m.currentTime;
                const ranges = m.seekable;
                for (let i = 0; i < ranges.length; i++) {{
                    const a = ranges.start(i), b = ranges.end(i);
                    if (t >= a && t <= b) {{
                        const target = Math.min(b, Math.max(a, t + delta));
                        if (target !== t) m.currentTime = target;
                        return;
                    }}
                }}
            }}
            {action}
        }})().catch(() => {{}});"
    )
}

fn command_script(cmd: Command) -> String {
    command_script_for_page(cmd, None)
}

/// User-initiated, best-effort controls. Respect media policy and PiP restrictions.
pub fn command(core: &ICoreWebView2, cmd: Command) {
    let script = command_script(cmd);
    if !script.is_empty() {
        let _ = crate::player_frame::command(core, &HSTRING::from(script), None);
    }
}

/// Change only the current document's playing, unmuted primary media element.
pub fn adjust_playing_volume(core: &ICoreWebView2, expected_url: &str, percent: i8) {
    let guard = if model::player::local(expected_url).is_some() {
        // The player-frame dispatcher checks the exact shell and embed URLs.
        String::new()
    } else {
        let url = serde_json::Value::from(expected_url);
        format!("if (location.href !== {url}) return;")
    };
    let percent = percent.clamp(-100, 100);
    let script = HSTRING::from(format!(
        "(() => {{
            {guard}
            {PRIMARY_PLAYER}
            const media = primaryPlayer('video,audio',
                player => isPlaying(player) && !player.muted && player.volume > 0);
            if (!media) return;
            const current = media.volume;
            // Leave a reversible floor while the speaker depends on native audibility.
            const floor = Math.min(current, 0.01);
            media.volume = Math.max(floor, Math.min(1, current + ({percent} / 100)));
        }})()"
    ));
    let _ = crate::player_frame::command(core, &script, Some(expected_url));
}

/// An unhandled native media key applies only to the selected document.
/// WebView2 keeps ownership of the OS session and site action handlers.
pub fn hardware_command(core: &ICoreWebView2, expected_url: &str, cmd: Command) {
    if model::player::local(expected_url).is_some() {
        // The frame router checks both the original shell URL and its exact
        // embed. Playlist navigation remains restricted to ordinary pages.
        let script = command_script(cmd);
        if !script.is_empty() {
            let _ = crate::player_frame::command(core, &HSTRING::from(script), Some(expected_url));
        }
        return;
    }
    let script = match cmd {
        Command::NextTrack => playlist_track_script(expected_url, "a.ytp-next-button"),
        Command::PreviousTrack => playlist_track_script(expected_url, "a.ytp-prev-button"),
        _ => command_script_for_page(cmd, Some(expected_url)),
    };
    let _ = unsafe { core.ExecuteScript(&HSTRING::from(script), None) };
}

fn playlist_track_script(expected_url: &str, selector: &str) -> String {
    // The public Media Session API cannot invoke a site's action handler.
    // Follow a real player link to the same playlist through normal navigation.
    const FOLLOW_TRACK_LINK: &str = r#"
        if (document.visibilityState !== 'visible' || location.pathname !== '/watch'
            || !['https://www.youtube.com', 'https://youtube.com'].includes(location.origin)) return;
        const current = new URL(location.href);
        const singleton = (url, name) => {
            const values = url.searchParams.getAll(name);
            return values.length === 1 ? values[0] : null;
        };
        const playlist = singleton(current, 'list');
        const videoId = singleton(current, 'v');
        if (!playlist || !videoId) return;

        const video = primaryPlayer('video');
        if (!(video instanceof HTMLVideoElement) || isPreview(video) || video.ended
            || video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA
            || visibleVideoArea(video) < primaryArea) return;
        const session = navigator.mediaSession;
        if (!isPlaying(video) && !video.played.length
            && !(session?.playbackState === 'paused' && session.metadata)) return;
        const player = video.closest('#movie_player');
        if (!player || player.matches('.ad-showing,.ad-interrupting')) return;

        const links = [...player.querySelectorAll(selector)].filter(link =>
            link instanceof HTMLAnchorElement && link.hasAttribute('href')
            && (!link.target || link.target === '_self') && !link.hasAttribute('download')
            && !link.closest('[inert],[aria-hidden="true"],[aria-disabled="true"]')
            && link.getClientRects().length > 0
            && link.checkVisibility?.({ checkVisibilityCSS: true }) !== false);
        if (links.length !== 1) return;
        const destination = new URL(links[0].href);
        const nextId = singleton(destination, 'v');
        if (destination.origin === current.origin && !destination.username && !destination.password
            && destination.pathname === '/watch' && singleton(destination, 'list') === playlist
            && nextId && nextId !== videoId) location.assign(destination.href);
    "#;
    let expected_url = serde_json::Value::from(expected_url);
    let selector = serde_json::Value::from(selector);
    format!(
        "(() => {{
            if (location.href !== {expected_url}) return;
            const selector = {selector};
            {PRIMARY_PLAYER}
            {FOLLOW_TRACK_LINK}
        }})()"
    )
}

/// Pause active HTML players in the main document or dedicated player frame.
pub fn pause_document_players(core: &ICoreWebView2, callback: impl FnOnce(bool) + 'static) {
    let script = HSTRING::from(
        r#"
        (() => {
            let paused = false;
            for (const player of document.querySelectorAll('video,audio')) {
                if (!(player instanceof HTMLMediaElement) || player.paused || player.ended) continue;
                try {
                    player.pause();
                    paused ||= player.paused;
                } catch {}
            }
            return paused;
        })()
    "#,
    );
    let done = once(callback);
    let failed = done.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        done(status.is_ok() && json == "true");
        Ok(())
    }));
    if crate::player_frame::execute(core, &script, &handler).is_err() {
        failed(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: &str = r#"{"media":false,"playing":false,
        "stream":false,"buffering":false,"pip":false,
        "resolution":null,"frames":null,"codecs":[true,false,true,false,false,false,false,false,false]}"#;

    #[test]
    #[ignore = "requires Node.js for JavaScript fixtures"]
    fn restore_scroll_settles_visible_layout_and_waits_for_lazy_growth() {
        let fixture = r#"
            const assert = require('node:assert/strict');
            const url = 'https://example.test/feed';
            function page(maximum, hidden = false) {
                let now = 0;
                let nextTimer = 0;
                const timers = new Map();
                const performance = { now: () => now };
                const setTimeout = (callback, delay) => {
                    const id = ++nextTimer;
                    timers.set(id, { callback, at: now + delay });
                    return id;
                };
                const clearTimeout = id => timers.delete(id);
                const document = new EventTarget();
                document.hidden = hidden;
                document.scrollingElement = { scrollHeight: maximum + 100, clientHeight: 100 };
                const window = new EventTarget();
                window.scrollX = 20;
                window.scrollY = 0;
                window.scrollTo = ({ left, top }) => {
                    assert.equal(left, 20);
                    window.scrollY = Math.min(top, maximum);
                };
                const navigator = { userActivation: { hasBeenActive: false } };
                const location = { href: url };
                function trusted(target, type) {
                    const event = new Event(type);
                    Object.defineProperty(event, 'isTrusted', { value: true });
                    target.dispatchEvent(event);
                }
                return {
                    y: () => window.scrollY,
                    sample: ($SAMPLE),
                    restore: ($RESTORE),
                    layout(value) {
                        maximum = value;
                        document.scrollingElement.scrollHeight = maximum + 100;
                        if (window.scrollY > maximum) {
                            window.scrollY = maximum;
                            trusted(document, 'scroll');
                        }
                    },
                    show() {
                        document.hidden = false;
                        document.dispatchEvent(new Event('visibilitychange'));
                    },
                    tick(ms) {
                        const end = now + ms;
                        while (timers.size) {
                            const [id, timer] = [...timers].sort((a, b) => a[1].at - b[1].at)[0];
                            if (timer.at > end) break;
                            now = timer.at;
                            timers.delete(id);
                            timer.callback();
                        }
                        now = end;
                    },
                    wheel: () => trusted(window, 'wheel'),
                };
            }

            const reflow = page(2400);
            reflow.restore(url, 1700);
            assert.equal(reflow.y(), 1700);
            assert.equal(reflow.sample(), null);
            reflow.tick(70);
            reflow.layout(0);
            reflow.tick(200);
            reflow.layout(2400);
            reflow.tick(800);
            assert.equal(reflow.sample(), 1700);

            const lazy = page(600, true);
            lazy.restore(url, 1700);
            lazy.tick(30000);
            assert.equal(lazy.y(), 0);
            assert.equal(lazy.sample(), null);
            lazy.show();
            assert.equal(lazy.y(), 600);
            lazy.layout(1200);
            lazy.tick(160);
            assert.equal(lazy.y(), 1200);
            assert.equal(lazy.sample(), null);
            lazy.wheel();
            lazy.layout(1800);
            lazy.tick(1000);
            assert.equal(lazy.sample(), 1200);

            const other = page(2400);
            other.restore(url + '/different', 1700);
            assert.equal(other.sample(), 0);
        "#;
        let status = std::process::Command::new("node")
            .arg("-e")
            .arg(
                fixture
                    .replace("$SAMPLE", SCROLL_SAMPLE)
                    .replace("$RESTORE", RESTORE_SCROLL),
            )
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn playback_color_is_shown_with_a_video_and_never_authorizes_sleep() {
        let mut json: serde_json::Value = serde_json::from_str(IDLE).unwrap();
        json["playback_color"] = serde_json::json!({
            "display_range": "high", "video_range": "unknown", "transfer": "hlg"
        });
        let idle = snapshot(&json.to_string(), None, None).unwrap();
        assert!(!idle.has_video);
        assert!(!idle.summary.contains("Current frame transfer"));
        json["media"] = true.into();
        json["resolution"] = serde_json::json!([1280, 720]);
        let active = snapshot(&json.to_string(), None, None).unwrap();
        assert!(active
            .summary
            .contains("HLG (HDR) · Pixel format · Unavailable"));
        assert!(active.summary.contains("Display High · Video Unavailable"));
        assert!(active.has_video);
        assert!(!active.safe_to_sleep);
    }

    #[test]
    fn sleep_requires_explicit_clearance_and_confirmed_silence() {
        let clear = r#"{"sleep_scroll":42}"#;
        let idle = sleep_snapshot(clear, || Some(false)).unwrap();
        assert!(idle.safe_to_sleep && !idle.playing && idle.summary.is_empty());
        assert_eq!(idle.scroll, Some(42));
        let without_scroll = sleep_snapshot(r#"{"sleep_scroll":null}"#, || Some(false)).unwrap();
        assert!(without_scroll.safe_to_sleep);
        assert_eq!(without_scroll.scroll, None);
        for audio in [None, Some(true)] {
            assert!(sleep_snapshot(clear, || audio).is_none());
        }
        assert!(
            !snapshot(IDLE, Some(false), Some(false))
                .unwrap()
                .safe_to_sleep
        );
    }

    #[test]
    fn scripted_pages_can_only_receive_a_target_after_confirmed_silence() {
        let scripted = r#"{"target_only":true}"#;
        let result = sleep_snapshot(scripted, || Some(false)).unwrap();
        assert!(!result.safe_to_sleep && !result.playing);
        assert_eq!(result.scroll, None);
        for audio in [None, Some(true)] {
            assert!(sleep_snapshot(scripted, || audio).is_none());
        }
    }

    #[test]
    #[ignore = "requires Node.js for JavaScript fixtures"]
    fn sleep_probe_distinguishes_quiet_pages_from_activity() {
        // Run the actual expression against a minimal DOM, including cases
        // where the document-start marker alone would incorrectly allow sleep.
        let fixture = r#"
            const assert = require('node:assert/strict');
            class Element {
                constructor(name, props) { this.localName = name; Object.assign(this, props); }
                matches(selector) {
                    const parts = selector.split(',');
                    return parts.includes(this.localName)
                        || !!this.selectors?.some(part => parts.includes(part))
                        || !!(this.role && selector.includes('[role~="' + this.role + '" i]'));
                }
                hasAttribute(attr) {
                    return (attr === 'role' && !!this.role) || !!this.attributeNames?.includes(attr);
                }
                getAttribute(attr) { return this[attr] ?? null; }
                hasAttributes() { return false; }
            }
            class HTMLInputElement extends Element {}
            class HTMLTextAreaElement extends Element {}
            class HTMLMediaElement extends Element {
                static NETWORK_EMPTY = 0;
                static NETWORK_IDLE = 1;
                static HAVE_NOTHING = 0;
            }
            class HTMLVideoElement extends HTMLMediaElement {}
            const probe = (document, window, navigator, sample = ($SAMPLE), x = false) => ($PROBE)(sample, x);
            class MutationObserver {
                observe() {}
                disconnect() {}
            }
            const installGuard = (document, window) => $GUARD;
            const win = { frames: [], scrollY: 3, __rustBrowserSleepClear: true, __rustBrowserUnedited: true };
            const nav = { mediaSession: { playbackState: 'none' } };
            const doc = {
                body: {}, visibilityState: 'hidden', readyState: 'complete', designMode: 'off',
                scrollingElement: { scrollHeight: 15, clientHeight: 5 },
                hasFocus: () => false,
                createTreeWalker(root) {
                    let i = 0;
                    return { nextNode: () => root.nodes[i++] };
                }
            };
            const check = (nodes, expected) => {
                doc.nodes = nodes;
                assert.deepEqual(probe(doc, win, nav), expected);
            };
            const hint = { target_only: true };
            const xComposer = new Element('div', {isContentEditable:true, role:'textbox',
                'data-testid':'tweetTextarea_0', textContent:'', selectors:['[contenteditable]'], querySelector:()=>null});
            const timeline = () => probe(doc, win, nav, () => null, true);
            check([xComposer],null);
            assert.deepEqual(timeline(),hint);
            xComposer.textContent='draft';
            assert.equal(timeline(),null);
            xComposer.textContent='';
            doc.activeElement=xComposer;
            assert.equal(timeline(),null);
            delete doc.activeElement;
            doc.nodes=[xComposer,new Element('iframe')];
            assert.equal(timeline(),null);
            const div = new Element('div');
            const search = new HTMLInputElement('input', { type: 'search', value: '', defaultValue: '' });
            const video = new HTMLMediaElement('video', { paused: true, srcObject: null, duration: 60 });
            check([div], { sleep_scroll: 3 });
            doc[Symbol.for('astra.scrollRestore')] = true;
            check([div], { sleep_scroll: null });
            delete doc[Symbol.for('astra.scrollRestore')];
            let reads = 0;
            const privateWindow = Object.create(win, { scrollY: { get: () => ++reads } });
            assert.deepEqual(probe(doc, privateWindow, nav, () => null), { sleep_scroll: null });
            assert.equal(reads, 0);
            win.__rustBrowserSleepClear = false;
            check([div], hint);
            win.__rustBrowserSleepClear = true;
            for (const el of [search, video, new Element('form'), new Element('script'), new Element('yt-app')])
                check([el], hint);
            check(Array(4097).fill(div), hint);
            check(Array(32769).fill(div), null);
            check([...Array(5000).fill(div), new Element('iframe')], null);
            const shadow = new Element('div', { shadowRoot: { nodes: [video] } });
            check([shadow], hint);
            const liveLog = new Element('ol', { role: 'log' });
            const logShadow = new Element('div', { shadowRoot: { nodes: [liveLog] } });
            check([liveLog], null);
            check([logShadow], null);
            check([new Element('div', { role: ' \tLoG status', 'aria-live': 'off' })], null);
            check([new Element('div', { role: 'logger' })], { sleep_scroll: 3 });
            check([new Element('div', { role: 'status log' })], { sleep_scroll: 3 });
            check([new Element('div', { 'aria-live': 'polite' })], { sleep_scroll: 3 });
            const script = new Element('script');
            const editor = new Element('div', { editContext: null });
            check([script, editor], hint);
            editor.editContext = {
                get text() { throw new Error('The sleep probe must not read editor text'); }
            };
            check([script, editor], null);
            check([new Element('div', { shadowRoot: { nodes: [editor] } })], null);
            for (const props of [{ paused: false, muted: true }, { srcObject: {} }, { seeking: true },
                                  { duration: Infinity }, { duration: NaN }]) {
                shadow.shadowRoot.nodes = [new HTMLMediaElement('video', { ...video, ...props })];
                check([shadow], null);
            }
            search.value = 'draft';
            check([search], null);
            const query = new HTMLInputElement('input',
                { type: 'text', name: 'search_query', value: 'a b', defaultValue: '' });
            const filter = new Element('div', { role: 'combobox', 'aria-expanded': 'false' });
            const toggle = new HTMLInputElement('input',
                { type: 'checkbox', checked: true, defaultChecked: true });
            const blank = new HTMLTextAreaElement('textarea', { value: '', defaultValue: '' });
            const feed = [filter, query, toggle, blank];
            win.location = new URL('https://www.youtube.com/results?search_query=a+b');
            for (const el of feed) check([el], hint);
            check(feed, hint);
            const preview = new HTMLVideoElement('video', {
                ...video, duration: NaN, preload: 'none', muted: true, autoplay: false, ended: false,
                readyState: 0, networkState: 1, currentSrc: 'https://example.org/preview.mp4',
                currentTime: 0, played: [], buffered: [], getVideoPlaybackQuality: () => ({ totalVideoFrames: 0 })
            });
            check([preview], hint);
            check([...feed, preview], hint);
            check([preview, search], null);
            check([new HTMLMediaElement('video', { ...preview })], null);
            for (const props of [{ paused: false }, { autoplay: true }, { muted: false }, { preload: 'auto' },
                                 { srcObject: {} }, { currentSrc: 'blob:https://example.org/id' },
                                 { currentTime: 1 }, { networkState: 2 }, { readyState: 1 }, { mediaKeys: {} },
                                 { played: [1] }, { buffered: [1] }, { remote: { state: 'connected' } },
                                 { getVideoPlaybackQuality: () => ({ totalVideoFrames: 1 }) }]) {
                check([...feed, preview, new HTMLVideoElement('video', { ...preview, ...props })], null);
            }
            check([...feed, shadow], null);
            check([...feed, new HTMLMediaElement('video', { ...video, paused: false, muted: true })], null);
            const audio = { paused: true, srcObject: null, duration: 60 };
            check([...feed, new HTMLMediaElement('audio', audio)], hint);
            for (const state of [{ paused: false }, { paused: false, muted: true },
                                 { paused: false, volume: 0 }, { srcObject: {} }]) {
                check([...feed, new HTMLMediaElement('audio', { ...audio, ...state })], null);
            }
            const shadowAudio = new HTMLMediaElement('audio', { ...audio, paused: false });
            check([new Element('div', { shadowRoot: { nodes: [shadowAudio] } })], null);
            check([...feed, search], null);
            win.onpagehide = () => {};
            check([div], hint);
            win.onbeforeunload = () => {};
            check(feed, null);
            win.onpagehide = win.onbeforeunload = null;
            win.__rustBrowserUnedited = undefined;
            check([div], null);
            check([new Element('script'), div], null);
            for (const el of feed) check([el], null);
            check([preview], null);
            win.__rustBrowserUnedited = false;
            check([div], null);
            win.__rustBrowserUnedited = true;
            filter['aria-expanded'] = 'true';
            check(feed, null);
            filter['aria-expanded'] = 'false';
            toggle.checked = false;
            check(feed, null);
            toggle.checked = true;
            blank.value = 'draft';
            check(feed, null);
            blank.value = '';
            doc.activeElement = query;
            check(feed, null);
            doc.activeElement = null;
            for (const url of ['https://www.youtube.com/results?search_query=a+b&search_query=b',
                               'https://www.youtube.com.example.org/results?search_query=a+b',
                               'https://www.youtube.com/watch?search_query=a+b',
                               'https://www.youtube.com/results?search_query=changed']) {
                win.location = new URL(url);
                check(feed, null);
            }
            win.location = new URL('https://www.youtube.com/watch?v=abcdefghijk');
            const chatFrame = new Element('ytd-live-chat-frame');
            const liveFrame = new Element('ytd-live-chat-frame', { attributeNames: ['is-live'] });
            const liveWatch = new Element('ytd-watch-flexy', { attributeNames: ['is-live-now'] });
            const livePlayer = new Element('div',
                { id: 'movie_player', classList: { contains: name => name === 'ytp-live' } });
            check([chatFrame, video], hint);
            const finiteMse = new HTMLVideoElement('video',
                { ...video, muted: true, currentSrc: 'blob:https://www.youtube.com/mse' });
            check([finiteMse], hint);
            check([liveWatch, finiteMse], null);
            check([finiteMse, new Element('ytd-watch-flexy', { attributeNames: ['is-live'] })], null);
            check([livePlayer, finiteMse], null);
            check([livePlayer], null);
            check([chatFrame, liveFrame, video], null);
            check([liveWatch, chatFrame, video], null);
            check([chatFrame, livePlayer, video], null);
            win.location = new URL('https://www.youtube.com/live/abcdefghijk');
            check([video], hint);
            check([chatFrame, video], null);
            const composer = new Element('yt-live-chat-message-input-renderer');
            const composerShadow = new Element('div', { shadowRoot: { nodes: [composer] } });
            win.location = new URL('https://www.youtube.com/feed/subscriptions');
            check([chatFrame, video], hint);
            check([composerShadow, video], null);
            win.location = new URL('https://studio.youtube.com/video/abcdefghijk/livestreaming');
            check([composer, video], null);
            win.location = new URL('https://www.youtube.com.example.org/live/abcdefghijk');
            check([chatFrame, composer, video], hint);
            check([livePlayer, video], hint);
            const chat = new Element('div', { selectors: ['.chat-room'] });
            const chatMessages = new Element('div', {
                selectors: ['[data-test-selector="chat-scrollable-area__message-container"]']
            });
            const chatShadow = new Element('div', { shadowRoot: { nodes: [chat] } });
            for (const route of ['https://www.twitch.tv/example',
                                 'https://www.twitch.tv/moderator/example',
                                 'https://dashboard.twitch.tv/u/example/stream-manager']) {
                win.location = new URL(route);
                check([video], hint);
                check([chat, video], null);
                check([chatShadow, video], null);
            }
            win.location = new URL('https://www.twitch.tv.example.org/example');
            check([chat], { sleep_scroll: 3 });
            win.location = new URL('https://www.twitch.tv/search?term=a%20b');
            search.value = 'a b';
            check([filter, search], hint);
            check([filter, search, chatMessages], null);
            search.value = '';
            const kickShell = new Element('div', { selectors: ['#channel-chatroom'] });
            const kickMessages = new Element('div', {
                selectors: ['#chatroom-messages', '#channel-chatroom #chatroom-messages']
            });
            const kickInput = new Element('div', {
                selectors: ['#channel-chatroom [data-testid="chat-input"]']
            });
            for (const url of ['https://kick.com/example', 'https://www.kick.com/example/chatroom/']) {
                win.location = new URL(url);
                check([kickShell, video], hint);
                check([kickMessages, video], null);
                check([new Element('div', { selectors: ['#chatroom-messages'] }), video], hint);
            }
            for (const url of ['https://kick.com/example/videos/replay', 'https://kick.com/video/replay',
                               'https://kick.com/category/just-chatting']) {
                win.location = new URL(url);
                check([kickMessages, video], hint);
                check([kickInput, video], null);
            }
            for (const url of ['https://kick.com.example.org/example', 'https://kick.com:4433/example',
                               'http://kick.com/example']) {
                win.location = new URL(url);
                check([kickMessages, kickInput, video], hint);
            }
            doc.activeElement = search;
            check([search], null);
            doc.activeElement = null;
            check([video], hint);
            doc.pictureInPictureElement = video;
            check([video], null);
            doc.pictureInPictureElement = null;
            check([video], hint);

            // Document PiP can remain open without a video in the opener.
            win.documentPictureInPicture = { window: null };
            check([div], { sleep_scroll: 3 });
            win.documentPictureInPicture.window = {};
            check([div], null);
            win.documentPictureInPicture.window = null;
            check([div], { sleep_scroll: 3 });

            // The one eligible replay frame needs its own PiP vetoes.
            win.location = new URL('https://www.youtube.com/watch?v=abcdefghijk');
            const replayUrl = new URL('/live_chat_replay', win.location);
            const replayView = {
                Element, frames: [], location: replayUrl, navigator: nav,
                documentPictureInPicture: { window: null }
            };
            const replay = {
                ...doc, URL: replayUrl.href, defaultView: replayView, nodes: [new Element('div')]
            };
            const frame = new Element('iframe', {
                src: replayUrl.href, contentDocument: replay,
                closest: selector => chatFrame.matches(selector) ? chatFrame : null
            });
            win.frames = [replayView];
            check([frame, div], hint);
            replay.pictureInPictureElement = video;
            check([frame, div], null);
            replay.pictureInPictureElement = null;
            check([frame, div], hint);
            replayView.documentPictureInPicture.window = {};
            check([frame, div], null);
            replayView.documentPictureInPicture.window = null;
            check([frame, div], hint);
            win.frames = [];

            nav.mediaSession.playbackState = 'playing';
            check([div], null);

            // Put both production scripts on a fresh, script-free form.
            // Once a user edits, an empty snapshot is insufficient clearance.
            const form = new Element('form');
            const field = new HTMLTextAreaElement('textarea', { value: '', defaultValue: '' });
            const formDoc = { ...doc, readyState: 'loading', activeElement: null, nodes: [form, field] };
            const formWin = Object.assign(new EventTarget(), { frames: [], scrollY: 0 });
            formWin.top = formWin;
            installGuard(formDoc, formWin);
            formDoc.readyState = 'complete';
            nav.mediaSession.playbackState = 'none';
            const checkForm = expected => assert.deepEqual(probe(formDoc, formWin, nav), expected);
            checkForm(hint);
            formWin.dispatchEvent(new Event('input'));
            checkForm(hint);
            field.value = 'Native edit';
            const input = new Event('input');
            Object.defineProperty(input, 'isTrusted', { value: true });
            formWin.dispatchEvent(input);
            checkForm(null);
            field.value = '';
            checkForm(null);
            formDoc.nodes = [div];
            checkForm(null);
        "#;
        let guard = crate::sleep_guard::document_start_script();
        let status = std::process::Command::new("node")
            .arg("-e")
            .arg(
                fixture
                    .replace("$PROBE", SLEEP_PROBE)
                    .replace("$SAMPLE", SCROLL_SAMPLE)
                    .replace("$GUARD", &guard),
            )
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn rejected_or_ambiguous_sleep_results_skip_the_native_audio_query() {
        for invalid in [
            "",
            "null",
            "true",
            "{}",
            "[true,42]",
            r#"{"clear":true,"scroll":0}"#,
            r#"{"target_only":false}"#,
            r#"{"target_only":1}"#,
            r#"{"target_only":true,"target_only":true}"#,
            r#"{"target_only":true,"playing":false}"#,
            r#"{"target_only":true,"sleep_scroll":1}"#,
            r#"{"sleep_scroll":0,"target_only":true}"#,
            r#"{"sleep_scroll":-1}"#,
            r#"{"sleep_scroll":2147483648}"#,
            r#"{"sleep_scroll":0,"playing":false}"#,
            r#"{"sleep_scroll":0,"sleep_scroll":0}"#,
            IDLE,
        ] {
            assert!(sleep_snapshot(invalid, || panic!("queried audio for {invalid}")).is_none());
        }
    }

    #[test]
    fn memory_target_requires_successful_write_and_matching_readback() {
        let low = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW;
        let normal = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL;
        for (enable, requested, other) in [(true, low, normal), (false, normal, low)] {
            let set = |level| level == requested;
            assert!(apply_memory_target(enable, set, |actual| {
                *actual = requested;
                true
            }));
            assert!(!apply_memory_target(enable, set, |actual| {
                *actual = other;
                true
            }));
            assert!(!apply_memory_target(enable, set, |actual| {
                *actual = requested;
                false
            }));
            assert!(!apply_memory_target(enable, set, |_| true));
            assert!(!apply_memory_target(
                enable,
                |_| false,
                |_| panic!("read after failed write")
            ));
        }
    }

    #[test]
    fn playback_time_and_contiguous_buffer() {
        let reading = IDLE.replace(
            "\"frames\":null",
            r#""frames":null,"position":61,"duration":3671,"ahead":7"#,
        );
        let result = snapshot(&reading, Some(false), Some(false)).unwrap();
        assert!(!result.safe_to_sleep);
        assert!(result.summary.contains("1:01 / 1:01:11"));
        assert!(result.summary.contains("7 s buffered ahead"));
    }

    #[test]
    fn adaptive_timeline_detects_both_edges_and_respects_buffer_gaps() {
        let fixture = r#"
            const assert = require('node:assert/strict');
            $WINDOW
            const ranges = (...pairs) => ({
                length: pairs.length, start: i => pairs[i][0], end: i => pairs[i][1]
            });
            const sample = (...pairs) => seekableWindow({ duration: 180, seekable: ranges(...pairs) });
            const initial = sample([10, 70]);
            assert.deepEqual(seekableAdvance(initial, sample([16, 76])), [6, 6]);
            assert.equal(seekableAdvance(initial, sample([10, 76])), null);
            assert.equal(seekableAdvance(initial, sample([16, 70])), null);
            assert.equal(sample([10, 20], [30, 70]), null);
            const buffer = ranges([10, 20], [30, 40], [50, 60]);
            assert.equal(contiguousAhead(buffer, 29), null);
            assert.equal(contiguousAhead(buffer, 32), 8);
            assert.equal(contiguousAhead(buffer, 53), 7);
            assert.equal(contiguousAhead(buffer, 60), 0);
        "#;
        let status = std::process::Command::new("node")
            .arg("-e")
            .arg(fixture.replace("$WINDOW", PLAYBACK_WINDOW))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn resolution_timeline_keeps_recent_switches_and_marks_seeks() {
        let fixture = r#"
            const assert = require('node:assert/strict');
            let now = 100;
            const performance = { now: () => now };
            const window = { addEventListener() {} };
            const document = { addEventListener() {}, visibilityState: 'visible', hidden: false };
            const HTMLMediaElement = { HAVE_FUTURE_DATA: 3 };
            const setTimeout = () => 0;
            const clearTimeout = () => {};
            $WINDOW
            const video = {
                addEventListener() {}, isConnected: true, paused: false, ended: false,
                currentSrc: 'blob:fixture', readyState: 3, playbackRate: 1, played: { length: 1 },
                currentTime: 1, videoWidth: 1920, videoHeight: 1080
            };
            const fire = (type, isTrusted = true) =>
                handleObservationEvent.call(document[key], { currentTarget: video, type, isTrusted });
            const show = (width, height, time, ms) => {
                Object.assign(video, { videoWidth: width, videoHeight: height, currentTime: time });
                now = ms + 100;
            };
            assert.equal(observeAdaptation(video, null, null).recent_changes, null);
            show(640, 360, 2, 1000);
            fire('resize');
            fire('resize'); // Duplicate event at the same size.
            video.seeking = true;
            fire('seeking');
            show(1280, 720, 16.7, 3000);
            fire('resize'); // No sample while seeking.
            video.seeking = false;
            fire('seeked');
            show(640, 360, Infinity, 4000);
            fire('resize');
            show(1920, 1080, 18.7, 5000);
            fire('resize', false);
            assert.equal(document[key].changes, 3);
            // The final size is available before the trusted resize event.
            const observed = observeAdaptation(video, null, null);
            assert.equal(observed.changes, 4);
            assert.equal(observed.increases, 2);
            assert.equal(observed.reductions, 2);
            assert.deepEqual(observed.recent_changes, [
                { from: [640, 360], to: [1280, 720], elapsed_ms: 3000,
                  position_tenths: 167, during_seek: true },
                { from: [1280, 720], to: [640, 360], elapsed_ms: 4000,
                  position_tenths: null, during_seek: false },
                { from: [640, 360], to: [1920, 1080], elapsed_ms: 5000,
                  position_tenths: 187, during_seek: false }
            ]);
            assert.equal(document[key], undefined);
        "#;
        let status = std::process::Command::new("node")
            .arg("-e")
            .arg(fixture.replace("$WINDOW", PLAYBACK_WINDOW))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn reports_recent_resolution_changes_and_rejects_a_broken_timeline() {
        let reading = IDLE.replace(
            "\"frames\":null",
            r#""frames":null,"adaptation":{"elapsed_ms":7000,"changes":2,"increases":1,
            "reductions":1,"start_resolution":[640,360],"end_resolution":[640,360],
            "waits":0,"wait_ms":0,"longest_ms":0,"recent_changes":[
                {"from":[640,360],"to":[320,180],"elapsed_ms":2040,"position_tenths":61,"during_seek":false},
                {"from":[320,180],"to":[640,360],"elapsed_ms":5360,"position_tenths":null,"during_seek":true}
            ]}"#,
        );
        let result = snapshot(&reading, None, None).unwrap();
        assert!(result.summary.contains(
            "Recent resolution changes\n640×360 → 320×180 · +2.0 s · media 0:06.1\n320×180 → 640×360 · +5.4 s · after seek"
        ));
        for (valid, invalid) in [
            (r#""from":[320,180]"#, r#""from":[320,181]"#),
            (r#""elapsed_ms":5360"#, r#""elapsed_ms":1010"#),
            (r#""elapsed_ms":5360"#, r#""elapsed_ms":7010"#),
            (r#""changes":2"#, r#""changes":3"#),
        ] {
            assert!(snapshot(&reading.replace(valid, invalid), None, None).is_none());
        }
    }

    #[test]
    fn reports_a_measured_seekable_window_advance() {
        let reading = IDLE.replace(
            "\"frames\":null",
            r#""frames":null,"adaptation":{"elapsed_ms":7000,"changes":0,"increases":0,
            "reductions":0,"start_resolution":[1920,1080],"end_resolution":[1920,1080],
            "waits":0,"wait_ms":0,"longest_ms":0,"seekable_advance":[6,7]}"#,
        );
        let result = snapshot(&reading, Some(false), Some(false)).unwrap();
        assert!(result
            .summary
            .contains("Seekable window advanced (start +6 s, end +7 s)"));
        assert!(snapshot(&reading.replace("[6,7]", "[0,7]"), None, None).is_none());
    }

    #[test]
    fn selected_player_state_takes_precedence_over_document_audio() {
        let paused = IDLE.replace("\"media\":false", "\"media\":true");
        let result = snapshot(&paused, Some(true), Some(false)).unwrap();
        assert!(!result.playing);
        assert!(result.summary.starts_with("Paused or ended"));
        let result = snapshot(IDLE, Some(true), Some(false)).unwrap();
        assert!(result.playing);
        assert!(result.summary.starts_with("Playing"));
    }

    #[test]
    fn live_statistics_report_player_state_and_dvr_offset() {
        let live = IDLE
            .replace("\"media\":false", "\"media\":true")
            .replace("\"playing\":false", "\"playing\":true")
            .replace("\"stream\":false", "\"stream\":true,\"live\":true")
            .replace("\"frames\":null", "\"frames\":null,\"behind_live\":61");
        let result = snapshot(&live, Some(false), Some(false)).unwrap();
        assert!(result.summary.starts_with("Playing · Stream · Live"));
        assert!(result.summary.contains("1:01 behind live edge"));
        let result = snapshot(&live.replace("61", "0"), Some(false), Some(false)).unwrap();
        assert!(result.summary.starts_with("Playing · Stream · Live edge"));
        let synthetic = live.replace("61", "1073741823");
        let result = snapshot(&synthetic, Some(false), Some(false)).unwrap();
        assert!(result.summary.starts_with("Playing · Stream · Live"));
        assert!(!result.summary.contains("edge"));
    }

    #[test]
    fn muted_video_and_capability_summary() {
        let video = IDLE
            .replace("\"media\":false", "\"media\":true")
            .replace("\"playing\":false", "\"playing\":true")
            .replace("\"resolution\":null", "\"resolution\":[1920,1080]")
            .replace(
                "\"frames\":null",
                r#""frames":[4,900],"volume":{"percent":65,"muted":true}"#,
            );
        let result = snapshot(&video, Some(false), Some(true)).unwrap();
        assert!(result.playing && !result.safe_to_sleep);
        assert!(result.summary.contains("Volume 65% (muted) · Tab muted"));
        assert!(result.summary.contains("1920×1080"));
        assert!(result.summary.contains("4/900 frames dropped"));
        assert!(result.summary.contains("canPlayType: AV1, H.264"));
    }

    #[test]
    fn volume_is_bounded_in_playback_statistics() {
        let reading = IDLE.replace(
            "\"frames\":null",
            r#""frames":null,"volume":{"percent":100,"muted":false}"#,
        );
        let result = snapshot(&reading, Some(false), Some(false)).unwrap();
        assert!(!result.safe_to_sleep);
        assert!(result.summary.contains("Volume 100%"));
        let invalid = reading.replace("100", "101");
        assert!(snapshot(&invalid, Some(false), Some(false)).is_none());
    }

    #[test]
    #[ignore = "requires Node.js for JavaScript fixtures"]
    fn youtube_watch_selection_respects_route_and_explicit_presentation() {
        let fixture = r#"
            const assert = require('node:assert/strict');
            class HTMLMediaElement { static HAVE_METADATA = 1; }
            class HTMLVideoElement extends HTMLMediaElement {
                constructor(width) { super(); this.width = width; this.readyState = 2; }
                matches(selector) { return selector.split(',').includes('video'); }
                getBoundingClientRect() {
                    return { left: 0, top: 0, right: this.width, bottom: 240 };
                }
            }
            const innerWidth = 1600, innerHeight = 900;
            const watch = new HTMLVideoElement(320);
            const preview = new HTMLVideoElement(640);
            let renderedId = 'abcdefghijk';
            watch.closest = () => ({ getAttribute: () => renderedId });
            let scans = 0;
            const document = {
                querySelector: () => watch,
                querySelectorAll: () => { scans++; return [preview, watch]; }
            };
            let location = new URL('https://www.youtube.com/watch?v=abcdefghijk');
            $PRIMARY
            const primary = () => primaryPlayer('video,audio');
            assert.equal(primary(), watch);
            assert.equal(scans, 0);
            renderedId = 'other000001';
            assert.equal(primary(), preview);
            renderedId = 'abcdefghijk';
            watch.error = {};
            assert.equal(primary(), preview);
            watch.error = null;
            document.pictureInPictureElement = preview;
            assert.equal(primary(), preview);
            document.pictureInPictureElement = null;
            document.fullscreenElement = { contains: media => media === preview };
            assert.equal(primary(), preview);
            document.fullscreenElement = null;
            for (const url of [
                'https://www.youtube.com/watch?v=abcdefghijk&v=abcdefghijk',
                'https://www.youtube.com/results?v=abcdefghijk',
                'https://www.youtube.com.example.org/watch?v=abcdefghijk'
            ]) {
                location = new URL(url);
                assert.equal(primary(), preview);
            }
        "#;
        let status = std::process::Command::new("node")
            .arg("-e")
            .arg(fixture.replace("$PRIMARY", PRIMARY_PLAYER))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn set_volume_writes_the_requested_percentage_in_range() {
        for (requested, written) in [(0, 0), (42, 42), (100, 100), (255, 100)] {
            let script = command_script(Command::SetVolume(requested));
            assert!(script.contains(&format!("m.volume = {written} / 100;")));
        }
    }
}
