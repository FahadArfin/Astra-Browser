//! Remember activity that a later snapshot of the DOM could miss.

use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{w, PCWSTR};

// This is an advisory veto in the page's world, never a privileged bridge.
// Observe the parser's insertions directly. Any removal also vetoes, including
// whole subtrees detached before delivery, so we need no descendant scans.
const DOCUMENT_START: PCWSTR = w!(r#"
(() => {
    if (window !== window.top || document.readyState !== 'loading') return;
    // The script-free, app-owned shell only contains an isolated player.
    // Leave both safety markers absent so it can never pass as idle.
    if (document.URL?.startsWith('https://io.github.fahadarfin.astrabrowser/')) return;
    let clear = false;
    Object.defineProperty(window, '__rustBrowserSleepClear', { get: () => clear });

    const veto = () => {
        clear = false;
        observer.disconnect();
    };
    // A larger document cannot pass the sleep probe's element limit.
    let elements = 0;
    const observer = new MutationObserver(records => {
        for (const record of records) {
            if (record.type === 'attributes' || record.removedNodes.length) return veto();
            for (const node of record.addedNodes) {
                if (node.nodeType === 1 && (node.localName === 'script' || ++elements > 4096)) return veto();
            }
        }
    });
    observer.observe(document, { childList: true, subtree: true, attributes: true });
    // A script insertion ends the expensive mutation watch. Keep the cheap
    // edit veto independent so removing an editor cannot hide a draft on an
    // SPA. A submitted form can still have work in flight. Remember one bit
    // until the next document, never a node, value or submission payload.
    let unedited = false;
    Object.defineProperty(window, '__rustBrowserUnedited', { get: () => unedited });
    const edits = new AbortController();
    const edited = event => {
        if (!event.isTrusted) return;
        unedited = false;
        veto();
        edits.abort();
    };
    // formdata also covers a direct HTMLFormElement.submit() call, which
    // bypasses the submit event. Serialization alone is an activity veto.
    // Custom editors can handle cut, paste and drop without a form event.
    // Track the action without accessing clipboard or drag contents.
    for (const type of ['beforeinput', 'input', 'change', 'compositionstart',
                        'submit', 'formdata', 'cut', 'paste', 'drop']) {
        window.addEventListener(type, edited, { capture: true, passive: true, signal: edits.signal });
    }
    unedited = true;
    clear = true;
})()
"#);

/// Register once before navigation. A failed or late registration leaves the
/// marker absent on that document, so the sleep probe vetoes reclamation.
pub(super) fn install(core: &ICoreWebView2) {
    let done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
    let _ = unsafe { core.AddScriptToExecuteOnDocumentCreated(DOCUMENT_START, &done) };
}

#[cfg(test)]
pub(super) fn document_start_script() -> String {
    // SAFETY: w! provides a static, NUL-terminated UTF-16 string.
    unsafe { DOCUMENT_START.to_string() }.unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires Node.js for JavaScript fixtures"]
    fn trusted_edit_veto_survives_script_insertion() {
        let fixture = r#"
            const assert = require('node:assert/strict');
            const document = { readyState: 'loading' };
            let notify;
            class MutationObserver {
                constructor(callback) { notify = callback; }
                observe() {}
                disconnect() { notify = null; }
            }
            const install = window => $GUARD;
            for (const type of ['input', 'beforeinput', 'change', 'compositionstart',
                                'submit', 'formdata', 'cut', 'paste', 'drop']) {
                const listeners = new Map();
                const win = {
                    addEventListener(name, callback, { signal }) {
                        listeners.set(name, callback);
                        signal.addEventListener('abort', () => listeners.delete(name));
                    }
                };
                win.top = win;
                install(win);
                assert.equal(win.__rustBrowserSleepClear, true);
                notify([{ removedNodes: [], addedNodes: [{ nodeType: 1, localName: 'script' }] }]);
                assert.equal(notify, null);
                assert.equal(win.__rustBrowserSleepClear, false);
                listeners.get(type)({ isTrusted: false });
                assert.equal(win.__rustBrowserUnedited, true);
                listeners.get(type)({
                    isTrusted: true,
                    type,
                    get dataTransfer() { assert.fail('must not inspect dropped data'); },
                    get clipboardData() { assert.fail('must not inspect clipboard data'); }
                });
                assert.equal(win.__rustBrowserUnedited, false);
                assert.equal(listeners.size, 0);
            }
        "#;
        let status = std::process::Command::new("node")
            .arg("-e")
            .arg(fixture.replace("$GUARD", &document_start_script()))
            .status()
            .unwrap();
        assert!(status.success());
    }
}
