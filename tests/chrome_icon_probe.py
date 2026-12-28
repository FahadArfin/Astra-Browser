"""Check painted Astra chrome symbols using real window pixels and MSAA bounds."""

from collections import Counter

from msaa_live import ROLE_MENU_BUTTON, ROLE_PUSH_BUTTON, client_for
from smoke import SmokeFailure
from visual import pixel


CONTROLS = (
    ("New tab", ROLE_PUSH_BUTTON, "plus", True),
    ("Astra menu", ROLE_MENU_BUTTON, "ellipsis", False),
    ("Close ", ROLE_PUSH_BUTTON, "cross", True),
)
STROKES = {
    "plus": (".#.", "###", ".#."),
    "cross": ("#.#", ".#.", "#.#"),
}


def shape_matches(shape, points, width, height, px):
    if shape == "ellipsis":
        # Three individual dots leave two gaps between occupied column runs.
        columns = sorted({x for x, _ in points})
        runs = 1 + sum(right > left + 1 for left, right in zip(columns, columns[1:]))
        return runs == 3 and width >= 2 * height and height <= px(6)

    pattern = STROKES[shape]
    zones = Counter((3 * x // width, 3 * y // height) for x, y in points)
    required = {(x, y) for y, row in enumerate(pattern) for x, mark in enumerate(row) if mark == "#"}
    if shape == "cross":
        # Check the diagonal strokes directly. At small sizes, a pixel on a
        # valid diagonal can land across a third-boundary in the coarse mask.
        span_x, span_y = width - 1, height - 1
        tolerance = max(span_x, span_y) * px(1)
        outside = sum(
            min(abs(x * span_y - y * span_x), abs(x * span_y + y * span_x - span_x * span_y))
            > tolerance
            for x, y in points
        )
    else:
        outside = sum(count for zone, count in zones.items() if zone not in required)
    # Thresholding may retain a small amount of antialiasing outside the stroke.
    return (
        required <= zones.keys()
        and outside <= max(1, len(points) // 5)
        and min(width, height) * 3 >= max(width, height) * 2
        and len(points) * 3 <= width * height * 2
    )


def measure_icon(image, area, shape, px):
    left, top, right, bottom = area
    if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
        raise SmokeFailure(f"{shape} crop is outside the Astra capture: {area}")

    colors = {(x, y): pixel(image, x, y) for y in range(top, bottom) for x in range(left, right)}
    background, _ = Counter(colors.values()).most_common(1)[0]
    # Use RGB distance to discount faint ClearType fringes without depending on ink polarity.
    contrasts = {
        point: sum(abs(channel - base) for channel, base in zip(color, background)) // 3
        for point, color in colors.items()
    }
    peak = max(contrasts.values())
    threshold = max(30, 9 * peak // 20)
    ink = {point for point, contrast in contrasts.items() if contrast >= threshold}
    result = {"status": "failed", "shape": shape, "crop": area, "background_rgb": background,
              "peak_contrast": peak, "core_threshold": threshold, "core_pixels": len(ink)}
    if not ink:
        return result

    x0, x1 = min(x for x, _ in ink), max(x for x, _ in ink) + 1
    y0, y1 = min(y for _, y in ink), max(y for _, y in ink) + 1
    width, height = x1 - x0, y1 - y0
    core = {(x - x0, y - y0) for x, y in ink}
    result.update(
        ink_bounds=[x0, y0, x1, y1],
        core_mask=["".join("#" if (x, y) in core else "." for x in range(width)) for y in range(height)],
    )
    if (
        peak >= 72 and px(5) <= width <= px(18) and height <= px(18)
        and left < x0 < x1 < right and top < y0 < y1 < bottom
        and abs(x0 + x1 - left - right) <= 2 * px(4)
        and abs(y0 + y1 - top - bottom) <= 2 * px(4)
        and shape_matches(shape, core, width, height, px)
    ):
        result["status"] = "passed"
    return result


def verify_chrome_icons(smoke, title, appearance, windows, report, *, include_tab_close=True):
    theme = appearance["requested_palette"]
    result = report.setdefault("chrome_icons", {})[theme] = {"status": "failed", "dpi": title.dpi}
    if windows["contrast"]:
        result.update(status="unverified", reason="Windows contrast palette overrides the requested theme")
        return

    frame_left, frame_top, _, _ = title.bounds(title.frame)
    address_top = (frame_top + appearance["client_origin_in_capture"][1]
                   + appearance["address_edit_in_client"]["top"])
    crops = {}
    with client_for(smoke, title.frame) as client:
        ids = client.children()
        for label, role, shape, in_tab_strip in CONTROLS:
            if shape == "cross" and not include_tab_close:
                continue
            candidates = [
                client.location(child) for child in ids
                if client.integer(13, "accRole", child) == role and client.name(child).startswith(label)
            ]
            matches = [rect for rect in candidates if (rect[1] + rect[3] <= address_top) == in_tab_strip]
            if len(matches) != 1:
                raise SmokeFailure(f"Expected one {label.strip()} control in its chrome row, found {len(matches)}")
            left, top, width, height = matches[0]
            radius = min(title.px(12), (width - 2) // 2, (height - 2) // 2)
            if radius < title.px(8):
                raise SmokeFailure(f"{label.strip()} has invalid painted control bounds")
            x = left - frame_left + width // 2
            y = top - frame_top + height // 2
            crops[label.strip()] = (shape, (x - radius, y - radius, x + radius + 1, y + radius + 1))

    flags = appearance["print_window_flags"]
    image = smoke.browser.capture(title.frame, flags, top_height=max(area[3] for _, area in crops.values()))
    icons = {label: measure_icon(image, area, shape, title.px) for label, (shape, area) in crops.items()}
    result.update(print_window_flags=flags, icons=icons)
    failures = [label for label, icon in icons.items() if icon["status"] != "passed"]
    if failures:
        raise SmokeFailure(f"{theme} chrome icon shape or contrast check failed for {', '.join(failures)}")
    result["status"] = "passed"
