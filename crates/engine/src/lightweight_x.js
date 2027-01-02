(() => {
    const key = Symbol.for('astra.lightweightX');
    if (document[key]) return;

    const tweet = 'article[data-testid="tweet"]';
    const photo = '[data-testid="tweetPhoto"]';
    const player = 'video, [data-testid="videoPlayer"], [data-testid="videoComponent"], [data-testid="playButton"]';
    const dialog = '[role="dialog"], [aria-modal="true"]';
    const limit = 192;
    const scanLimit = 4096;
    const media = new Map();
    const manual = new WeakMap();
    const listeners = new AbortController();

    function tweetFor(element) {
        return element.isConnected && !element.closest(dialog) ? element.closest(tweet) : null;
    }

    function change(element, state, name, value) {
        const previous = element.getAttribute(name);
        if (previous === value) return;
        state.attributes.set(name, {previous, value});
        if (value === null) element.removeAttribute(name);
        else element.setAttribute(name, value);
    }

    function restore(element, state) {
        for (const [name, {previous, value}] of state.attributes) {
            if (element.getAttribute(name) !== value) continue;
            if (previous === null) element.removeAttribute(name);
            else element.setAttribute(name, previous);
        }
        state.attributes.clear();
    }

    function forget(element, state) {
        if (state.video) viewport.unobserve(element);
        restore(element, state);
        media.delete(element);
    }

    function sourceOf(video) {
        return video.srcObject || video.getAttribute('src') || video.currentSrc;
    }

    function manualGrant(video, state) {
        const grant = manual.get(video);
        if (grant?.tweet !== state.tweet) return null;
        if (grant.source && grant.source === sourceOf(video)) return grant;
        return performance.now() < grant.until ? grant : null;
    }

    function updateVideo(video, state) {
        if (tweetFor(video) !== state.tweet) {
            forget(video, state);
            return;
        }
        const offscreen = document.hidden || state.near === false;
        const silent = video.muted || video.volume === 0;
        if (!offscreen || !silent || manualGrant(video, state) ||
            document.pictureInPictureElement === video || document.fullscreenElement?.contains(video)) {
            restore(video, state);
            return;
        }
        change(video, state, 'preload', 'none');
        change(video, state, 'autoplay', null);
        if (!video.paused) video.pause();
    }

    const viewport = new IntersectionObserver(entries => {
        for (const entry of entries) {
            const state = media.get(entry.target);
            if (!state) continue;
            state.near = entry.isIntersecting;
            updateVideo(entry.target, state);
        }
    }, {rootMargin: '256px 0px'});

    function track(element) {
        if (media.has(element) || media.size >= limit) return;
        const video = element.localName === 'video';
        // Apply the browser's own loading hint to timeline photos whose loading
        // priority the site hasn't specified. Keep sources and layout intact.
        if (!video && (element.localName !== 'img' || !element.closest(photo) || element.hasAttribute('loading'))) return;
        const article = tweetFor(element);
        if (!article) return;
        const state = {tweet: article, video, near: null, attributes: new Map()};
        media.set(element, state);
        if (video) viewport.observe(element);
        else change(element, state, 'loading', 'lazy');
    }

    function scan(root, budget) {
        if (root.nodeType !== Node.ELEMENT_NODE) return budget - 1;
        const walk = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
        for (let element = root; element && budget > 0 && media.size < limit; element = walk.nextNode()) {
            budget--;
            track(element);
        }
        return budget;
    }

    function prune() {
        for (const [element, state] of media) {
            if (tweetFor(element) !== state.tweet || (!state.video && !element.closest(photo))) {
                forget(element, state);
            }
        }
    }

    const changes = new MutationObserver(records => {
        if (records.length > 64) {
            prune();
            if (document.documentElement) scan(document.documentElement, scanLimit);
            return;
        }
        if (records.some(record => record.removedNodes.length)) prune();
        let budget = scanLimit;
        for (const record of records) {
            for (const node of record.addedNodes) {
                if (budget <= 0 || media.size >= limit) return;
                budget = scan(node, budget);
            }
        }
    });

    function allowManual(event) {
        if (!event.isTrusted || (event.type === 'pointerdown' && event.button !== 0) ||
            (event.type === 'keydown' && event.key !== 'Enter' && event.key !== ' ')) return;
        const target = event.target instanceof Element ? event.target.closest(player) : null;
        const video = target?.localName === 'video' ? target : target?.querySelector('video');
        // Some X player arrangements put the play button beside the element.
        const selected = video || (target?.getAttribute('data-testid') === 'playButton'
            ? target.closest(tweet)?.querySelector('video') : null);
        const article = selected && tweetFor(selected);
        if (!article) return;
        manual.set(selected, {tweet: article, source: sourceOf(selected), until: performance.now() + 3000});
        const state = media.get(selected);
        if (state) restore(selected, state);
    }

    function onPlay(event) {
        const video = event.target;
        let state = media.get(video);
        if (!state && video?.localName === 'video') {
            track(video);
            state = media.get(video);
        }
        if (!state?.video) return;
        const grant = manualGrant(video, state);
        if (grant) grant.source = sourceOf(video);
        updateVideo(video, state);
    }

    function stop() {
        changes.disconnect();
        viewport.disconnect();
        listeners.abort();
        for (const [element, state] of media) restore(element, state);
        media.clear();
        delete document[key];
    }

    const options = {capture: true, passive: true, signal: listeners.signal};
    document.addEventListener('pointerdown', allowManual, options);
    document.addEventListener('click', allowManual, options);
    document.addEventListener('keydown', allowManual, options);
    document.addEventListener('play', onPlay, options);
    document.addEventListener('visibilitychange', () => {
        for (const [element, state] of media) {
            if (state.video) updateVideo(element, state);
        }
    }, options);
    window.addEventListener('pagehide', stop, options);
    Object.defineProperty(document, key, {value: stop, configurable: true});
    changes.observe(document, {childList: true, subtree: true});
    if (document.documentElement) scan(document.documentElement, scanLimit);
})()
