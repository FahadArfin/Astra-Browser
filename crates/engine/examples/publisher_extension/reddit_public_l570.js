(expectedUrl, extensionId) => {
    if (location.href !== expectedUrl || document.readyState !== "complete") {
        return null;
    }
    const nav = document.getElementById("header-bottom-right");
    const posts = [...document.querySelectorAll(
        '#siteTable.linklisting > .thing.link[data-fullname^="t3_"]',
    )];
    const selected = [];
    posts.forEach((post, index) => {
        if (post.classList.contains("res-selected") ||
            post.querySelector(":scope > .entry.res-selected")) {
            selected.push(index);
        }
    });
    const version = document.getElementById("RESConsoleVersion");
    const timing = performance.getEntriesByType("navigation")[0];
    return {
        listing: posts.length >= 2 &&
            document.documentElement.getAttribute("xmlns") === "http://www.w3.org/1999/xhtml" &&
            !document.body.classList.contains("loggedin") &&
            !!nav?.querySelector('.user a:is(.login-required, [href*="/login"])'),
        settled: timing?.domComplete > 0 && performance.now() - timing.domComplete >= 500,
        publisher_match: !!extensionId && version?.textContent === "5.26.3" &&
            version.dataset.id === extensionId,
        version_present: !!version,
        navbar: !!nav?.closest(".res-navTop"),
        selection_present: selected.length > 0,
        selected: selected.length === 1 ? selected[0] : null,
        page_focused: document.activeElement === document.body ||
            document.activeElement === document.documentElement,
    };
}
