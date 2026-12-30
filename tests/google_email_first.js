const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const source = fs.readFileSync(require.resolve("../crates/engine/src/google_email_first.js"), "utf8");

function form(origin, top = true, autocomplete = "username webauthn") {
    const events = {};
    class Input {
        constructor() { this.autocomplete = autocomplete; }
        get value() { throw new Error("Never read account data"); }
    }
    const field = new Input();
    const window = {addEventListener(name, fn) { events[name] = fn; }};
    window.top = top ? window : {};
    const document = {
        readyState: "loading",
        addEventListener: window.addEventListener,
        getElementById(id) { assert.equal(id, "identifierId"); return field; },
    };
    vm.runInNewContext(source, {document, window, location: {origin}, HTMLInputElement: Input});
    events.DOMContentLoaded?.();
    return {field, events};
}

test("Google email first retains username autofill after field replacement", () => {
    const {field, events} = form("https://accounts.google.com");
    assert.equal(field.autocomplete, "username");
    field.autocomplete = "username webauthn";
    events.focusin();
    assert.equal(field.autocomplete, "username");
});

test("leave other origins, embedded forms and different field hints untouched", () => {
    for (const origin of ["https://accounts.google.com.example.org", "http://accounts.google.com",
                          "https://accounts.google.com:9443", "https://www.google.com"]) {
        assert.equal(form(origin).field.autocomplete, "username webauthn");
    }
    assert.equal(form("https://accounts.google.com", false).field.autocomplete, "username webauthn");
    for (const hint of ["off", "username", "current-password webauthn"]) {
        assert.equal(form("https://accounts.google.com", true, hint).field.autocomplete, hint);
    }
});
