(function (origin, path, extensionId) {
    if (window !== window.top || location.origin !== origin || location.pathname !== path) {
        return null;
    }
    const entry = document.getElementById('ffz-script');
    if (document.body?.dataset.ffzSource !== 'extension' ||
        document.body.dataset.ffzExtension !== extensionId ||
        !(entry instanceof HTMLScriptElement)) {
        return null;
    }
    const bootstrap = `chrome-extension://${extensionId}/web/avalon.js`;
    const source = entry.src;
    // The publisher appends Date.now() as a cache-buster. Match the whole
    // extension authority and script path, followed only by that parameter.
    if (source !== bootstrap &&
        !(source.startsWith(bootstrap) && /^\?_=[0-9]{1,16}$/.test(source.slice(bootstrap.length)))) {
        return null;
    }

    const chat = document.querySelector('.chat-scrollable-area__message-container');
    if (!chat) return [];
    const images = chat.querySelectorAll(
        ':is(.chat-line__message, [data-a-target="chat-line-message"]) img.ffz-emote[data-provider="ffz"]'
    );
    const codes = new Set();
    for (let i = images.length - 1; i >= Math.max(0, images.length - 192) && codes.size < 48; i--) {
        const image = images[i];
        if (!image.complete || image.naturalWidth === 0) continue;
        const {id} = image.dataset;
        const {alt, currentSrc} = image;
        if (!/^[1-9][0-9]{0,19}$/.test(id ?? '') ||
            !/^[a-zA-Z0-9_][a-zA-Z0-9_+.-]{0,63}$/.test(alt)) continue;
        const prefix = `https://cdn.frankerfacez.com/emote/${id}/`;
        if (currentSrc.startsWith(prefix) && /^(?:animated\/)?[124]$/.test(currentSrc.slice(prefix.length))) {
            codes.add(alt);
        }
    }
    return [...codes];
})
