(config => {
  const {url, apiOrigins, apiPath, sampleMs} = config;
  const cardSelector = '[data-testid="postsFeed"] [data-testid^="feedItem-by-"]';
  const matches = () => window === window.top && location.href === url;
  const layout = () => ({
    expected_page: matches(), visible: document.visibilityState === 'visible',
    y: scrollY, height: document.scrollingElement.scrollHeight, viewport: innerHeight,
    mounted_cards: document.querySelectorAll(cardSelector).length,
  });
  const initial = layout();
  if (!initial.expected_page || !initial.visible || initial.mounted_cards < 3 ||
      initial.y > 1 || initial.height < initial.viewport * 2) return initial;

  let started, lastWheel, lastFrame, firstMotion, lastMotion, firstFrameDelay;
  let previousY = initial.y, largestMotionGap = 0, nextLayout = 0;
  let wheelCount = 0, hidden = false, changedPage = false, done = false;
  let checkpoint = initial.height, checkpointTime = 0, cursorFailures = 0;
  let cursorCompletions = 0, candidate;
  const pages = [], gaps = [], movingGaps = [];

  const observeResources = new PerformanceObserver(list => {
    for (const entry of list.getEntries()) {
      if (started === undefined || done || entry.startTime < started) continue;
      if (entry.initiatorType !== 'fetch' && entry.initiatorType !== 'xmlhttprequest') continue;
      const request = new URL(entry.name);
      if (!apiOrigins.includes(request.origin) || request.pathname !== apiPath ||
          !request.searchParams.has('cursor')) continue;
      if (entry.responseStatus >= 400) {
        ++cursorFailures;
      } else {
        ++cursorCompletions;
        if (entry.startTime >= checkpointTime && entry.responseEnd > entry.startTime) {
          candidate = {start: entry.startTime, end: entry.responseEnd};
        }
      }
    }
  });
  observeResources.observe({type: 'resource'});

  function inspectExtension(y, now) {
    const {height, viewport} = layout();
    if (!candidate || now < candidate.end || lastWheel <= candidate.end ||
        height - checkpoint < viewport * 0.5 || y + viewport <= checkpoint + 16) return;
    const visibleBeyondCheckpoint = Array.from(document.querySelectorAll(cardSelector)).some(card => {
      const rect = card.getBoundingClientRect();
      if (rect.bottom <= 0 || rect.top >= viewport || rect.width <= 0 ||
          rect.top + y <= checkpoint || rect.left >= innerWidth || rect.right <= 0) return false;
      const x = (Math.max(0, rect.left) + Math.min(innerWidth, rect.right)) / 2;
      const visibleY = (Math.max(0, rect.top) + Math.min(viewport, rect.bottom)) / 2;
      return card.contains(document.elementFromPoint(x, visibleY));
    });
    if (!visibleBeyondCheckpoint) return;
    pages.push({
      previous_height_css_px: checkpoint, height_css_px: height, y_css_px: y,
      request_start_ms: candidate.start - started,
      response_end_ms: candidate.end - started, reached_new_card_ms: now - started,
    });
    checkpoint = height;
    checkpointTime = now;
    candidate = undefined;
  }

  function sample(stamp) {
    const now = performance.now();
    const y = scrollY;
    const moving = y > previousY + 0.5;
    if (lastFrame === undefined) {
      firstFrameDelay = now - started;
    } else {
      const gap = stamp - lastFrame;
      gaps.push(gap);
      if (moving) movingGaps.push(gap);
    }
    if (moving) {
      firstMotion ??= now;
      largestMotionGap = Math.max(largestMotionGap, now - (lastMotion ?? started));
      lastMotion = now;
    }
    previousY = y;
    lastFrame = stamp;
    hidden ||= document.visibilityState !== 'visible';
    changedPage ||= !matches();
    if (!hidden && !changedPage && now >= nextLayout) {
      inspectExtension(y, now);
      nextLayout = now + 80;
    }
    if (!hidden && !changedPage && now - started < sampleMs) {
      requestAnimationFrame(sample);
    } else {
      done = true;
      observeResources.disconnect();
      largestMotionGap = Math.max(largestMotionGap, now - (lastMotion ?? started));
    }
  }

  addEventListener('wheel', event => {
    if (done || !event.isTrusted || event.deltaY <= 0) return;
    ++wheelCount;
    lastWheel = performance.now();
    if (started === undefined) {
      started = lastWheel;
      requestAnimationFrame(sample);
    }
  }, {capture: true, passive: true});
  document.addEventListener('visibilitychange', () => {
    if (started !== undefined && !done && document.visibilityState !== 'visible') hidden = true;
  });

  function frameSummary(samples) {
    const ordered = [...samples].sort((a, b) => a - b);
    return {
      count: ordered.length, p95_ms: ordered[Math.ceil(ordered.length * 0.95) - 1] ?? null,
      max_ms: ordered.at(-1) ?? null, over_50_ms: ordered.filter(gap => gap > 50).length,
    };
  }
  globalThis.astraFeedSnapshot = () => ({
    ...layout(), done, hidden, changed_page: changedPage, trusted_wheels: wheelCount,
    input_span_ms: started === undefined ? 0 : lastWheel - started,
    elapsed_ms: started === undefined ? 0 : performance.now() - started,
    motion_span_ms: firstMotion === undefined ? 0 : lastMotion - firstMotion,
    max_motion_gap_ms: largestMotionGap, first_frame_delay_ms: firstFrameDelay ?? null,
    all_frames: frameSummary(gaps), moving_frames: frameSummary(movingGaps),
    cursor_completions: cursorCompletions, cursor_http_failures: cursorFailures, pages,
  });
  return initial;
})
