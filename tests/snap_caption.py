"""Check Snap-related Win32 styles and maximize boundaries on the owned frame."""

import ctypes
from ctypes import wintypes as w

from frame_motion_samples import solid_color
from smoke import PW_RENDERFULLCONTENT, SmokeFailure, bind
from titlebar import HTCLOSE, HTMAXBUTTON, HTMINBUTTON, packed_point
from visual import pixel


GWL_STYLE = -16
WM_NCMOUSEMOVE = 0x00A0
WM_NCMOUSELEAVE = 0x02A2
REQUIRED_STYLES = {
    "WS_CAPTION": 0x00C00000,
    "WS_SYSMENU": 0x00080000,
    "WS_THICKFRAME": 0x00040000,
    "WS_MAXIMIZEBOX": 0x00010000,
}


def boundary_cases(px):
    return (
        (px(425) - 1, px(36)),
        (px(425), px(40)),
        (px(600) - 1, px(40)),
        (px(600), px(46)),
    )


def expected_hits(client_width, button_width):
    first = client_width - 2 * button_width
    after_last = client_width - button_width
    return {
        first - 1: HTMINBUTTON,
        first: HTMAXBUTTON,
        first + button_width // 2: HTMAXBUTTON,
        after_last - 1: HTMAXBUTTON,
        after_last: HTCLOSE,
    }


def check_snap_caption_boundaries(probe, result):
    title, frame = probe.title, probe.frame
    get_style = bind(probe.isolated.user, "GetWindowLongW", w.LONG, w.HWND, ctypes.c_int)
    left, top, right, bottom = original = title.bounds(frame)
    if not title.restored(original):
        raise SmokeFailure("Snap boundaries require a restored Astra frame")
    nonclient_width = right - left - title.client_width()
    y = title.px(20)

    def snap_styles():
        probe.browser.require_owned(frame)
        style = get_style(frame, GWL_STYLE)
        missing = [name for name, mask in REQUIRED_STYLES.items() if style & mask != mask]
        if missing:
            raise SmokeFailure(f"Owned frame missing Snap-related styles: {', '.join(missing)}")
        return list(REQUIRED_STYLES)

    record = result["caption_boundaries"] = {"status": "checking", "dpi": title.dpi, "cases": []}
    try:
        for width, button in boundary_cases(title.px):
            expected = expected_hits(width, button)
            probe.position(left, top, width + nonclient_width, bottom - top)

            def observe():
                if title.client_width() != width:
                    return None
                actual = {x: title.hit(title.screen_point(x, y)) for x in expected}
                return actual if actual == expected else None

            hits = probe.smoke.wait(f"native Snap caption bounds at {width} client pixels", observe)
            record["cases"].append({"client_width_px": width, "button_width_px": button,
                                    "client_y_px": y, "hits": hits, "styles": snap_styles()})
    finally:
        probe.position(left, top, right - left, bottom - top)
    title.wait_restored(original)
    probe.smoke.wait("Snap caption restored after resize", lambda: title.hit(title.buttons()["maximize"]) == HTMAXBUTTON)
    record.update(status="verified", restored_styles=snap_styles())
    check_snap_hover_rearm(probe, result)


def check_snap_hover_rearm(probe, result):
    """Require a fresh maximize hover after the owned frame changes position."""
    title, frame = probe.title, probe.frame
    left, top, right, bottom = original = title.bounds(frame)
    before = title.buttons()["maximize"]
    offset = title.px(8)
    moved = left + offset, top, right + offset, bottom
    record = result["caption_hover_rearm"] = {"status": "checking", "move_px": offset}

    def sample(flags):
        window_left, window_top, _, _ = title.bounds(frame)
        x, y = title.buttons()["maximize"]
        x -= window_left + title.px(12)  # Clear of the maximize glyph and both button edges.
        y -= window_top
        image = probe.browser.capture(frame, flags, top_height=y + 1)
        if y < 0 or y >= image.height or x < 1 or x + 1 >= image.width:
            raise SmokeFailure("Maximize paint sample fell outside the owned frame capture")
        return solid_color([pixel(image, column, y) for column in range(x - 1, x + 2)])

    try:
        probe.command(WM_NCMOUSELEAVE)
        flags = (PW_RENDERFULLCONTENT, 0)
        baselines = {flag: sample(flag) for flag in flags}
        title.expect_hit("maximize before hover", before, HTMAXBUTTON)
        probe.command(WM_NCMOUSEMOVE, HTMAXBUTTON, packed_point(*before))

        def active_color():
            for flag in flags:
                active = sample(flag)
                if active is not None and baselines[flag] is not None and active != baselines[flag]:
                    return flag, active
            return None

        # On a non-input desktop TrackMouseEvent may deliver NCLEAVE before
        # PrintWindow runs. Without a positive hover control, clearing that
        # state cannot be tested. Keep the observation inconclusive and let
        # the caller finish collecting the independent frame measurements.
        try:
            flag, hovered = probe.smoke.wait("distinct maximize hover paint", active_color)
        except SmokeFailure as error:
            if not str(error).startswith("Timed out waiting for distinct maximize hover paint."):
                raise
            record.update(status="unverified", reason="No distinct maximize hover was captured",
                          baseline=baselines)
            return
        baseline = baselines[flag]
        record.update(capture_flags=flag, normal=baseline, hovered=hovered)
        probe.position(moved[0], moved[1], right - left, bottom - top)
        probe.smoke.wait("moved frame bounds", lambda: title.bounds(frame) == moved)
        if title.get_dpi(frame) != title.dpi:
            raise SmokeFailure("The small hover-rearm move changed monitor DPI")
        title.expect_hit("old pointer position still intersects moved maximize", before, HTMAXBUTTON)
        probe.smoke.wait("maximize hover cleared by the frame move", lambda: sample(flag) == baseline)
        record["after_move"] = baseline

        after = title.buttons()["maximize"]
        title.expect_hit("maximize after move", after, HTMAXBUTTON)
        probe.command(WM_NCMOUSEMOVE, HTMAXBUTTON, packed_point(*after))
        probe.smoke.wait("maximize hover rearmed on the moved frame", lambda: sample(flag) == hovered)
        record["after_rearm"] = hovered
    finally:
        try:
            probe.command(WM_NCMOUSELEAVE)
        finally:
            if title.bounds(frame) != original:
                probe.position(left, top, right - left, bottom - top)
    title.wait_restored(original)
    record["status"] = "verified"
