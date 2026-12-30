function (args) {
    'use strict';

    const [path, update] = args;
    const inChat = () => window.top === window && location.origin === 'https://www.twitch.tv' &&
        location.pathname === path && /^\/popout\/[a-z0-9_]{1,25}\/chat$/i.test(path);
    if (!inChat()) return 'changed';

    const key = Symbol.for('astra.twitch.chat.emoteImages');
    if (update === null) {
        window[key]?.stop();
        return 'disabled';
    }

    const root = document.querySelector('[data-test-selector="chat-scrollable-area__message-container"]');
    if (!root) return 'unready';

    const [provider, entries] = update;
    const imagePatterns = {
        bttv: /^https:\/\/cdn\.betterttv\.net\/emote\/[0-9a-f]{24}\/1x$/,
        seventv: /^https:\/\/cdn\.7tv\.app\/emote\/[0-9a-zA-Z]{24,26}\/1x(?:_static)?\.webp$/,
    };
    const pattern = imagePatterns[provider];
    if (!(pattern instanceof RegExp)) return 'invalid';

    const catalog = new Map();
    for (const [code, url] of entries.slice(0, 4096)) {
        if (code.length > 128 || !/^\S+$/u.test(code) || !pattern.test(url)) continue;
        if (!catalog.has(code)) catalog.set(code, url);
    }
    if (catalog.size === 0) return 'invalid';

    window[key]?.stop();

    const fragment = '[data-a-target="chat-line-message-body"] > span[data-a-target="chat-message-text"]';
    const outputMarker = 'data-astra-chat-emote-output';
    const rendered = new Map();
    let checked = new WeakMap();
    const limit = 160;
    let scheduled = 0;
    let health = 0;

    function restore(source, original) {
        original.imageListeners.abort();
        for (const image of original.pendingImages) image.removeAttribute('src');
        original.output.remove();
        if (source.style.display === 'none') {
            source.style.setProperty('display', original.display, original.priority);
        }
        rendered.delete(source);
    }

    function replace(source) {
        // Preserve the original text node and let Twitch keep ownership of it.
        // Only a newly created sibling is populated with the display copy.
        if (source.hidden || source.style.display === 'none' ||
            source.childNodes.length !== 1 || source.firstChild.nodeType !== Node.TEXT_NODE) return;
        const text = source.firstChild.data;
        if (text.length > 2048 || checked.get(source) === text) return;
        checked.set(source, text);
        const parts = text.split(/(\s+)/u);
        if (!parts.some(part => catalog.has(part))) return;
        const output = document.createElement('span');
        output.className = 'text-fragment';
        output.setAttribute(outputMarker, '');
        const imageListeners = new AbortController();
        const pendingImages = new Set();
        const imageOptions = { once: true, signal: imageListeners.signal };
        let substituted = 0;
        for (const token of parts) {
            if (token === '') continue;
            const imageUrl = catalog.get(token);
            if (!imageUrl || substituted === 16) {
                output.append(token);
                continue;
            }
            ++substituted;
            const slot = document.createElement('span');
            slot.textContent = token;
            const image = new Image();
            image.alt = token;
            image.title = token;
            image.decoding = 'async';
            image.referrerPolicy = 'no-referrer';
            if (provider === 'seventv') image.crossOrigin = 'anonymous';
            image.style.cssText = 'height:1.55em;width:auto;max-width:6em;object-fit:contain;vertical-align:middle';
            pendingImages.add(image);
            image.addEventListener('load', () => {
                pendingImages.delete(image);
                if (!document.hidden && root.contains(output) && image.naturalWidth > 0) {
                    slot.replaceChildren(image);
                }
            }, imageOptions);
            image.addEventListener('error', () => pendingImages.delete(image), imageOptions);
            image.src = imageUrl;
            output.append(slot);
        }
        if (substituted === 0) return;
        rendered.set(source, {
            text, output, display: source.style.display,
            priority: source.style.getPropertyPriority('display'), imageListeners, pendingImages,
        });
        source.style.display = 'none';
        source.after(output);
    }

    function reconcile() {
        scheduled = 0;
        if (!root.isConnected || !inChat()) {
            stop();
            return;
        }
        if (document.hidden) return;
        const fragments = root.querySelectorAll(fragment);
        const recent = new Set();
        for (let i = Math.max(0, fragments.length - limit); i < fragments.length; ++i) {
            recent.add(fragments[i]);
        }
        for (const [source, original] of rendered) {
            if (!recent.has(source) || source.nextSibling !== original.output ||
                source.textContent !== original.text) {
                restore(source, original);
                checked.delete(source);
            }
        }
        for (const source of recent) {
            if (!rendered.has(source)) replace(source);
        }
        observer.takeRecords();
    }

    const observer = new MutationObserver(records => {
        if (document.hidden || scheduled) return;
        for (const { target } of records) {
            const element = target.nodeType === Node.ELEMENT_NODE ? target : target.parentElement;
            if (element?.closest(`[${outputMarker}]`)) continue;
            scheduled = setTimeout(reconcile, 80);
            break;
        }
    });

    function pause() {
        observer.disconnect();
        clearTimeout(scheduled);
        scheduled = 0;
        clearInterval(health);
        health = 0;
        for (const [source, original] of rendered) restore(source, original);
        checked = new WeakMap();
    }

    function visibilityChanged() {
        if (document.hidden) {
            // Release Astra's image copies while Twitch keeps receiving chat.
            pause();
            return;
        }
        if (!root.isConnected || !inChat()) {
            stop();
            return;
        }
        if (!health) {
            health = setInterval(() => {
                if (!root.isConnected || !inChat()) stop();
            }, 1500);
        }
        observer.observe(root, { childList: true, subtree: true, characterData: true });
        reconcile();
    }

    function stop() {
        pause();
        document.removeEventListener('visibilitychange', visibilityChanged);
        window.removeEventListener('pagehide', stop);
        if (window[key]?.stop === stop) delete window[key];
    }

    window.addEventListener('pagehide', stop, { once: true });
    document.addEventListener('visibilitychange', visibilityChanged);
    window[key] = { stop };
    visibilityChanged();
    return 'enabled';
}
