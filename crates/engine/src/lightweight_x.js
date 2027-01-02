(() => {
    const key = Symbol.for('astra.lightweightX');
    if (document[key]) return;

    const tweet = 'article[data-testid="tweet"]';
    const photo = '[data-testid="tweetPhoto"]';
    const player = '[data-testid="videoPlayer"]';
    const component = '[data-testid="videoComponent"]';
    const playButton = '[data-testid="playButton"]';
    const playerTarget = `video, ${player}, ${component}, ${playButton}`;
    const dialog = '[role="dialog"], [aria-modal="true"]';
    const limit = 192;
    const scanLimit = 4096;
    const media = new Map();
    const photos = new Set();
    const manual = new WeakMap();
    const pending = new WeakMap();
    const listeners = new AbortController();

    function tweetFor(element) {
        return element.isConnected && !element.closest(dialog) ? element.closest(tweet) : null;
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
        for (const [name, {previous, value}] of state.attributes) {
            if (element.getAttribute(name) !== value) continue;
            if (previous === null) element.removeAttribute(name);
            else element.setAttribute(name, previous);
        }
        state.attributes.clear();
    }

    function forget(element, state) {
        if (state.video) manual.delete(element);
        else photos.delete(element);
        restore(element, state);
        media.delete(element);
    }

    function sourceOf(video) {
        return video.srcObject || video.getAttribute('src') || video.currentSrc;
    }

    function manualGrant(video, state) {
        const grant = manual.get(video);
        if (grant?.tweet !== state.tweet) return false;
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
        if (tweetFor(video) !== state.tweet) {
            forget(video, state);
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
        if (media.size >= limit) {
            const oldestPhoto = photos.values().next().value;
            if (!video || !oldestPhoto) return;
            forget(oldestPhoto, media.get(oldestPhoto));
        }
        const state = {tweet: article, video, attributes: new Map()};
        media.set(element, state);
        if (video) {
            const scope = playerFor(element, article);
            const pendingScope = pending.has(scope) ? scope : article;
            const grant = pending.get(pendingScope);
            if (grant) {
                pending.delete(pendingScope);
                if (grant.tweet === article) manual.set(element, grant);
            }
            updateVideo(element, state);
        } else {
            photos.add(element);
            change(element, state, 'loading', 'lazy');
        }
    }

    function scan(root, budget) {
        if (root.nodeType !== Node.ELEMENT_NODE) return budget - 1;
        const walk = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
        for (let element = root; element && budget > 0; element = walk.nextNode()) {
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
        const children = records.filter(record => record.type === 'childList');
        if (children.length > 64) {
            prune();
            if (document.documentElement) scan(document.documentElement, scanLimit);
        } else {
            if (children.some(record => record.removedNodes.length)) prune();
            let budget = scanLimit;
            for (const record of children) {
                for (const node of record.addedNodes) {
                    if (budget <= 0) break;
                    budget = scan(node, budget);
                }
            }
        }
        const updated = new Set();
        for (const {type, target} of records) {
            if (type === 'attributes' && media.get(target)?.video && !updated.has(target)) {
                updated.add(target);
                updateVideo(target, media.get(target));
            }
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
        const grant = {tweet: article, source: null, until: performance.now() + 3000};
        const [video] = videos;
        if (!video) {
            pending.set(scope, grant);
        } else if (tweetFor(video) === article) {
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
        for (const [element, state] of media) {
            if (state.video) updateVideo(element, state);
        }
    }

    function stop() {
        changes.disconnect();
        listeners.abort();
        for (const [element, state] of media) restore(element, state);
        media.clear();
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
