(() => {
    const key = Symbol.for('astra.lightweightX');
    if (document[key]) return;

    const tweet = 'article, [role="article"], [data-testid="tweet"], [data-testid="post"]';
    const photo = '[data-testid="tweetPhoto"]';
    const player = '[data-testid="videoPlayer"]';
    const component = '[data-testid="videoComponent"]';
    const playButton = '[data-testid="playButton"]';
    const playerTarget = `video, ${player}, ${component}, ${playButton}`;
    const mediaTarget = `video, ${photo} img:not([loading])`;
    const dialog = '[role="dialog"], [aria-modal="true"]';
    const limit = 192;
    const scanLimit = 4096;
    const media = new WeakMap();
    const videos = new Set();
    const photos = new Set();
    const manual = new WeakMap();
    const pending = new WeakMap();
    const listeners = new AbortController();

    // The index supports restoration without keeping detached media or its article alive.
    function* trackedElements(references) {
        for (const reference of references) {
            const element = reference.deref();
            if (element) yield element;
            else references.delete(reference);
        }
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
            if (element.getAttribute('loading') === 'lazy') element.removeAttribute('loading');
            return;
        }
        for (const [name, {previous, value}] of state.attributes) {
            if (element.getAttribute(name) !== value) continue;
            if (previous === null) element.removeAttribute(name);
            else element.setAttribute(name, previous);
        }
        state.attributes.clear();
    }

    function forget(element, state) {
        if (state.video) manual.delete(element);
        (state.video ? videos : photos).delete(state.reference);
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
        if (tweetFor(video) !== state.tweet.deref()) {
            forget(video, state);
            track(video);
            return;
        }
        const silent = video.muted || video.volume === 0;
        if (manualGrant(video, state) || !silent ||
            document.pictureInPictureElement === video || document.fullscreenElement?.contains(video)) {
            restore(video, state);
            return;
        }
        change(video, state, 'preload', 'none');
        change(video, state, 'autoplay', null);
        if ('loading' in video && !video.hasAttribute('loading')) change(video, state, 'loading', 'lazy');
        if (!video.paused) video.pause();
    }

    function track(element) {
        if (media.has(element)) return;
        const video = element.localName === 'video';
        // Apply the browser's own loading hint to timeline photos whose loading
        // priority the site hasn't specified. Keep sources and layout intact.
        if (!video && (element.localName !== 'img' || !element.closest(photo) || element.hasAttribute('loading'))) return;
        const article = tweetFor(element);
        if (!article) return;
        if (videos.size + photos.size >= limit) {
            if (!video) return;
            const oldestPhoto = trackedElements(photos).next().value;
            if (oldestPhoto && videos.size + photos.size >= limit) {
                forget(oldestPhoto, media.get(oldestPhoto));
            }
            if (videos.size + photos.size >= limit) return;
        }
        const state = {tweet: new WeakRef(article), video, reference: new WeakRef(element)};
        (video ? videos : photos).add(state.reference);
        media.set(element, state);
        if (video) {
            state.attributes = new Map();
            const scope = playerFor(element, article);
            const pendingScope = pending.has(scope) ? scope : article;
            const grant = pending.get(pendingScope);
            if (grant) {
                pending.delete(pendingScope);
                if (!manual.has(element) && grant.tweet.deref() === article) manual.set(element, grant);
            }
            updateVideo(element, state);
        } else {
            element.setAttribute('loading', 'lazy');
        }
    }

    function scan(root, budget) {
        if (root.matches(mediaTarget)) {
            track(root);
            if (--budget === 0) return budget;
        }
        for (const element of root.querySelectorAll(mediaTarget)) {
            track(element);
            if (--budget === 0) break;
        }
        return budget;
    }

    function prune(references) {
        for (const element of trackedElements(references)) {
            const state = media.get(element);
            if (tweetFor(element) !== state.tweet.deref() || (!state.video && !element.closest(photo))) {
                forget(element, state);
            }
        }
    }

    const changes = new MutationObserver(records => {
        const added = new Set();
        const updated = new Set();
        let removedElements = false;
        for (const record of records) {
            if (record.type === 'attributes') {
                if (record.target.localName === 'video') updated.add(record.target);
                continue;
            }
            for (const node of record.addedNodes) {
                if (node.nodeType === Node.ELEMENT_NODE && node.isConnected) added.add(node);
            }
            if (!removedElements) {
                for (const node of record.removedNodes) {
                    if (node.nodeType !== Node.ELEMENT_NODE) continue;
                    removedElements = true;
                    break;
                }
            }
        }
        if (removedElements) {
            prune(videos);
            prune(photos);
        }
        let budget = scanLimit;
        for (const root of added) {
            let ancestor = root.parentElement;
            while (ancestor && !added.has(ancestor)) ancestor = ancestor.parentElement;
            if (ancestor) continue;
            budget = scan(root, budget);
            if (budget === 0) break;
        }
        for (const target of updated) {
            const state = media.get(target);
            if (state) updateVideo(target, state);
            else track(target);
        }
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
            if (state && state.tweet.deref() !== article) forget(video, state);
            manual.set(video, grant);
            considerVideo(video);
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
    }

    function stop() {
        changes.disconnect();
        listeners.abort();
        for (const element of trackedElements(videos)) restore(element, media.get(element));
        for (const element of trackedElements(photos)) restore(element, media.get(element));
        videos.clear();
        photos.clear();
        delete document[key];
    }

    const options = {capture: true, passive: true, signal: listeners.signal};
    document.addEventListener('click', allowManual, options);
    document.addEventListener('keydown', allowManual, options);
    for (const type of ['play', 'volumechange', 'loadedmetadata', 'emptied',
        'enterpictureinpicture', 'leavepictureinpicture']) {
        document.addEventListener(type, event => considerVideo(event.target), options);
    }
    document.addEventListener('visibilitychange', refreshVideos, options);
    document.addEventListener('fullscreenchange', refreshVideos, options);
    window.addEventListener('pagehide', stop, options);
    Object.defineProperty(document, key, {value: stop, configurable: true});
    changes.observe(document, {childList: true, subtree: true,
        attributeFilter: ['preload', 'autoplay', 'muted']});
    if (document.documentElement) scan(document.documentElement, scanLimit);
})()
