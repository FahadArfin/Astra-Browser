(() => {
    const key = Symbol.for('astra.lightweightX');
    const requested = typeof astraSmartAutoplay !== 'undefined' && astraSmartAutoplay;
    if (document[key]) {
        document[key].setSmart?.(requested);
        return;
    }

    const tweet = 'article, [role="article"], [data-testid="tweet"], [data-testid="post"]';
    const photo = '[data-testid="tweetPhoto"]';
    const player = '[data-testid="videoPlayer"]';
    const component = '[data-testid="videoComponent"]';
    const playButton = '[data-testid="playButton"]';
    const playerTarget = `video, ${player}, ${component}, ${playButton}`;
    const mediaTarget = `video, ${photo} img:not([loading]), ${photo} img:not([decoding])`;
    const dialog = '[role="dialog"], [aria-modal="true"]';
    const limit = 192;
    const scanLimit = 4096;
    const media = new WeakMap();
    const videos = new Set();
    const detachedVideos = new Set();
    const collected = new FinalizationRegistry(reference => detachedVideos.delete(reference));
    const photos = new Set();
    const manual = new WeakMap();
    const pending = new WeakMap();
    const listeners = new AbortController();
    // Once a player is touched, never reset it, even if X recycles its node.
    const protectedVideos = new WeakSet();
    const deferredVideos = new WeakSet();
    let released = 0, deferred = 0, distance;
    const margin = 320;
    let visible, automatic, queued, dwell;
    // Count deltas on existing media events. No frame callbacks or retained clips.
    const frameStats = {__proto__: null, startFrames: 0, startDrops: 0,
        steadyFrames: 0, steadyDrops: 0, scrollFrames: 0, scrollDrops: 0, stalls: 0};
    const observations = new WeakMap();
    let lastScroll = -Infinity, activeAt = -Infinity;
    let scrollPosition = window.scrollY, scrollWindow = -Infinity, scrollDistance = 0;
    let rapidScrollUntil = -Infinity, nextColdStart = -Infinity;
    function recordFrames(video, start = false) {
        if (!video || !media.has(video) || !video.getVideoPlaybackQuality) return;
        const prior = observations.get(video);
        if (!prior && !start) return;
        const now = performance.now();
        const quality = video.getVideoPlaybackQuality();
        const total = quality.totalVideoFrames, drops = quality.droppedVideoFrames;
        if (prior && prior.total <= total && prior.drops <= drops && !document.hidden) {
            if (automatic === video && !video.paused && !video.seeking &&
                lastScroll > prior.scroll && now - lastScroll < 300 &&
                total - prior.total > drops - prior.drops && video.currentTime > prior.time) {
                activeAt = now;
            }
            const phase = now - lastScroll < 350 ? 'scroll' :
                now - prior.started <= 1100 ? 'start' : 'steady';
            frameStats[phase + 'Frames'] += total - prior.total;
            frameStats[phase + 'Drops'] += drops - prior.drops;
        }
        if (!prior || start || total < prior.total) {
            observations.set(video, {started: now, total, drops, scroll: lastScroll, time: video.currentTime});
        } else {
            prior.total = total;
            prior.drops = drops;
            prior.scroll = lastScroll;
            prior.time = video.currentTime;
        }
    }
    function needsBuffer(video, state) {
        return !!state?.held || video.readyState < 2;
    }

    // Reuse one timer. Never pause an existing preview just because the feed moved.
    function settlePreview() {
        if (!queued || queued === automatic) return;
        const now = performance.now();
        const cold = needsBuffer(queued, media.get(queued));
        const delay = cold && now - lastScroll < 400 ? 360 : 160;
        previewDue = now + delay;
        // A cold preview can commit a new buffer. Wait out rapid feed movement
        // and space successive allocations while keeping warm returns responsive.
        if (cold) previewDue = Math.max(previewDue, rapidScrollUntil, nextColdStart);
        if (dwell === undefined) dwell = setTimeout(checkPreview, Math.ceil(previewDue - now));
    }
    // Coalesce scroll bursts without allocating a fresh timer for each event.
    let previewDue = 0;
    function checkPreview() {
        dwell = undefined;
        if (!queued || queued === automatic || listeners.signal.aborted) return;
        const remaining = previewDue - performance.now();
        if (remaining > 0) dwell = setTimeout(checkPreview, Math.ceil(remaining));
        else startPreview();
    }
    function relinquish() {
        const v = automatic;
        automatic = null;
        if (v && v !== document.pictureInPictureElement && !document.fullscreenElement?.contains(v)) {
            if (!v.paused) v.pause();
            if (media.has(v)) updateVideo(v, media.get(v));
        }
    }

    function choosePreview() {
        let best = null, score = 0;
        if (visible && !document.hidden && !document.fullscreenElement &&
            !document.pictureInPictureElement) {
            for (const v of trackedElements(videos)) {
                const state = media.get(v);
                if (!v.isConnected || !state) continue;
                if (v !== automatic && !v.paused && (manual.has(v) || !v.muted)) {
                    best = null;
                    break;
                }
                // Starting a clip requires more visibility than keeping it playing.
                if (!(state.ratio >= (v === automatic ? 0.35 : 0.6)) || manual.has(v) || state.blocked ||
                    v.error || v.ended || v.srcObject || v.mediaKeys ||
                    v.remote && v.remote.state !== 'disconnected' ||
                    (!state.held && !sourceOf(v) && !v.querySelector('source'))) continue;
                // Keep the current clip when adjacent previews are nearly tied.
                const priority = state.ratio + (v === automatic ? 0.15 : 0);
                if (priority > score || (priority === score && v === automatic)) {
                    best = v;
                    score = priority;
                }
            }
        }
        if (best && document.querySelector(dialog)) best = null;
        if (automatic && automatic !== best) relinquish();
        if (queued === best) return;
        clearTimeout(dwell);
        dwell = undefined;
        queued = best;
        if (!best || best === automatic) return;
        // Skip previews passed during a fast scroll. No polling or frame timer.
        settlePreview();
    }

    function startPreview() {
        const best = queued;
        queued = null;
        if (!best) return;
        const state = media.get(best);
        if (!visible || !state || !best.isConnected || document.hidden ||
            state.ratio < 0.6 || manual.has(best) || document.fullscreenElement ||
            document.pictureInPictureElement || document.querySelector(dialog) ||
            tweetFor(best) !== state.tweet.deref()) return;
        if (needsBuffer(best, state)) nextColdStart = performance.now() + 850;
        automatic = best;
        activeAt = -Infinity;
        cancelRelease(best, state);
        best.muted = true;
        resumeStream(best, state);
        best.play().catch(() => {
            if (automatic !== best) return;
            automatic = null;
            state.blocked = true;
        });
    }

    function setSmart(on) {
        if (Boolean(visible) === on || typeof IntersectionObserver !== 'function') return;
        if (!on) {
            visible.disconnect();
            visible = null;
            choosePreview();
            return;
        }
        visible = new IntersectionObserver(entries => {
            for (const entry of entries) {
                const state = media.get(entry.target);
                if (!state) continue;
                const previous = state.ratio;
                state.ratio = entry.isIntersecting && entry.boundingClientRect.width &&
                    entry.boundingClientRect.height ? entry.intersectionRatio : 0;
                if (state.ratio < 0.6) state.blocked = false;
                const v = entry.target;
                if (previous > 0 && !state.ratio && manual.has(v) && !v.paused &&
                    !document.fullscreenElement && !document.pictureInPictureElement &&
                    !document.hidden && (!v.remote || v.remote.state === 'disconnected')) v.pause();
            }
            choosePreview();
        }, {threshold: [0, 0.35, 0.6, 0.8, 1]});
        for (const v of trackedElements(videos)) {
            if (v.isConnected) visible.observe(v);
        }
    }
    // A worker or a cached createObjectURL can bypass our URL observer. Record
    // regular Blob URLs too so known local files are never treated as streams.
    const sources = new Map();
    let resumed = 0, assignments = 0, holds = 0;
    const urls = window.URL;
    const createURL = urls?.createObjectURL;
    const revokeURL = urls?.revokeObjectURL;
    function remember(...args) {
        const url = Reflect.apply(createURL, this, args);
        if (!listeners.signal.aborted) {
            if (sources.size >= limit) sources.delete(sources.keys().next().value);
            sources.set(url, args[0] instanceof window.MediaSource ? new WeakRef(args[0]) : null);
        }
        return url;
    }
    function revoke(...args) {
        const result = Reflect.apply(revokeURL, this, args);
        if (typeof args[0] === 'string' && args[0].startsWith('blob:')) {
            const ordinaryBlob = sources.get(args[0]) === null;
            sources.delete(args[0]);
            if (ordinaryBlob) return result;
            for (const v of allVideos()) {
                const state = media.get(v);
                if (state.held === args[0]) {
                    state.held = null;
                    if (!v.isConnected) forget(v, state);
                }
            }
        }
        return result;
    }
    if (createURL && revokeURL && typeof window.MediaSource === 'function') {
        urls.createObjectURL = remember;
        urls.revokeObjectURL = revoke;
    }

    // Run in the assignment task, before load() or the browser's resource
    // selection microtask. Only shadow the video interface on this timeline.
    const proto = window.HTMLVideoElement?.prototype;
    const descriptor = proto && Object.getOwnPropertyDescriptor(window.HTMLMediaElement.prototype, 'src');
    function assignVideoSource(value) {
        descriptor.set.call(this, value);
        if (!listeners.signal.aborted && this.isConnected && this.getAttribute('src')?.startsWith('blob:')) {
            assignments++;
            considerVideo(this);
        }
    }
    if (descriptor?.set && Object.isExtensible(proto) && !Object.hasOwn(proto, 'src')) {
        Object.defineProperty(proto, 'src', {...descriptor, configurable: true, set: assignVideoSource});
    }

    function holdStream(video, state) {
        const src = video.getAttribute('src');
        if (!src?.startsWith('blob:')) return;
        const reference = sources.get(src);
        if (reference === undefined) {
            if (!src.startsWith('blob:' + window.location?.origin + '/') ||
                !video.closest(player + ', ' + component)) return;
        } else if (reference?.deref()?.readyState !== 'closed') return;
        if (video.currentSrc ||
            video.readyState || video.currentTime || video.seeking || video.played.length ||
            video.error || video.mediaKeys || video.srcObject || protectedVideos.has(video) ||
            video.remote && video.remote.state !== 'disconnected' ||
            video.querySelector('source')) return;
        // Before native source selection. Never detach a running decoder or
        // queue chunks in JS. Reattach the original URL in the capture phase.
        holds++;
        state.held = src;
        video.removeAttribute('src');
    }

    function resumeStream(video, state) {
        const src = state.held;
        if (!src) return;
        state.held = null;
        if (video.hasAttribute('src') || video.srcObject || video.querySelector('source')) return;
        video.setAttribute('src', src);
        resumed++;
    }

    function clearReleaseTimer(state) {
        if (state.timer !== undefined) {
            clearTimeout(state.timer);
            state.timer = undefined;
        }
    }

    function cancelRelease(video, state) {
        clearReleaseTimer(state);
        if (state.watching) {
            distance.unobserve(video);
            state.watching = false;
        }
    }

    function canRelease(video, state) {
        const source = video.currentSrc;
        // Never reload a site-owned MediaSource, blob, live manifest or signed URL.
        if (!/^https:\/\/video\.twimg\.com\/[a-zA-Z0-9_./-]+\.mp4(?:\?tag=\d+)?$/.test(source)) return false;
        if (!video.isConnected || !video.paused || !video.muted || video.autoplay ||
            video.preload !== 'none' || video.currentTime !== 0 || video.seeking ||
            video.ended || video.error || video.srcObject || video.mediaKeys ||
            video.remote && video.remote.state !== 'disconnected' ||
            protectedVideos.has(video) || manual.has(video) || video.played.length ||
            !video.buffered.length || !Number.isFinite(video.duration) || video.duration <= 0 ||
            !video.poster || source !== video.src || video.querySelector('source, track') ||
            document.activeElement === video || document.pictureInPictureElement === video || document.fullscreenElement ||
            tweetFor(video) !== state.tweet.deref()) return false;
        return true;
    }

    function watchBuffer(video, state) {
        if (typeof IntersectionObserver !== 'function' || state.watching ||
            !canRelease(video, state)) return;
        distance ??= new IntersectionObserver(entries => {
            for (const entry of entries) {
                const clip = entry.target;
                const item = media.get(clip);
                if (!item?.watching) continue;
                if (entry.isIntersecting) {
                    clearReleaseTimer(item);
                    continue;
                }
                if (item.timer !== undefined) continue;
                const source = clip.currentSrc, route = window.location?.pathname;
                item.timer = setTimeout(() => {
                    const clip = item.reference.deref();
                    clearReleaseTimer(item);
                    if (!clip) return;
                    if (listeners.signal.aborted || media.get(clip) !== item ||
                        window.location?.pathname !== route || clip.currentSrc !== source || !canRelease(clip, item)) {
                        cancelRelease(clip, item);
                        return;
                    }
                    const box = clip.getBoundingClientRect();
                    if (!box.width || !box.height ||
                        (box.bottom >= -margin && box.top <= innerHeight + margin)) return;
                    cancelRelease(clip, item);
                    // Re-run native resource selection once with preload disabled.
                    // No URL mutation, retained media bytes or detached player.
                    protectedVideos.add(clip);
                    clip.load();
                    if (clip.buffered.length === 0) released++;
                }, 1250);
            }
        }, {rootMargin: margin + 'px 0px'});
        state.watching = true;
        distance.observe(video);
    }

    // The index supports restoration without keeping detached media or its article alive.
    function* trackedElements(references) {
        for (const reference of references) {
            const element = reference.deref();
            if (element) yield element;
            else references.delete(reference);
        }
    }

    function* allVideos() {
        yield* trackedElements(videos);
        yield* trackedElements(detachedVideos);
    }

    function tweetFor(element) {
        if (!element.isConnected || element.closest(dialog)) return null;
        // X can mount a player directly inside a virtualized cell without
        // an article test id. Never treat the whole feed as one player.
        return element.closest(tweet) || element.closest('[data-testid="cellInnerDiv"]')
            || (element.closest('main, [role="main"]') && element.closest(player + ', ' + component));
    }

    function playerFor(element, article) {
        return element.closest(player) || element.closest(component) || article;
    }

    function change(element, state, name, value) {
        const previous = element.getAttribute(name);
        if (previous === value) return;
        state.attributes.set(name, {previous, value});
        if (value === null) element.removeAttribute(name);
        else element.setAttribute(name, value);
    }

    function restore(element, state) {
        if (!state.video) {
            if (state.loading && element.getAttribute('loading') === 'lazy') element.removeAttribute('loading');
            if (state.decoding && element.getAttribute('decoding') === 'async') element.removeAttribute('decoding');
            return;
        }
        for (const [name, {previous, value}] of state.attributes) {
            if (element.getAttribute(name) !== value) continue;
            if (previous === null) element.removeAttribute(name);
            else element.setAttribute(name, previous);
        }
        state.attributes.clear();
        resumeStream(element, state);
    }

    function forget(element, state) {
        if (state.video) {
            if (state.detached) {
                detachedVideos.delete(state.reference);
                collected.unregister(state.reference);
            } else {
                videos.delete(state.reference);
                changes.observe(element, inactiveVideoMutations);
                visible?.unobserve(element);
            }
            if (automatic === element) {
                automatic = null;
                element.pause();
            }
            cancelRelease(element, state);
            manual.delete(element);
        } else {
            photos.delete(state.reference);
        }
        restore(element, state);
        media.delete(element);
    }

    function sourceOf(video) {
        return video.srcObject || video.getAttribute('src') || video.currentSrc;
    }

    function manualGrant(video, state) {
        const grant = manual.get(video);
        if (grant?.tweet.deref() !== state.tweet.deref()) return false;
        // A framework can reuse the same video node for a different post or source.
        const source = sourceOf(video);
        if (grant.source ? grant.source === source : performance.now() < grant.until) {
            if (!video.paused && source) grant.source = source;
            return true;
        }
        manual.delete(video);
        return false;
    }

    function updateVideo(video, state) {
        if (video.hasAttribute('src') || video.srcObject) state.held = null;
        if (!video.isConnected && state.held) return;
        if (tweetFor(video) !== state.tweet.deref()) {
            forget(video, state);
            track(video);
            return;
        }
        if (state.detached) {
            if (!reserveMediaSlot(true)) {
                forget(video, state);
                return;
            }
            detachedVideos.delete(state.reference);
            collected.unregister(state.reference);
            videos.add(state.reference);
            state.detached = false;
            changes.observe(video, videoAttributes);
            visible?.observe(video);
        }
        const silent = video.muted || video.volume === 0;
        if (automatic === video) return;
        if (manualGrant(video, state) ||
            document.pictureInPictureElement === video || document.fullscreenElement?.contains(video)) {
            cancelRelease(video, state);
            restore(video, state);
            return;
        }
        // X can set muted after src. A paused, unopened preview is still
        // eligible. Never pause a player with sound that is already running.
        if (silent || video.paused) holdStream(video, state);
        if (!silent) {
            cancelRelease(video, state);
            if (!state.held) restore(video, state);
            return;
        }
        change(video, state, 'preload', 'none');
        change(video, state, 'autoplay', null);
        if ('loading' in video && !video.hasAttribute('loading')) change(video, state, 'loading', 'lazy');
        if (!video.paused) video.pause();
        if (!deferredVideos.has(video)) {
            deferredVideos.add(video);
            deferred++;
        }
        watchBuffer(video, state);
    }

    function reserveMediaSlot(video) {
        if (videos.size + photos.size < limit) return true;
        if (!video) return false;
        const oldestPhoto = trackedElements(photos).next().value;
        if (oldestPhoto && videos.size + photos.size >= limit) {
            forget(oldestPhoto, media.get(oldestPhoto));
        }
        return videos.size + photos.size < limit;
    }

    function track(element) {
        if (media.has(element)) {
            const state = media.get(element);
            if (state.held) updateVideo(element, state);
            return;
        }
        const video = element.localName === 'video';
        // Respect the site's loading and decoding hints. Keep sources and layout intact.
        if (!video && (element.localName !== 'img' || !element.closest(photo))) return;
        const article = tweetFor(element);
        if (!article || !reserveMediaSlot(video)) return;
        const state = {tweet: new WeakRef(article), video, reference: new WeakRef(element)};
        (video ? videos : photos).add(state.reference);
        media.set(element, state);
        if (video) {
            state.attributes = new Map();
            // Do not enqueue mutations for every thumbnail, avatar or script URL.
            changes.observe(element, videoAttributes);
            visible?.observe(element);
            const scope = playerFor(element, article);
            const pendingScope = pending.has(scope) ? scope : article;
            const grant = pending.get(pendingScope);
            if (grant) {
                pending.delete(pendingScope);
                if (!manual.has(element) && grant.tweet.deref() === article && performance.now() < grant.until) {
                    protectedVideos.add(element);
                    manual.set(element, grant);
                }
            }
            updateVideo(element, state);
        } else {
            state.loading = !element.hasAttribute('loading');
            state.decoding = !element.hasAttribute('decoding');
            if (state.loading) element.setAttribute('loading', 'lazy');
            if (state.decoding) element.setAttribute('decoding', 'async');
        }
    }

    function scan(root, budget) {
        if (root.localName === 'video' || (root.localName === 'img' && root.matches(mediaTarget))) {
            track(root);
            if (--budget === 0) return budget;
        }
        if (!root.childElementCount) return budget;
        for (const element of root.querySelectorAll(mediaTarget)) {
            track(element);
            if (--budget === 0) break;
        }
        return budget;
    }

    function prune(element, state) {
        if (state.detached) return;
        // Keep the deferred source for virtualized rows that return and
        // let detached players release their active tracking slots.
        if (state.held && !element.isConnected) {
            state.detached = true;
            state.ratio = 0;
            state.blocked = false;
            changes.observe(element, inactiveVideoMutations);
            visible?.unobserve(element);
            cancelRelease(element, state);
            videos.delete(state.reference);
            detachedVideos.add(state.reference);
            collected.register(element, state.reference, state.reference);
        } else if (tweetFor(element) !== state.tweet.deref() || (!state.video && !element.closest(photo))) {
            forget(element, state);
        }
    }

    const videoAttributes = {attributeFilter: ['preload', 'autoplay', 'muted', 'src']};
    // Replacing the registration keeps one shared observer. A video element
    // never emits characterData mutations, and its children are not observed here.
    const inactiveVideoMutations = {characterData: true};
    const changes = new MutationObserver(records => {
        let added, removed, updated;
        for (const record of records) {
            if (record.type === 'attributes') {
                if (record.target.isConnected && media.has(record.target)) {
                    (updated ??= new Set()).add(record.target);
                }
                continue;
            }
            for (const node of record.addedNodes) {
                if (node.nodeType === Node.ELEMENT_NODE && node.isConnected) (added ??= new Set()).add(node);
            }
            for (const node of record.removedNodes) {
                if (node.nodeType !== Node.ELEMENT_NODE) continue;
                // Check only tracked media affected by this removal. Avatar
                // and icon churn should never recheck the rest of the feed.
                if (media.has(node)) (removed ??= new Set()).add(node);
                if (!node.childElementCount) continue;
                for (const element of node.querySelectorAll('video, img')) {
                    if (media.has(element)) (removed ??= new Set()).add(element);
                }
            }
        }
        if (removed) {
            for (const element of removed) prune(element, media.get(element));
        }
        if (added) {
            let budget = scanLimit;
            for (const root of added) {
                let ancestor = root.parentElement;
                while (ancestor && !added.has(ancestor)) ancestor = ancestor.parentElement;
                if (ancestor) continue;
                budget = scan(root, budget);
                if (budget === 0) break;
            }
        }
        if (!updated) {
            if (removed && visible && queued && !queued.isConnected) choosePreview();
            return;
        }
        for (const target of updated) {
            const state = media.get(target);
            if (state) updateVideo(target, state);
            else track(target);
        }
        if (visible) choosePreview();
    });

    function allowManual(event) {
        if (!event.isTrusted || event.button > 0 || (event.type === 'keydown' &&
            (event.repeat || (event.key !== 'Enter' && event.key !== ' ')))) return;
        const target = event.target instanceof Element ? event.target.closest(playerTarget) : null;
        if (!target) return;
        const article = tweetFor(target);
        if (!article) return;
        const scope = playerFor(target, article);
        const videos = target.localName === 'video' ? [target] : scope.querySelectorAll('video');
        if (videos.length > 1) return;
        const grant = {tweet: new WeakRef(article), source: null, until: performance.now() + 3000};
        const [video] = videos;
        if (!video) {
            pending.set(scope, grant);
        } else if (tweetFor(video) === article) {
            const state = media.get(video);
            if (state?.held && event.type === 'pointerdown') return;
            if (state && state.tweet.deref() !== article) forget(video, state);
            protectedVideos.add(video);
            if (automatic === video) automatic = null;
            manual.set(video, grant);
            considerVideo(video);
            if (visible) choosePreview();
        }
    }

    function considerVideo(video) {
        if (video?.localName !== 'video') return;
        const state = media.get(video);
        if (state) updateVideo(video, state);
        else track(video);
    }

    function refreshVideos() {
        for (const video of trackedElements(videos)) updateVideo(video, media.get(video));
        if (visible) choosePreview();
    }

    function stop() {
        changes.disconnect();
        listeners.abort();
        visible?.disconnect();
        clearTimeout(dwell);
        visible = automatic = queued = null;
        if (urls?.createObjectURL === remember) urls.createObjectURL = createURL;
        if (urls?.revokeObjectURL === revoke) urls.revokeObjectURL = revokeURL;
        if (proto && Object.getOwnPropertyDescriptor(proto, 'src')?.set === assignVideoSource) {
            delete proto.src;
        }
        sources.clear();
        for (const element of allVideos()) {
            const state = media.get(element);
            cancelRelease(element, state);
            if (state.detached) collected.unregister(state.reference);
            restore(element, state);
        }
        distance?.disconnect();
        for (const element of trackedElements(photos)) restore(element, media.get(element));
        videos.clear();
        detachedVideos.clear();
        photos.clear();
        delete document[key];
    }

    const options = {capture: true, passive: true, signal: listeners.signal};
    document.addEventListener('pointerdown', allowManual, options);
    document.addEventListener('click', allowManual, options);
    document.addEventListener('seeking', event => {
        const video = event.target;
        if (video?.localName !== 'video') return;
        protectedVideos.add(video);
        const state = media.get(video);
        if (state) cancelRelease(video, state);
    }, options);
    for (const type of ['canplay', 'progress']) {
        document.addEventListener(type, event => {
            const state = media.get(event.target);
            if (state?.video) watchBuffer(event.target, state);
        }, options);
    }
    document.addEventListener('keydown', allowManual, options);
    for (const type of ['play', 'volumechange', 'loadedmetadata', 'emptied',
        'enterpictureinpicture', 'leavepictureinpicture']) {
        document.addEventListener(type, event => {
            considerVideo(event.target);
            if (visible && (type === 'play' || type === 'enterpictureinpicture' ||
                type === 'leavepictureinpicture')) choosePreview();
        }, options);
    }
    for (const type of ['pause', 'ended']) {
        document.addEventListener(type, event => {
            if (!visible) return;
            recordFrames(event.target);
            observations.delete(event.target);
            if (event.target === automatic && automatic.paused) {
                const state = media.get(automatic);
                if (state) state.blocked = true;
                automatic = null;
            }
            choosePreview();
        }, options);
    }
    document.addEventListener('scroll', () => {
        lastScroll = performance.now();
        if (lastScroll - scrollWindow >= 220) {
            scrollWindow = lastScroll;
            scrollDistance = 0;
        }
        const position = window.scrollY;
        scrollDistance += Math.abs(position - scrollPosition);
        scrollPosition = position;
        if (scrollDistance >= innerHeight * 0.65) rapidScrollUntil = lastScroll + 650;
        settlePreview();
    }, {passive: true, signal: listeners.signal});
    document.addEventListener('playing', e => recordFrames(e.target, true), options);
    document.addEventListener('timeupdate', e => recordFrames(e.target), options);
    document.addEventListener('waiting', e => {
        const v = e.target;
        if (observations.has(v) && !v.paused && !v.seeking && !document.hidden) frameStats.stalls++;
    }, options);
    document.addEventListener('loadstart', e => observations.delete(e.target), options);
    document.addEventListener('visibilitychange', refreshVideos, options);
    document.addEventListener('fullscreenchange', refreshVideos, options);
    window.addEventListener('pagehide', event => {
        if (!event.persisted) stop();
        else for (const video of trackedElements(videos)) cancelRelease(video, media.get(video));
    }, options);
    window.addEventListener('pageshow', refreshVideos, options);
    Object.defineProperties(stop, {
        setSmart: {value: setSmart},
        smart: {get: () => !!visible},
        activePreview: {get: () => !!(visible && automatic?.isConnected &&
            !document.hidden && !automatic.paused && !automatic.seeking &&
            automatic.readyState >= 2 && media.get(automatic)?.ratio >= 0.35 &&
            performance.now() - activeAt < 350 && performance.now() - lastScroll < 300)},
        frameStats: {get: () => ({...frameStats})},
        held: {get: () => {
            let count = 0;
            for (const v of trackedElements(videos)) if (v.isConnected && media.get(v).held) count++;
            return count;
        }},
        resumed: {get: () => resumed},
        assignments: {get: () => assignments},
        holds: {get: () => holds},
        released: {get: () => released},
        deferred: {get: () => deferred},
    });
    Object.defineProperty(document, key, {value: stop, configurable: true});
    setSmart(requested);
    changes.observe(document, {childList: true, subtree: true});
    if (document.documentElement) scan(document.documentElement, scanLimit);
})()
