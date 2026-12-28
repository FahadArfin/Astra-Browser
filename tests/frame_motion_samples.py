"""Classify sampled Win32 chrome colors without using a desktop or a browser."""

from collections import Counter


def solid_color(pixels):
    if not pixels:
        return None
    color, count = Counter(pixels).most_common(1)[0]
    return color if count * 2 > len(pixels) else None


def classify_transition(baselines, samples, endpoints, *, reduced):
    baseline, endpoint = baselines[0], endpoints[0]
    if (baseline is None or endpoint is None or baselines[1] != baseline
            or endpoints[1] != endpoint):
        return {"reason": "Paint colors were not stable before and after the event"}

    delta = tuple(end - start for start, end in zip(baseline, endpoint))
    span = sum(channel * channel for channel in delta)
    if span < 16:
        return {"reason": "No distinct settled color after the event"}
    if not samples:
        return {"reason": "No capture completed during the transition"}
    if reduced:
        if (len(samples) >= 3 and samples[0][0] <= 35 and samples[-1][0] >= 75
                and all(rgb == endpoint for _, rgb in samples)):
            return {"endpoint_ms": samples[0][0]}
        return {"reason": "Samples did not show the endpoint within 35 ms and hold it through 75 ms"}

    high_water = 0
    intermediate = []
    for elapsed_ms, rgb in samples:
        if rgb is None:
            return {"reason": "The painted sample had no stable background color"}
        offset = tuple(channel - start for channel, start in zip(rgb, baseline))
        progress = sum(channel * step for channel, step in zip(offset, delta)) / span
        if (any(abs(channel - progress * step) > 2 for channel, step in zip(offset, delta))
                or (rgb not in (baseline, endpoint) and not 0 < progress < 1)):
            return {"reason": "A sampled color was outside the baseline-to-endpoint fade"}
        if progress < high_water - 0.08:
            return {"reason": "The sampled fade reversed before reaching its endpoint"}
        high_water = max(high_water, progress)
        if 0.12 < progress < 0.88 and (not intermediate or progress > intermediate[-1][1] + 0.05):
            intermediate.append((elapsed_ms, progress))

    if len(intermediate) < 2:
        return {"reason": "Fewer than two distinct intermediate fade colors were sampled"}
    return {"intermediate_ms": intermediate[0][0], "intermediate_samples": intermediate}
