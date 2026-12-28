use std::cell::Cell;
use std::rc::Rc;

use webview2_com::{
    take_pwstr, ExecuteScriptCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{HSTRING, PWSTR};

const ZOOM_SCRIPT: &str = r#"([source, action]) => {
    if (location.href !== source) return -2;

    const key = Symbol.for('astra.browser.imageZoom.v1');
    const levels = [50, 67, 80, 100, 125, 150, 200, 250, 300, 400];
    const originalLevel = levels.indexOf(100);
    let state = document[key];
    const previous = state?.image.deref();

    function ownsZoom(image, saved) {
        return image.style.getPropertyValue('zoom') === saved.appliedValue &&
            image.style.getPropertyPriority('zoom') === 'important';
    }

    function restore(image, saved) {
        if (!image || !ownsZoom(image, saved)) return;
        if (saved.exactStyle && image.getAttribute('style') === saved.appliedStyle) {
            if (saved.originalStyle === null) image.removeAttribute('style');
            else image.setAttribute('style', saved.originalStyle);
        } else if (saved.originalValue !== '') {
            image.style.setProperty('zoom', saved.originalValue, saved.originalPriority);
        } else {
            image.style.removeProperty('zoom');
        }
    }

    if (action === 0) {
        restore(previous, state);
        delete document[key];
        return previous ? 100 : 0;
    }

    const viewport = document.documentElement;
    const width = viewport.clientWidth || innerWidth;
    const height = viewport.clientHeight || innerHeight;
    const imageDocument = document.contentType.startsWith('image/');
    const visibility = { opacityProperty: true, visibilityProperty: true, contentVisibilityAuto: true };

    function visibleArea(image) {
        if (!image?.isConnected || !image.naturalWidth || !image.checkVisibility(visibility)) return 0;
        const rect = image.getBoundingClientRect();
        const visibleWidth = Math.min(width, rect.right) - Math.max(0, rect.left);
        const visibleHeight = Math.min(height, rect.bottom) - Math.max(0, rect.top);
        return Math.max(0, visibleWidth) * Math.max(0, visibleHeight);
    }

    // Continue zooming the selected image while it is visible, even if its size changes.
    let image = visibleArea(previous) > 0 ? previous : null;
    if (!image) {
        let largest = 0;
        for (const candidate of document.images) {
            const area = visibleArea(candidate);
            if (area > largest) {
                image = candidate;
                largest = area;
            }
        }
    }
    if (!image) return -1;

    const bounds = image.getBoundingClientRect();
    const focus = imageDocument ? {
        x: Math.max(0, Math.min(1, (width / 2 - bounds.left) / bounds.width)),
        y: Math.max(0, Math.min(1, (height / 2 - bounds.top) / bounds.height)),
    } : null;

    function keepFocus() {
        if (!focus) return;
        const rect = image.getBoundingClientRect();
        window.scrollBy({
            left: rect.left + rect.width * focus.x - (viewport.clientWidth || innerWidth) / 2,
            top: rect.top + rect.height * focus.y - (viewport.clientHeight || innerHeight) / 2,
            behavior: 'instant',
        });
    }

    if (image !== previous || !ownsZoom(image, state)) {
        restore(previous, state);
        const zoom = getComputedStyle(image).zoom;
        const amount = Number.parseFloat(zoom);
        const nativePercent = imageDocument ? 100 * image.naturalWidth / bounds.width : 0;
        const steps = [...levels];
        // A fitted image can still be far below its intrinsic size at 400%.
        if (Number.isFinite(nativePercent) && nativePercent > steps.at(-1)) {
            for (let step = 500; step < nativePercent * 0.95; step = Math.ceil(step * 1.25)) {
                steps.push(step);
            }
            steps.push(nativePercent);
        }
        state = {
            image: new WeakRef(image),
            originalStyle: image.getAttribute('style'),
            originalValue: image.style.getPropertyValue('zoom'),
            originalPriority: image.style.getPropertyPriority('zoom'),
            base: amount > 0 && Number.isFinite(amount) ? amount / (zoom.endsWith('%') ? 100 : 1) : 1,
            level: originalLevel,
            steps,
            nativePercent,
            exactStyle: true,
        };
    } else if (image.getAttribute('style') !== state.appliedStyle) {
        state.exactStyle = false;
    }

    state.level = Math.max(0, Math.min(state.steps.length - 1, state.level + action));
    if (state.level === originalLevel) {
        restore(image, state);
        delete document[key];
        keepFocus();
        return 100;
    }

    const percent = state.steps[state.level];
    // Keep Chromium's original image and animation timeline alive at every zoom level.
    image.style.setProperty('zoom', String(state.base * percent / 100), 'important');
    state.appliedValue = image.style.getPropertyValue('zoom');
    state.appliedStyle = image.getAttribute('style');
    document[key] = state;
    keepFocus();
    return percent === state.nativePercent ? -3 : percent;
}"#;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ZoomAction {
    In,
    Out,
    Reset,
}

impl ZoomAction {
    fn step(self) -> i32 {
        match self {
            Self::In => 1,
            Self::Out => -1,
            Self::Reset => 0,
        }
    }
}

fn current_source(core: &ICoreWebView2) -> windows::core::Result<String> {
    let mut source = PWSTR::null();
    unsafe { core.Source(&mut source)? };
    Ok(take_pwstr(source))
}

const FAILED: &str = "Image zoom is unavailable on this page.";
const PAGE_CHANGED: &str = "The page changed before image zoom completed.";

fn zoom_message(result: Option<i64>) -> String {
    match result {
        Some(-3) => "Image zoom is at the image’s original resolution.".to_owned(),
        Some(-2) => PAGE_CHANGED.to_owned(),
        Some(-1) => "There is no visible image to zoom on this page.".to_owned(),
        Some(0) => "Image zoom is already at its original size.".to_owned(),
        Some(100) => "Image zoom reset.".to_owned(),
        Some(percent @ (50 | 67 | 80 | 125..)) => format!("Image zoom {percent}%."),
        _ => FAILED.to_owned(),
    }
}

/// Adjusts one loaded, visible image in the current top-level document on user request.
pub fn zoom(core: &ICoreWebView2, action: ZoomAction, cb: impl FnOnce(String) + 'static) {
    let Ok(source) = current_source(core) else {
        cb(FAILED.to_owned());
        return;
    };
    let args = serde_json::json!([&source, action.step()]);
    let script = HSTRING::from(format!("({ZOOM_SCRIPT})({args})"));
    let pending = Rc::new(Cell::new(Some(cb)));
    let on_completion = Rc::clone(&pending);
    let view = core.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
        if let Some(cb) = on_completion.take() {
            let message = if current_source(&view).ok().as_deref() != Some(source.as_str()) {
                PAGE_CHANGED.to_owned()
            } else {
                zoom_message(status.ok().and_then(|()| serde_json::from_str(&json).ok()))
            };
            cb(message);
        }
        Ok(())
    }));
    let started = unsafe { core.ExecuteScript(&script, &handler) };
    if started.is_ok() {
        return;
    }
    if let Some(cb) = pending.take() {
        cb(FAILED.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_extended_image_zoom_and_original_resolution() {
        assert_eq!(zoom_message(Some(625)), "Image zoom 625%.");
        assert_eq!(
            zoom_message(Some(-3)),
            "Image zoom is at the image’s original resolution."
        );
        assert_eq!(zoom_message(Some(100)), "Image zoom reset.");
        assert_eq!(zoom_message(None), FAILED);
    }
}
