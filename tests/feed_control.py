"""Exercise public-feed telemetry against the same contract on a loopback-only page."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import urlsplit

PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra feed control</title>
<link rel="icon" href="data:,">
<style>
body { margin:0; background:#303840; color:white; font:18px system-ui }
article { display:grid; place-items:center; height:259px; border-bottom:1px solid #75869a }
</style>
<main data-testid="postsFeed"></main>
<script>
const feed = document.querySelector('main');
let count = 0, loading = false;
const append = () => {
  const batch = document.createDocumentFragment();
  for (let row = 0; row < 14; row++) {
    const card = document.createElement('article');
    card.dataset.testid = 'feedItem-by-control';
    card.textContent = 'Local control card ' + ++count;
    batch.append(card);
  }
  feed.append(batch);
};
append();
addEventListener('scroll', async () => {
  if (loading || document.scrollingElement.scrollHeight - scrollY > 2 * innerHeight) return;
  loading = true;
  try {
    const page = await fetch('/xrpc/app.bsky.feed.getAuthorFeed?cursor=' + count);
    if ((await page.json()).ok) append();
  } finally {
    loading = false;
  }
}, {passive: true});
</script>"""


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        route = urlsplit(self.path)
        if self.path == "/control":
            media, body = "text/html; charset=utf-8", PAGE
        elif (route.path == "/xrpc/app.bsky.feed.getAuthorFeed" and not route.netloc
              and route.query.removeprefix("cursor=").isdigit()):
            media, body = "application/json", b'{"ok":true}'
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", media)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


@contextmanager
def loopback_control():
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()
