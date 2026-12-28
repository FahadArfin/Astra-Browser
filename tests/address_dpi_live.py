"""Measure native address text across a real Windows monitor move."""

from contextlib import contextmanager
import ctypes

from appearance_live import WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE
from smoke import SmokeFailure, WM_SETTEXT
from wizard import assert_equal


EM_POSFROMCHAR = 0x00D6
LAST_CHARACTER = 7
GLYPHS = "W" * (LAST_CHARACTER + 1)


def glyph_span(browser, edit):
    positions = [browser.scalar(edit, EM_POSFROMCHAR, index) for index in (0, LAST_CHARACTER)]
    if -1 in positions:
        raise SmokeFailure("The native address edit did not return the test glyph positions")
    left, right = [ctypes.c_int16(position & 0xFFFF).value for position in positions]
    if right <= left:
        raise SmokeFailure(f"The native address text has an invalid pixel span {(left, right)}")
    return right - left


@contextmanager
def measure_address_dpi(probe):
    """Measure the same text before and inside Astra's sizing state."""
    browser = probe.browser
    edit = probe.edit
    initial_dpi = probe.title.dpi
    original = browser.edit_text(edit)

    def set_text(text):
        if not browser.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(text)):
            raise SmokeFailure("The native address edit rejected the DPI fixture text")

    set_text(GLYPHS)
    try:
        initial_span = glyph_span(browser, edit)

        def read_destination():
            assert_equal(browser.edit_text(edit), GLYPHS, "Address text through monitor move")
            dpi = probe.title.dpi
            span = glyph_span(browser, edit)
            initial_height = (14 * initial_dpi + 48) // 96
            height = (14 * dpi + 48) // 96
            expected = initial_span * height / initial_height
            # GDI rounds individual glyph advances at each font size.
            if abs(span - expected) > LAST_CHARACTER + 1:
                raise SmokeFailure(
                    f"Address text at {dpi} DPI spans {span}px, expected about {expected:.1f}px"
                )
            if abs(height - initial_height) >= 2 and (span - initial_span) * (height - initial_height) <= 0:
                raise SmokeFailure(
                    f"Address glyph width did not follow the DPI change {initial_dpi} to {dpi}"
                )
            return {
                "initial_dpi": initial_dpi,
                "initial_span_px": initial_span,
                "dpi": dpi,
                "span_px": span,
            }

        probe.command(WM_ENTERSIZEMOVE)
        try:
            yield read_destination
        finally:
            probe.command(WM_EXITSIZEMOVE)
    finally:
        set_text(original)
