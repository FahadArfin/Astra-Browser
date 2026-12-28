import assert from 'node:assert/strict';
import test from 'node:test';

class Element {
  children = [];
  dataset = {};
  handlers = new Map();
  value = '';

  addEventListener(event, handler) {
    this.handlers.set(event, handler);
  }

  append(...children) {
    this.children.push(...children);
  }

  replaceChildren() {
    this.children.length = 0;
  }

  querySelectorAll(selector) {
    assert.equal(selector, 'input:checked');
    return this.children.flatMap((label) => label.children.filter((child) => child.checked));
  }
}

function installGlobals(t, globals) {
  for (const [name, value] of Object.entries(globals)) {
    const prior = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { configurable: true, value });
    t.after(() => {
      if (prior) Object.defineProperty(globalThis, name, prior);
      else delete globalThis[name];
    });
  }
}

for (const source of ['chrome', 'edge']) {
  test(`${source} export page downloads a workspace through supported extension APIs`, async (t) => {
    const id = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const url = 'https://example.test/selected';
    const optionalPermissions = ['bookmarks', 'history', 'management'];
    const denied = [];
    const requested = [];
    const elementIds = [
      'introduction', 'workspace', 'profile-name', 'window-scope', 'window-choices', 'window-list',
      'window-message', 'options', 'search-engine', 'home-page', 'download', 'status',
    ];
    const elements = Object.fromEntries(elementIds.map((name) => [name, new Element()]));
    elements['search-engine'].add = () => {};
    elements['window-scope'].value = 'selected';
    elements.options.querySelectorAll = (selector) => {
      assert.equal(selector, 'input[type="checkbox"]');
      return [...optionalPermissions, 'defaultZoom'].map((name) => ({ name, checked: true }));
    };
    let exportedBlob;
    let downloaded;
    const link = { click: () => { downloaded = link.download; }, remove() {} };
    const browserApis = {
      runtime: { id, getURL: (path) => `chrome-extension://${id}/${path}` },
      windows: { getAll: async () => [
        { id: 1, focused: true, tabs: [{ id: 10, active: true, groupId: 4, url }] },
        { id: 2, tabs: [{ id: 20, active: true, url: 'https://example.test/unselected' }] },
      ] },
      tabGroups: { query: async () => [{ id: 4, windowId: 1, title: 'Work', color: 'blue' }] },
      tabs: { getZoomSettings: async () => ({ defaultZoomFactor: 1.25 }) },
      bookmarks: { getTree: async () => [{ children: [{ title: 'Bookmark', url }] }] },
      history: { search: async () => [{ url, title: 'Visit', lastVisitTime: 1_720_000_000_000 }] },
      management: { getAll: async () => [{ id: 'b'.repeat(32), name: 'Example', type: 'extension' }] },
      permissions: { request: async ({ permissions }) => { requested.push(permissions); return true; } },
    };
    const allowApis = (name, api) => new Proxy(api, {
      get(target, property) {
        if (Object.hasOwn(target, property)) return target[property];
        const access = `${name}.${String(property)}`;
        denied.push(access);
        assert.fail(`Unexpected browser API access: ${access}`);
      },
    });
    const chrome = allowApis('chrome', Object.fromEntries(
      Object.entries(browserApis).map(([name, api]) => [name, allowApis(`chrome.${name}`, api)]),
    ));

    installGlobals(t, {
      chrome,
      document: {
        getElementById: (name) => elements[name],
        createElement: (tag) => tag === 'a' ? link : new Element(),
        body: new Element(),
      },
      location: { hash: '#1' },
      navigator: { userAgent: `Mozilla/5.0 Chrome/159.0.0.0${source === 'edge' ? ' Edg/159.0.0.0' : ''}` },
      Option: class {},
      window: new Element(),
    });
    t.mock.method(URL, 'createObjectURL', (blob) => {
      exportedBlob = blob;
      return 'blob:astra-companion-test';
    });
    t.mock.method(globalThis, 'setTimeout', () => 1);

    await import(`../export.js?test-source=${source}`);
    await elements['window-scope'].handlers.get('change')();
    const choices = elements['window-list'].children;
    assert.equal(choices.length, 2);
    choices[1].children[0].checked = false;
    await elements.download.handlers.get('click')();

    assert.deepEqual(denied, []);
    assert.deepEqual(requested, [optionalPermissions]);
    assert.equal(elements.status.dataset.state, 'success', elements.status.textContent);
    assert.match(downloaded, new RegExp(`^astra-${source}-.*\\.json$`));
    assert.equal(exportedBlob.type, 'application/json');
    const session = JSON.parse(await exportedBlob.text());
    assert.equal(session.source, source);
    assert.deepEqual(session.windows.map(({ id: windowId }) => windowId), [1]);
    assert.equal(session.windows[0].tabs[0].url, url);
    assert.equal(session.windows[0].groups[0].title, 'Work');
    assert.equal(session.bookmarks[0].url, url);
    assert.equal(session.history[0].url, url);
    assert.equal(session.extensions[0].name, 'Example');
    assert.equal(session.defaultZoomFactor, 1.25);
  });
}
