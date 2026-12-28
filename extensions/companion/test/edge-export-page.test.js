import assert from 'node:assert/strict';
import test from 'node:test';

function element(initial = {}) {
  const handlers = new Map();
  return {
    children: [],
    dataset: {},
    ...initial,
    addEventListener(event, handler) {
      handlers.set(event, handler);
    },
    fire(event) {
      assert.ok(handlers.has(event), `Expected a registered ${event} handler`);
      return handlers.get(event)();
    },
    append(...children) {
      this.children.push(...children);
    },
    replaceChildren() {
      this.children.length = 0;
    },
  };
}

test('the Edge companion page downloads selected windows after explicit permission', async (t) => {
  const sourceUrl = 'https://example.test/edge-fixture';
  const excludedUrl = 'https://example.test/unselected';
  const bookmarkUrl = 'https://example.test/favorite';
  const popupUrl = 'chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/export.html';
  const objectUrl = 'blob:chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/synthetic';
  const controls = new Map([
    'workspace', 'profile-name', 'window-scope', 'window-choices', 'window-list', 'window-message',
    'options', 'search-engine', 'home-page', 'download', 'status', 'introduction',
  ].map((id) => [id, element({ value: '', disabled: false })]));
  const get = (id) => {
    assert.ok(controls.has(id), `Unknown fixture control ${id}`);
    return controls.get(id);
  };
  const checkbox = { name: 'bookmarks', checked: true };
  get('options').querySelectorAll = (selector) => {
    assert.equal(selector, 'input[type="checkbox"]');
    return [checkbox];
  };
  get('window-list').querySelectorAll = (selector) => {
    assert.equal(selector, 'input:checked');
    return get('window-list').children.map(({ children }) => children[0]).filter(({ checked }) => checked);
  };
  get('search-engine').add = (option) => get('search-engine').append(option);
  const body = element();
  const downloads = [];
  const document = {
    body,
    getElementById: get,
    createElement(tag) {
      if (tag !== 'a') return element();
      return {
        click() {
          assert.ok(body.children.includes(this));
          downloads.push({ href: this.href, name: this.download });
        },
        remove() {
          assert.equal(body.children.pop(), this);
        },
      };
    },
  };

  let allowed = false;
  const calls = [];
  const tab = (id, url, index = 0, active = true) => ({ id, url, index, active, pinned: false, groupId: -1 });
  const chrome = {
    runtime: { getURL: () => popupUrl },
    windows: {
      getAll(options) {
        assert.deepEqual(options, { populate: true, windowTypes: ['normal', 'popup'] });
        calls.push('windows');
        return Promise.resolve([
          { id: 11, focused: false, tabs: [tab(101, sourceUrl), tab(102, 'edge://newtab/', 1, false)] },
          { id: 22, focused: true, tabs: [tab(201, excludedUrl)] },
          { id: 33, incognito: true, tabs: [tab(301, 'https://example.test/private')] },
        ]);
      },
    },
    tabGroups: { query: async () => [] },
    permissions: {
      async request(request) {
        assert.deepEqual(request, { permissions: ['bookmarks'] });
        calls.push('request bookmark permission');
        assert.equal(get('download').disabled, true);
        assert.equal(get('options').disabled, true);
        return allowed;
      },
    },
    bookmarks: {
      async getTree() {
        calls.push('read bookmarks');
        return [{ children: [{ title: 'Favorites bar', children: [{ title: 'Favorite', url: bookmarkUrl }] }] }];
      },
    },
  };
  const globals = {
    window: element(),
    document,
    chrome,
    location: { hash: '#11' },
    navigator: { userAgent: 'Mozilla/5.0 Chrome/144.0.0.0 Safari/537.36 Edg/144.0.0.0' },
    Option: class Option {
      constructor(label, value) {
        this.label = label;
        this.value = value;
      }
    },
  };
  for (const [name, value] of Object.entries(globals)) {
    const original = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { configurable: true, value });
    t.after(() => {
      if (original) Object.defineProperty(globalThis, name, original);
      else delete globalThis[name];
    });
  }
  let blob;
  let revoke;
  t.mock.method(URL, 'createObjectURL', (value) => {
    blob = value;
    return objectUrl;
  });
  const revoked = t.mock.method(URL, 'revokeObjectURL', (url) => assert.equal(url, objectUrl));

  await import('../export.js');
  assert.match(get('introduction').textContent, /^Export this Edge profile\./);
  get('profile-name').value = '  Edge fixture  ';
  get('window-scope').value = 'selected';
  const choosing = get('window-scope').fire('change');
  assert.equal(get('download').disabled, true);
  await choosing;
  const choices = get('window-list').children.map(({ children }) => children[0]);
  assert.deepEqual(choices.map(({ value, checked }) => [value, checked]), [[11, true], [22, true]]);
  choices[1].checked = false;

  t.mock.method(globalThis, 'setTimeout', (callback, delay) => {
    assert.equal(delay, 30_000);
    revoke = callback;
    return 71;
  });
  await get('download').fire('click');
  assert.equal(get('status').dataset.state, 'error');
  assert.match(get('status').textContent, /^Access was declined\./);
  assert.deepEqual(calls, ['windows', 'request bookmark permission']);
  assert.deepEqual(downloads, []);
  assert.equal(blob, undefined);
  assert.equal(revoke, undefined);
  assert.equal(get('download').disabled, false);

  allowed = true;
  await get('download').fire('click');
  assert.deepEqual(calls, [
    'windows', 'request bookmark permission', 'request bookmark permission', 'windows', 'read bookmarks',
  ]);
  assert.equal(get('status').dataset.state, 'success');
  assert.match(get('status').textContent, /2 tabs in 1 window/);
  assert.equal(downloads.length, 1);
  assert.equal(downloads[0].href, objectUrl);
  assert.match(downloads[0].name, /^astra-edge-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{3}Z\.json$/);
  assert.deepEqual(body.children, []);
  assert.equal(blob.type, 'application/json');
  const saved = JSON.parse(await blob.text());
  assert.deepEqual([saved.version, saved.source, saved.profileName], [1, 'edge', 'Edge fixture']);
  assert.deepEqual(saved.windows.map(({ id, focused, tabs }) => ({
    id, focused, tabs: tabs.map(({ url, active }) => [url, active]),
  })), [{ id: 11, focused: true, tabs: [[sourceUrl, true], ['about:blank', false]] }]);
  assert.deepEqual(saved.bookmarks.map(({ title, children }) => ({
    title, urls: children.map(({ url }) => url),
  })), [{ title: 'Favorites bar', urls: [bookmarkUrl] }]);
  assert.deepEqual([saved.history, saved.extensions], [[], []]);
  globals.window.fire('pagehide');
  assert.equal(revoked.mock.callCount(), 1);
  revoke();
  assert.equal(revoked.mock.callCount(), 1);
});
