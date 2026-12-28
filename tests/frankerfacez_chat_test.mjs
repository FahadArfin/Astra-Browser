import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = readFileSync(new URL('../crates/app/src/extension_ui/frankerfacez_chat.js', import.meta.url), 'utf8');
const extensionId = 'abcdefghijklmnopabcdefghijklmnop';
const bootstrap = `chrome-extension://${extensionId}/web/avalon.js`;
const origin = 'https://www.twitch.tv';
const pathname = '/popout/example/chat';

function scan(scriptUrl, sourceId = extensionId, location = {origin, pathname}) {
    class HTMLScriptElement {
        src = scriptUrl;
    }
    const image = {
        complete: true,
        naturalWidth: 32,
        dataset: {id: '42'},
        alt: 'ExampleEmote',
        currentSrc: 'https://cdn.frankerfacez.com/emote/42/1',
    };
    const document = {
        body: {dataset: {ffzSource: 'extension', ffzExtension: sourceId}},
        getElementById: () => new HTMLScriptElement(),
        querySelector: () => ({querySelectorAll: () => [image]}),
    };
    const window = {};
    window.top = window;
    const collect = runInNewContext(source, {document, HTMLScriptElement, location, window});
    const result = collect(origin, pathname, extensionId);
    return result === null ? null : Array.from(result);
}

test('accepts the pinned publisher bootstrap with and without its numeric cache-buster', () => {
    assert.deepEqual(scan(bootstrap), ['ExampleEmote']);
    assert.deepEqual(scan(`${bootstrap}?_=1798455770192`), ['ExampleEmote']);
});

test('rejects different extension origins and alternate script paths or parameters', () => {
    for (const candidate of [
        `https://${extensionId}/web/avalon.js?_=1798455770192`,
        `chrome-extension://${'a'.repeat(32)}/web/avalon.js?_=1798455770192`,
        `chrome-extension://example@${extensionId}/web/avalon.js?_=1798455770192`,
        `chrome-extension://${extensionId}:443/web/avalon.js?_=1798455770192`,
        `chrome-extension://${extensionId}/web/clips.js?_=1798455770192`,
        `${bootstrap}/?_=1798455770192`,
        `${bootstrap}?x=1798455770192`,
        `${bootstrap}?_=`,
        `${bootstrap}?_=cache`,
        `${bootstrap}?_=12345678901234567`,
        `${bootstrap}?_=1798455770192&x=1`,
        `${bootstrap}?_=1798455770192#script`,
    ]) {
        assert.equal(scan(candidate), null, candidate);
    }
});

test('requires the selected extension and the captured top-level Twitch route', () => {
    const candidate = `${bootstrap}?_=1798455770192`;
    assert.equal(scan(candidate, 'a'.repeat(32)), null);
    assert.equal(scan(candidate, extensionId, {origin, pathname: '/popout/other/chat'}), null);
    assert.equal(scan(candidate, extensionId, {origin: 'https://twitch.tv.example', pathname}), null);
});
