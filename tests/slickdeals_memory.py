"""Compare Slickdeals's public homepage in fresh headless Edge profiles.

Run with `websockets>=15,<17` installed: python -B tests/slickdeals_memory.py
Compares compact V8 settings against earlier idle cleanup plus image hints.
The live site and network can vary between arms. The heap and image counters
describe the sampled renderer and document; they cannot measure process RAM.
"""

import argparse
import json
import time

from x_churn import ROOT, browser_path, headless


URL = "https://slickdeals.net/"
SCRIPT = ROOT / "crates/engine/src/lightweight_slickdeals.js"
SAMPLE_SECONDS = 9.25
ARM_SECONDS = 11

MARK_START = """
(() => {
    if (window !== window.top || !['slickdeals.net', 'www.slickdeals.net'].includes(location.hostname)) return;
    document[Symbol.for('astra.slickdealsProbeStarted')] = document.readyState === 'loading' &&
        !document.body && Boolean(document[Symbol.for('astra.lightweightSlickdeals')]);
})();
"""

PAGE_COUNTS = """
(() => {
    const images = Array.from(document.images);
    const cards = images.filter(image => image.matches('[data-qa="deal-card-image"]'));
    const loaded = images.filter(image => image.complete && image.naturalWidth > 0);
    const containers = document.querySelectorAll('.frontpageGrid__feedItem .dealCardGridV2__imageContainer' +
        ':has(img[data-qa="deal-card-image"][loading="lazy"])');
    const sampleContainer = containers[0];
    const cleanup = document[Symbol.for('astra.lightweightSlickdeals')];
    const navigation = performance.getEntriesByType('navigation')[0];
    const counts = {
        homepage: location.protocol === 'https:' && location.pathname === '/' &&
            ['slickdeals.net', 'www.slickdeals.net'].includes(location.hostname) && cards.length > 0,
        responseStatus: navigation?.responseStatus ?? 0,
        documentReady: document.readyState !== 'loading',
        scriptAtDocumentStart: document[Symbol.for('astra.slickdealsProbeStarted')] === true,
        scriptActive: typeof cleanup === 'function',
        images: images.length,
        loadedImages: loaded.length,
        loadedIntrinsicPixels: loaded.reduce((sum, image) => sum + image.naturalWidth * image.naturalHeight, 0),
        imageResourceEntries: performance.getEntriesByType('resource')
            .filter(resource => resource.initiatorType === 'img').length,
        dealCardImages: cards.length,
        lazyDealCardImages: cards.filter(image => image.loading === 'lazy').length,
        highPriorityDealCardImages: cards.filter(image => image.fetchPriority === 'high').length,
        loadedDealCardImages: cards.filter(image => image.complete && image.naturalWidth > 0).length,
        eligibleImageContainers: containers.length,
        sampleContainerContentVisibilityAuto: Boolean(sampleContainer &&
            getComputedStyle(sampleContainer).contentVisibility === 'auto'),
    };
    if (counts.scriptActive) {
        cleanup();
        counts.scriptCleanupRestored = !document[Symbol.for('astra.lightweightSlickdeals')] &&
            Boolean(sampleContainer && getComputedStyle(sampleContainer).contentVisibility !== 'auto');
    }
    return counts;
})()
"""


class DeadlineWire:
    def __init__(self, wire, deadline):
        self.wire = wire
        self.deadline = deadline

    def send(self, message):
        if time.monotonic() >= self.deadline:
            raise TimeoutError
        self.wire.send(message)

    def recv(self, timeout):
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError
        return self.wire.recv(timeout=min(timeout, remaining))


def measure(executable, script):
    flags = "--optimize-for-size --memory-saver-mode"
    if script:
        flags += " --gc-memory-reducer-start-delay-ms=5000 --memory-reducer-delay-ms=3000 --flush-baseline-code"
    with headless(executable, js_flags=flags) as cdp:
        result = {"browser": cdp.call("Browser.getVersion")["product"]}
        targets = cdp.call("Target.getTargets")["targetInfos"]
        page = next(item for item in targets if item["type"] == "page" and item["url"] == "about:blank")
        session = cdp.call("Target.attachToTarget", {"targetId": page["targetId"], "flatten": True})["sessionId"]
        cdp.call("Page.enable", session=session)
        cdp.call("Page.addScriptToEvaluateOnNewDocument", {"source": script + "\n;\n" + MARK_START}, session)

        started = time.monotonic()
        wire = cdp.wire
        cdp.wire = DeadlineWire(wire, started + ARM_SECONDS)
        try:
            navigation = cdp.call("Page.navigate", {"url": URL}, session)
            if "errorText" in navigation:
                result["status"] = "navigation_failed"
                return result
            time.sleep(max(0, started + SAMPLE_SECONDS - time.monotonic()))
            result["sampleSeconds"] = round(time.monotonic() - started, 3)
            result["heapBytesBeforeGc"] = cdp.call("Runtime.getHeapUsage", session=session)
            cdp.call("HeapProfiler.collectGarbage", session=session)
            heap = cdp.call("Runtime.getHeapUsage", session=session)
            result["heapBytesAfterGc"] = {
                "js": int(heap["usedSize"]),
                "embedder": int(heap["embedderHeapUsedSize"]),
                "backingStorage": int(heap["backingStorageSize"]),
            }
            result["dom"] = cdp.call("Memory.getDOMCounters", session=session)
            observed = cdp.evaluate(session, PAGE_COUNTS)
            result["page"] = observed
            if not observed["homepage"] or not observed["documentReady"]:
                result["status"] = "homepage_unavailable"
            elif (observed["scriptAtDocumentStart"] != bool(script)
                  or observed["scriptActive"] != bool(script)):
                result["status"] = "unexpected_script_state"
            elif (not observed["eligibleImageContainers"]
                  or observed["sampleContainerContentVisibilityAuto"] != bool(script)
                  or (script and not observed["scriptCleanupRestored"])):
                result["status"] = "unexpected_image_style"
            else:
                result["status"] = "sampled"
        except TimeoutError:
            result["status"] = "sampling_deadline_exceeded"
        finally:
            cdp.wire = wire
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", help="Path to the Edge executable")
    options = parser.parse_args()
    executable = browser_path(options.browser)
    script = SCRIPT.read_text(encoding="utf-8")
    results = {
        "control": measure(executable, ""),
        "lightweight": measure(executable, script),
    }
    print(json.dumps(results, indent=2))
    return 0 if all(arm["status"] == "sampled" for arm in results.values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
