// Keep the explicit passkey flow intact. Only remove the conditional UI hint
// from Google's identifier field. Never read the input or handle credentials.
(() => {
    if (window !== window.top || location.origin !== 'https://accounts.google.com') return;
    function emailFirst() {
        const field = document.getElementById('identifierId');
        if (!(field instanceof HTMLInputElement)) return;
        const tokens = field.autocomplete.split(/\s+/);
        if (tokens.length === 2 && tokens[0] === 'username' && tokens[1] === 'webauthn') {
            field.autocomplete = 'username';
        }
    }
    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', emailFirst, {once: true});
    } else {
        emailFirst();
    }
    // Google can replace the field during account selection.
    document.addEventListener('focusin', emailFirst, true);
    window.addEventListener('pageshow', emailFirst);
})();
