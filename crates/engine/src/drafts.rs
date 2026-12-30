//! Observe actual form edits without installing a beforeunload handler.

use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{w, PCWSTR};

// All field state stays in this document. The close probe reads one boolean.
const DOCUMENT_START: PCWSTR = w!(r#"
(() => {
    const baselines = new WeakMap();
    const edited = new Map();
    const radioGroups = new WeakMap();
    const buttonTypes = new Set(['button', 'submit', 'image', 'reset', 'hidden', 'password', 'search']);
    const fieldFor = event => {
        let field = event.composedPath()[0];
        if (field instanceof HTMLInputElement) {
            if (buttonTypes.has(field.type) ||
                /(?:^|\s)(?:cc-\S+|one-time-code|current-password|new-password)(?:\s|$)/i.test(field.autocomplete)) return null;
            return field;
        }
        if (field instanceof HTMLTextAreaElement || field instanceof HTMLSelectElement) {
            return field;
        }
        if (field?.isContentEditable) {
            while (field.parentElement?.isContentEditable) field = field.parentElement;
            return field;
        }
        return null;
    };
    const groupFor = field => {
        if (field.type !== 'radio' || !field.name) return field;
        const root = field.form ?? field.getRootNode();
        let groups = radioGroups.get(root);
        if (!groups) {
            groups = new Map();
            radioGroups.set(root, groups);
        }
        if (!groups.has(field.name)) groups.set(field.name, {});
        return groups.get(field.name);
    };
    const snapshot = field => {
        if (field instanceof HTMLSelectElement) {
            return field.multiple
                ? Array.from(field.options, (option, index) => option.selected ? index : '').join(',')
                : field.selectedIndex;
        }
        if (field instanceof HTMLInputElement) {
            if (field.type === 'radio' && field.name) {
                // Switching back to the original selection reverts the whole group.
                const radios = field.form?.elements ?? field.getRootNode().querySelectorAll('input');
                return Array.prototype.find.call(radios, item =>
                    item.type === 'radio' && item.name === field.name &&
                    item.form === field.form && item.checked);
            }
            if (field.type === 'checkbox' || field.type === 'radio') return field.checked;
            if (field.type === 'file') return field.files.length;
            if (field.validity.badInput) return null;
            return field.value;
        }
        return field instanceof HTMLTextAreaElement ? field.value : field.textContent;
    };

    const beforeEdit = event => {
        if (!event.isTrusted) return;
        const field = fieldFor(event);
        if (!field) return;
        const key = groupFor(field);
        if (!edited.has(key)) baselines.set(key, snapshot(field));
    };
    const afterEdit = event => {
        if (!event.isTrusted) return;
        const field = fieldFor(event);
        if (!field) return;
        const key = groupFor(field);
        if (!baselines.has(key)) return;
        const initial = baselines.get(key);
        if (snapshot(field) === initial) {
            edited.delete(key);
        } else {
            // Avoid scanning the whole form on every keystroke.
            if (!edited.has(key)) {
                for (const [previous, draft] of edited) {
                    if (!draft.field.isConnected) edited.delete(previous);
                }
            }
            edited.set(key, {field, initial});
        }
    };
    // beforeinput captures typing and paste before the value changes.
    // Native pickers and toggles need a baseline before their input event.
    for (const type of ['beforeinput', 'focusin', 'pointerdown', 'keydown']) {
        window.addEventListener(type, beforeEdit, {capture: true, passive: true});
    }
    for (const type of ['input', 'change']) {
        window.addEventListener(type, afterEdit, {capture: true, passive: true});
    }
    Object.defineProperty(document, Symbol.for('astra.unsavedDraft'), {
        get() {
            for (const [key, {field, initial}] of edited) {
                if (field.isConnected && snapshot(field) !== initial) return true;
                edited.delete(key);
            }
            return false;
        }
    });
})()
"#);

pub(super) fn install(core: &ICoreWebView2) {
    let done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
    let _ = unsafe { core.AddScriptToExecuteOnDocumentCreated(DOCUMENT_START, &done) };
}
