(() => {
    const key = Symbol.for('astra.lightweightSlickdeals');
    if (document[key] || !CSS.supports('content-visibility', 'auto')) return;

    // The frontpage's square image containers reserve their own space. Let
    // Chromium skip rendering their offscreen contents and leave the site's
    // eager images, responsive sources, and deal links in place.
    const style = new CSSStyleSheet();
    style.replaceSync(`
        @media screen {
            .frontpageGrid__feedItem .dealCardGridV2__imageContainer:has(img[data-qa="deal-card-image"][loading="lazy"]) {
                content-visibility: auto;
            }
        }
    `);

    Object.defineProperty(document, key, {
        configurable: true,
        value() {
            document.adoptedStyleSheets = document.adoptedStyleSheets.filter(sheet => sheet !== style);
            delete document[key];
        },
    });
    document.adoptedStyleSheets.push(style);
})()
