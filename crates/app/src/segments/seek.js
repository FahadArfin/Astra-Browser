((id, page, current, timings, undo, automatic = false, toStart = false, expectedDocument) => {
    const allowed = ['https://youtube.com', 'https://www.youtube.com'];
    const lightweight = page === 'lightweight';
    // The native frame dispatcher verifies the exact embed URL and its Astra
    // parent. Reject a top-level execution if the frame route is unavailable.
    if ((window !== window.top) !== lightweight || !allowed.includes(location.origin)) {
        return { result: 'page_changed' };
    }
    if (page === 'watch') {
        const ids = new URLSearchParams(location.search).getAll('v');
        if (location.pathname !== '/watch' || ids.length !== 1 || ids[0] !== id) {
            return { result: 'page_changed' };
        }
    } else if (location.pathname !== `/${lightweight ? 'embed' : page}/${id}`) {
        return { result: 'page_changed' };
    }
    // Keep the document stamp in native panel state. A null stamp requests
    // a read-only probe before the first seek. Existing standalone callers
    // can omit the final argument.
    if (expectedDocument !== undefined) {
        const timeOrigin = window.performance.timeOrigin.toString();
        if (expectedDocument === null) return timeOrigin;
        if (timeOrigin !== expectedDocument) return { result: 'page_changed' };
    }
    const shorts = page === 'shorts';
    const activeShorts = shorts ? document.querySelectorAll('ytd-reel-video-renderer[is-active]') : null;
    if (shorts && activeShorts.length !== 1) return { result: 'unavailable' };
    const player = shorts ? activeShorts[0].querySelector('#movie_player, #shorts-player.html5-video-player') :
        document.querySelector('#movie_player');
    const container = shorts ? activeShorts[0] : player?.closest('ytd-watch-flexy');
    const video = player?.querySelector('video.html5-main-video');
    if (!(video instanceof HTMLVideoElement) || video.readyState < 1 || video.error ||
        video.mediaKeys || !Number.isFinite(video.duration) || video.duration <= 0 ||
        player.matches('.ad-showing, .ad-interrupting, .ytp-live') ||
        container?.hasAttribute('is-live')) return { result: 'unavailable' };
    const playerId = player.getVideoData?.()?.video_id;
    const containerId = container?.getAttribute('video-id');
    if ((playerId && playerId !== id) || (containerId && containerId !== id)) {
        // The route can update before YouTube replaces the previous player.
        return { result: 'unavailable' };
    }
    if (!playerId) return { result: 'unavailable' };
    if (automatic && (video.paused || video.seeking || video.ended)) {
        return { result: 'unavailable' };
    }
    const ranges = video.seekable;
    const seekableEnd = time => {
        for (let range = 0; range < ranges.length; ++range) {
            const end = ranges.end(range);
            if (ranges.start(range) <= time && time <= end) return end;
        }
        return null;
    };
    const canSeek = time => seekableEnd(time) !== null;
    if (undo) {
        if (undo.position > video.duration || Math.abs(undo.duration - video.duration) > 2.5) {
            return { result: 'timing_mismatch' };
        }
        if (!canSeek(undo.position)) return { result: 'unavailable' };
        video.currentTime = undo.position;
        return { result: 'restored' };
    }
    const now = video.currentTime;
    const automaticLimit = automatic ? seekableEnd(now) : null;
    let active = false;
    let matchingDuration = false;
    let destination = -1;
    let row = -1;
    for (let i = 0; i < timings.length; ++i) {
        if (timings[i] === null) continue;
        const [start, end, submittedDuration] = timings[i];
        // Native results are sorted by start time. Once an automatic jump
        // covers the current position, it can extend through touching rows.
        const coversNow = start <= now && now < end;
        const continuesJump = automatic && now <= start && start <= destination;
        if (current && !coversNow && !continuesJump) continue;
        active = true;
        if (end > video.duration || (submittedDuration !== null && submittedDuration > 0 &&
            Math.abs(submittedDuration - video.duration) > 2.5)) continue;
        matchingDuration = true;
        const position = toStart ? start : end;
        const seekable = automatic ? automaticLimit !== null && position <= automaticLimit : canSeek(position);
        if (position > destination && seekable) {
            destination = position;
            row = i;
        }
    }
    if (!active) return { result: 'outside_segment' };
    if (!matchingDuration) return { result: 'timing_mismatch' };
    if (row < 0) return { result: 'unavailable' };
    if (now === destination) return { result: 'already_there' };
    const previous = now >= 0 && canSeek(now) && now <= video.duration
        ? { position: now, duration: video.duration } : null;
    if (automatic && !previous) return { result: 'unavailable' };
    video.currentTime = destination;
    return { result: 'jumped', row: current ? row : null, undo: previous };
})
