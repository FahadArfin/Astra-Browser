"""Exercise the public Slickdeals Lite feed in a disposable headless browser.

Run on Windows with websockets>=15,<17: python -B tests/slickdeals_lite.py
The renderer readings cover the isolated browser's CDP renderer roster. They
exclude the browser, GPU, and network processes and describe a live snapshot.
"""

import argparse
from contextlib import contextmanager
import json
import sys
import time

from x_churn import ROOT, browser_path, headless

sys.path.insert(0, str(ROOT / "benchmarks"))
from counters import WindowsMetrics  # noqa: E402


URL = "https://slickdeals.net/"
SCRIPT = ROOT / "crates/engine/src/slickdeals_lite.js"
ROW = 'li[data-qa="frontpage-feed-item"][data-item-type="deal"]'
LINK = 'a[data-qa="deal-card-title"][href]'
VISIBLE_ROW = f"#astra-lite {ROW}:not([hidden])"
FRONTPAGE = """location.protocol === 'https:' && location.pathname === '/' &&
    ['slickdeals.net', 'www.slickdeals.net'].includes(location.hostname)"""


def wait_for(description, probe, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := probe():
            return result
        time.sleep(0.1)
    raise RuntimeError(f"Timed out waiting for {description}")


class FrameNavigationFilter:
    """Handle CDP Fetch pauses while the regular client waits for command replies."""

    def __init__(self, wire, session, root_frame):
        self.wire = wire
        self.session = session
        self.root_frame = root_frame
        self.command_id = 0
        self.blocked = 0

    def send(self, message):
        return self.wire.send(message)

    def recv(self, timeout):
        deadline = time.monotonic() + timeout
        while True:
            message = self.wire.recv(timeout=max(0, deadline - time.monotonic()))
            reply = json.loads(message)
            if reply.get("id", 0) < 0 and "error" in reply:
                raise RuntimeError(f"Failed to handle a paused navigation: {reply['error']}")
            if reply.get("method") != "Fetch.requestPaused" or reply.get("sessionId") != self.session:
                return message

            request = reply["params"]
            params = {"requestId": request["requestId"]}
            method = "Fetch.continueRequest"
            if request["resourceType"] == "Script" or request["frameId"] != self.root_frame:
                self.blocked += 1
                method = "Fetch.failRequest"
                params["errorReason"] = "BlockedByClient"
            # Keep the interceptor's command IDs distinct from the client's positive IDs.
            self.command_id -= 1
            self.wire.send(json.dumps({
                "id": self.command_id, "method": method, "params": params, "sessionId": self.session,
            }))


@contextmanager
def block_frame_navigations(cdp, session):
    root = cdp.call("Page.getFrameTree", session=session)["frameTree"]["frame"]["id"]
    original = cdp.wire
    interceptor = FrameNavigationFilter(original, session, root)
    cdp.wire = interceptor
    try:
        cdp.call("Fetch.enable", {"patterns": [{"resourceType": "Document"}, {"resourceType": "Script"}]}, session)
        try:
            yield interceptor
        finally:
            cdp.call("Fetch.disable", session=session)
    finally:
        cdp.wire = original


def document_renderer(cdp, session):
    marker = "astra-slickdeals-lite-smoke"
    cdp.call("Tracing.start", {"categories": "blink.user_timing", "transferMode": "ReportEvents"})
    cdp.evaluate(session, f"performance.mark('{marker}'); performance.clearMarks('{marker}'); null")
    # Trace events can arrive before the Tracing.end reply. Read both together.
    cdp.sequence += 1
    cdp.wire.send(json.dumps({"id": cdp.sequence, "method": "Tracing.end"}))
    deadline = time.monotonic() + 8
    pids = set()
    acknowledged = False
    complete = False
    while not (acknowledged and complete):
        try:
            event = json.loads(cdp.wire.recv(timeout=max(0, deadline - time.monotonic())))
        except TimeoutError as error:
            raise RuntimeError("Timed out identifying the Lite document renderer through CDP") from error
        if event.get("id") == cdp.sequence:
            if "error" in event:
                raise RuntimeError(f"Could not finish the CDP trace: {event['error']}")
            acknowledged = True
        elif event.get("method") == "Tracing.dataCollected":
            pids.update(item["pid"] for item in event["params"]["value"] if item["name"] == marker)
        elif event.get("method") == "Tracing.tracingComplete":
            if event["params"].get("dataLossOccurred"):
                raise RuntimeError("The document renderer CDP trace lost data")
            complete = True
    if len(pids) != 1:
        raise RuntimeError("Could not identify the Lite document renderer through CDP tracing")
    return pids.pop()


def renderer_memory(cdp, metrics, document_pid):
    def renderer_pids():
        processes = cdp.call("SystemInfo.getProcessInfo")["processInfo"]
        return sorted({item["id"] for item in processes if item["type"] == "renderer"})

    def sample():
        pids = renderer_pids()
        readings = [
            {"pid": pid, "privateWorkingSetBytes": metrics._process_memory(pid, None)[0]}
            for pid in pids
        ]
        if document_pid not in pids or renderer_pids() != pids:
            return None
        if any(not row["privateWorkingSetBytes"] for row in readings):
            return None
        total = sum(row["privateWorkingSetBytes"] for row in readings)
        document = next(row for row in readings if row["pid"] == document_pid)
        return {
            "processes": readings,
            "privateWorkingSetBytes": total,
            "privateWorkingSetMiB": round(total / 2**20, 2),
            "documentRenderer": {
                **document,
                "privateWorkingSetMiB": round(document["privateWorkingSetBytes"] / 2**20, 2),
            },
        }

    return wait_for("private working-set readings for a stable CDP renderer roster", sample, 2)


def measure(executable, script):
    with headless(executable) as cdp, WindowsMetrics() as metrics:
        report = {"browser": cdp.call("Browser.getVersion")["product"]}
        targets = cdp.call("Target.getTargets")["targetInfos"]
        page = next(item for item in targets if item["type"] == "page" and item["url"] == "about:blank")
        session = cdp.call("Target.attachToTarget", {
            "targetId": page["targetId"], "flatten": True,
        })["sessionId"]

        def evaluate(expression):
            return cdp.evaluate(session, expression)

        source_selector = json.dumps(f"{ROW} {LINK}")
        with block_frame_navigations(cdp, session) as frame_filter:
            navigation = cdp.call("Page.navigate", {"url": URL}, session)
            if "errorText" in navigation:
                raise RuntimeError(f"Slickdeals navigation failed: {navigation['errorText']}")
            wait_for("the public homepage to finish loading with external scripts blocked", lambda: evaluate(
                f"({FRONTPAGE}) && document.readyState !== 'loading' && "
                f"Boolean(document.querySelector({source_selector}))"
            ))
            source_links = set(evaluate(f"""
                Array.from(document.querySelectorAll({source_selector}), link =>
                    new URL(link.pathname, location.origin).href)
            """))
            evaluate(script + "(true)")
        report["blockedScriptsAndFrames"] = frame_filter.blocked
        report["sourceDealLinks"] = len(source_links)
        wait_for("the Lite feed to apply", lambda: evaluate(
            "Boolean(document.querySelector('#astra-lite #astra-full[href]'))"
        ), 3)

        def visible_deal_links():
            return evaluate(f"""
                Array.from(document.querySelectorAll(
                    {json.dumps(f'{VISIBLE_ROW} {LINK}')}
                )).filter(link => link.getClientRects().length && link.textContent.trim())
                  .map(link => link.href)
            """)

        def card_stats():
            return evaluate(f"""
                (() => {{
                    const cards = Array.from(document.querySelectorAll({json.dumps(VISIBLE_ROW)}));
                    const images = cards.flatMap(card => Array.from(card.querySelectorAll('img')));
                    return {{
                        cards: cards.length,
                        withPrice: cards.filter(card => card.querySelector('b')?.textContent.trim()).length,
                        images: images.length,
                        lazyImages: images.filter(image => image.loading === 'lazy').length,
                        loadedImages: images.filter(image => image.complete && image.naturalWidth > 0).length,
                    }};
                }})()
            """)

        initial_links = visible_deal_links()
        if len(initial_links) != min(24, len(source_links)) or not set(initial_links) <= source_links:
            raise RuntimeError("Lite did not render the initial batch of source deal links")
        report["initialDealLinks"] = len(initial_links)
        initial_cards = wait_for("at least one deal image to load", lambda: (
            stats if (stats := card_stats())["loadedImages"] else None
        ), 3)
        if not initial_cards["withPrice"] or initial_cards["lazyImages"] != initial_cards["images"]:
            raise RuntimeError(f"Lite did not render prices and lazy deal images: {initial_cards}")
        report["initialCards"] = initial_cards

        # Give removed frames time to exit before sampling the browser's current roster.
        time.sleep(1)
        document_pid = document_renderer(cdp, session)
        report["initialRendererMemory"] = renderer_memory(cdp, metrics, document_pid)

        evaluate("document.querySelector('#astra-more').scrollIntoView({block: 'end'})")
        wait_for("scrolling to move below the initial viewport", lambda: evaluate("scrollY > 0"), 2)
        more_links = wait_for("more deals to render when scrolling to the feed footer", lambda: (
            links if len(links := visible_deal_links()) > len(initial_links) else None
        ), 2)
        if more_links[:len(initial_links)] != initial_links or not set(more_links) <= source_links:
            raise RuntimeError("Scrolling to more deals changed existing links or added unknown links")
        report["expandedDealLinks"] = len(more_links)
        report["expandedCards"] = card_stats()
        report["scrollY"] = evaluate("scrollY")
        report["expandedRendererMemory"] = renderer_memory(cdp, metrics, document_pid)

        full_site = evaluate("document.querySelector('#astra-full').href")
        if full_site not in (URL + "?astra=full", "https://www.slickdeals.net/?astra=full"):
            raise RuntimeError("The Lite Full Site link did not point to the public homepage opt-out")
        evaluate("document.querySelector('#astra-full').click()")
        report["fullSite"] = wait_for("the full Slickdeals homepage to load", lambda: evaluate(
            f"({FRONTPAGE}) && location.search === '?astra=full' && "
            "document.readyState !== 'loading' && !document.querySelector('#astra-lite') && "
            f"document.querySelector({source_selector}) && location.href"
        ))
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", help="Path to the Edge or Chromium executable")
    options = parser.parse_args()
    result = measure(browser_path(options.browser), SCRIPT.read_text(encoding="utf-8"))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
