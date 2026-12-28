import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import {
  collectSession, downloadSummary, HISTORY_LIMIT, listExportWindows, SEARCH_ENGINES, selectedPermissions,
  sourceBrowser,
} from '../export-session.js';

const SAMPLE_ID = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
const COMPANION_ID = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
const EXPORT_PAGE = `chrome-extension://${COMPANION_ID}/export.html`;

function mockApi({ windows = [], groups = [] } = {}) {
  return {
    runtime: { id: COMPANION_ID, getURL: () => EXPORT_PAGE },
    windows: {
      async getAll(options) {
        assert.deepEqual(options, { populate: true, windowTypes: ['normal', 'popup'] });
        return windows;
      },
    },
    tabGroups: {
      async query(options) {
        assert.deepEqual(options, {});
        return groups;
      },
    },
  };
}

function tab(id, details) {
  return { id, index: 0, active: true, pinned: false, groupId: -1, ...details };
}

test('serializes the workspace and selected categories in the shared import fixture', async () => {
  const api = mockApi({
    windows: [
      {
        id: 3, focused: false, left: -20, top: 50, width: 1200, height: 800, tabs: [
          tab(11, {
            index: 1, url: 'https://example.test/docs?topic=api#intro', title: 'Documentation',
            active: false, mutedInfo: { muted: true, extensionId: SAMPLE_ID }, groupId: 40,
          }),
          tab(10, { url: 'https://example.test/', title: 'Start', pinned: true, favIconUrl: 'https://example.test/icon' }),
          tab(12, { index: 2, url: 'edge://settings', active: false, groupId: 41 }),
        ],
      },
      { id: 4, focused: false, left: 40, top: 60, width: 0, height: 720, tabs: [
        tab(20, { url: '', pendingUrl: 'https://example.test/reading', groupId: 40 }),
      ] },
      { id: 5, focused: true, tabs: [tab(30, { url: `${EXPORT_PAGE}#3` })] },
      { id: 6, incognito: true, tabs: [tab(31, { url: 'https://private.example.test/' })] },
    ],
    groups: [
      { id: 40, windowId: 3, title: 'Work', color: 'blue', collapsed: true },
      { id: 41, windowId: 3, title: 'Unsupported group', color: 'red', collapsed: false },
    ],
  });
  api.bookmarks = {
    async getTree() {
      return [{ title: 'Synthetic root', children: [{ title: 'Bookmarks bar', children: [
        { title: 'Projects', children: [{ title: 'Public docs', url: 'https://example.test/docs', id: '4' }] },
        { title: 'Empty folder' },
        { title: 'Local file', url: 'file:///example.txt' },
      ] }] }];
    },
  };
  api.history = {
    async search(query) {
      assert.deepEqual(query, { text: '', startTime: 0, maxResults: HISTORY_LIMIT });
      return [
        { url: 'https://example.test/previous', title: 'Previously visited', lastVisitTime: 1_720_000_000_123.54, visitCount: 4 },
        { url: 'https://example.test/callback#access_token=synthetic', title: 'Sensitive', lastVisitTime: 1000 },
      ];
    },
  };
  api.management = {
    async getAll() {
      return [
        { id: SAMPLE_ID, name: 'Example extension', version: '2.1.0', type: 'extension', enabled: false, permissions: ['history'] },
        { id: COMPANION_ID, name: 'Astra Migration Companion', type: 'extension' },
        { id: 'cccccccccccccccccccccccccccccccc', name: 'Example theme', type: 'theme' },
      ];
    },
  };

  const result = await collectSession(api, {
    source: 'chrome', focusedWindowId: 3, selection: { bookmarks: true, history: true, management: true },
  });
  const fixture = JSON.parse(await readFile(new URL('./fixtures/chrome-session.json', import.meta.url), 'utf8'));
  assert.deepEqual(JSON.parse(JSON.stringify(result.session)), fixture);
  assert.deepEqual(result.counts, {
    windows: 2, tabs: 3, groups: 1, bookmarks: 1, bookmarkFolders: 3, history: 1, extensions: 1,
    omittedUrls: 3, unavailableWindows: 0,
  });
});

test('lists only regular windows with exportable tabs and uses a portable tab title', async () => {
  const api = mockApi({ windows: [
    { id: 1, incognito: true, tabs: [tab(10, { url: 'https://private.example.test/' })] },
    { id: 2, tabs: [tab(20, { url: `${EXPORT_PAGE}#3` })] },
    { id: 3, tabs: [
      tab(30, { url: 'https://example.test/reading', active: false, title: 'Reading list' }),
      tab(31, { url: 'https://example.test/?token=synthetic', title: 'Sensitive active tab' }),
      tab(32, { url: 'https://example.test/private', incognito: true, title: 'Private' }),
    ] },
    { id: 4, tabs: [
      tab(40, { url: 'https://example.test/work', active: false, title: 'Work tools' }),
      tab(41, { pendingUrl: 'https://example.test/docs', title: 'Work documentation' }),
    ] },
  ] });
  assert.deepEqual(await listExportWindows(api), [
    { id: 3, tabCount: 1, title: 'Reading list' },
    { id: 4, tabCount: 2, title: 'Work documentation' },
  ]);
});

test('keeps Chrome new tabs as native placeholders and exports groups that contain them', async () => {
  const api = mockApi({
    windows: [
      { id: 1, tabs: [tab(10, { url: 'chrome://newtab/', title: 'New Tab' })] },
      { id: 2, tabs: [
        tab(20, { url: 'chrome://new-tab-page/', groupId: 7 }),
        tab(21, { index: 1, active: false, url: 'chrome://settings/', groupId: 7 }),
        tab(22, { index: 2, active: false, url: 'about:blank', pendingUrl: 'https://example.test/' }),
        tab(23, { index: 3, active: false, url: 'chrome://newtab/?token=private' }),
      ] },
    ],
    groups: [{ id: 7, windowId: 2, title: 'Personal', color: 'orange', collapsed: false }],
  });

  const choices = await listExportWindows(api, 'chrome');
  assert.deepEqual(choices.map(({ id, tabCount }) => [id, tabCount]), [[1, 1], [2, 2]]);

  const { session, counts } = await collectSession(api, { source: 'chrome', selection: {} });
  assert.equal(session.windows[0].tabs[0].url, 'about:blank');
  assert.equal(session.windows[0].tabs[0].title, '');
  assert.equal(session.windows[0].tabs[0].active, true);
  assert.deepEqual(session.windows[1].tabs.map(({ url, groupId }) => [url, groupId]), [
    ['about:blank', 7], ['https://example.test/', -1],
  ]);
  assert.deepEqual(session.windows[1].groups, [{ id: 7, title: 'Personal', color: 'orange', collapsed: false }]);
  assert.equal(counts.omittedUrls, 2);
});

test('keeps Edge new tabs without exporting other Edge internal addresses', async () => {
  const api = mockApi({
    windows: [
      { id: 1, tabs: [tab(10, { url: 'edge://newtab', title: 'New tab' })] },
      { id: 2, tabs: [
        tab(20, { url: 'edge://newtab/', groupId: 7 }),
        tab(21, { index: 1, active: false, url: 'edge://newtab/', pendingUrl: 'https://example.test/' }),
        tab(22, { index: 2, active: false, url: 'edge://settings/' }),
        tab(23, { index: 3, active: false, url: 'edge://newtab/?token=synthetic' }),
      ] },
    ],
    groups: [{ id: 7, windowId: 2, title: 'Work', color: 'blue', collapsed: false }],
  });

  const choices = await listExportWindows(api, 'edge');
  assert.deepEqual(choices.map(({ id, tabCount }) => [id, tabCount]), [[1, 1], [2, 2]]);

  const { session, counts } = await collectSession(api, { source: 'edge', selection: {} });
  assert.equal(session.source, 'edge');
  assert.deepEqual(session.windows[0].tabs.map(({ url, title, active }) => [url, title, active]), [
    ['about:blank', '', true],
  ]);
  assert.deepEqual(session.windows[1].tabs.map(({ url, groupId }) => [url, groupId]), [
    ['about:blank', 7], ['https://example.test/', -1],
  ]);
  assert.deepEqual(session.windows[1].groups, [{ id: 7, title: 'Work', color: 'blue', collapsed: false }]);
  assert.equal(counts.omittedUrls, 2);
});

test('exports chosen windows with their state and counts closed or ineligible choices', async () => {
  const api = mockApi({
    windows: [
      { id: 1, tabs: [tab(10, { url: 'chrome://settings' })] },
      { id: 2, focused: false, left: -10, top: 20, width: 800, height: 600, tabs: [
        tab(20, { url: 'https://example.test/work', pinned: true }),
        tab(21, { url: 'https://example.test/docs', index: 1, active: false, groupId: 5 }),
      ] },
      { id: 3, tabs: [tab(30, { url: 'https://example.test/personal' })] },
      { id: 4, tabs: [tab(40, { url: 'edge://settings' })] },
      { id: 5, focused: false, tabs: [tab(50, { url: 'https://example.test/reading' })] },
    ],
    groups: [{ id: 5, windowId: 2, title: 'Work', color: 'blue', collapsed: true }],
  });
  const options = {
    source: 'edge', selection: {}, focusedWindowId: 2, windowIds: [2, 2, 4, 5, 8], profileName: '  Work  ',
  };
  const { session, counts } = await collectSession(api, options);
  assert.equal(session.profileName, 'Work');
  assert.deepEqual(session.windows.map(({ id, focused }) => [id, focused]), [[2, true], [5, false]]);
  const [window] = session.windows;
  assert.deepEqual(window.bounds, [-10, 20, 800, 600]);
  assert.deepEqual(window.tabs.map(({ id, pinned, groupId }) => [id, pinned, groupId]), [
    [20, true, -1], [21, false, 5],
  ]);
  assert.deepEqual(window.groups, [{ id: 5, title: 'Work', color: 'blue', collapsed: true }]);
  assert.equal(counts.groups, 1);
  assert.equal(counts.unavailableWindows, 2);
  assert.equal(counts.omittedUrls, 1);
  assert.equal(downloadSummary(counts, options.selection, session, true),
    'Download requested with 3 tabs in 2 windows, 1 tab group. 2 selected windows closed or had no exportable tabs. ' +
    'Skipped 1 unsupported or sensitive address.');
});

test('omits a blank profile label and reads optional profile categories with no windows selected', async () => {
  const api = mockApi();
  api.windows.getAll = () => assert.fail('No window reads are needed');
  api.tabGroups.query = () => assert.fail('No groups can be exported');
  api.bookmarks = { getTree: async () => [{ children: [{ title: 'Empty folder' }] }] };
  const selection = { bookmarks: true };
  const { session, counts } = await collectSession(api, {
    source: 'chrome', selection, windowIds: [], profileName: '   ', searchEngine: 'Bing',
  });
  assert.deepEqual(session.windows, []);
  assert.equal(Object.hasOwn(session, 'profileName'), false);
  assert.equal(downloadSummary(counts, selection, session, false),
    'Download requested with 0 bookmarks and 1 bookmark folder, Bing as the search engine.');
});

test('reads profile default zoom from an open web tab even when excluding windows', async () => {
  const api = mockApi({ windows: [{ id: 2, tabs: [tab(20, { url: 'https://example.test/' })] }] });
  api.tabGroups.query = () => assert.fail('No groups can be exported');
  api.tabs = { getZoomSettings: async (tabId) => {
    assert.equal(tabId, 20);
    return { defaultZoomFactor: 1.5 };
  } };
  const { session } = await collectSession(api, { source: 'edge', selection: { defaultZoom: true }, windowIds: [] });
  assert.deepEqual(session.windows, []);
  assert.equal(session.defaultZoomFactor, 1.5);
});

test('reads only selected categories and omits obvious credential-bearing URLs', async () => {
  const urls = [
    'chrome://newtab/',
    'javascript:alert(1)',
    'https://demo:synthetic@example.test/',
    'https://example.test/path?%69D-TOKEN=synthetic',
    'https://example.test/path#/callback?auth_code=synthetic',
    'https://example.test/path?x-amz-signature=synthetic',
    'http://search.example.test/?q=browser&lang=en#intro',
  ];
  const api = mockApi({
    windows: [{ id: 1, focused: true, tabs: urls.map((url, index) => tab(index, { index, url })) }],
  });

  const result = await collectSession(api, { source: 'edge', selection: {} });
  assert.equal(result.session.windows[0].focused, true);
  assert.deepEqual(result.session.windows[0].tabs.map(({ url }) => url), [urls.at(-1)]);
  assert.deepEqual(result.session.bookmarks, []);
  assert.deepEqual(result.session.history, []);
  assert.deepEqual(result.session.extensions, []);
  assert.equal(result.counts.omittedUrls, 6);
});

test('exports each supported search engine from a manual selection alone', async () => {
  assert.deepEqual(SEARCH_ENGINES, ['Google', 'Bing', 'DuckDuckGo', 'Brave', 'Ecosia']);
  for (const searchEngine of SEARCH_ENGINES) {
    const { session } = await collectSession(mockApi(), { source: 'chrome', selection: {}, searchEngine });
    assert.deepEqual(JSON.parse(JSON.stringify(session)), {
      version: 1, source: 'chrome', windows: [], bookmarks: [], history: [], extensions: [], searchEngine,
    });
  }
  assert.deepEqual(selectedPermissions({ searchEngine: 'Ecosia' }), []);
});

test('omits the search engine for the default or an unsupported selection', async () => {
  for (const searchEngine of [undefined, '', 'Keep Astra default', 'duckduckgo', 'https://example.test/']) {
    const { session } = await collectSession(mockApi(), { source: 'edge', selection: {}, searchEngine });
    assert.equal(Object.hasOwn(session, 'searchEngine'), false);
  }
});

test('exports an explicit home page even without open web tabs', async () => {
  const homePage = 'https://example.test/start?lang=en#intro';
  const { session } = await collectSession(mockApi(), {
    source: 'edge', selection: {}, homePage: `  ${homePage}  `,
  });
  assert.equal(session.homePage, homePage);
  assert.deepEqual(session.windows, []);
  assert.deepEqual(selectedPermissions({ homePage, defaultZoom: true }), []);
});

test('omits missing, unsupported, and sensitive home pages', async () => {
  const addresses = [
    undefined, ' ', 'example.test', 'chrome://newtab/', 'https://user:synthetic@example.test/',
    'https://example.test/start?access_token=synthetic', 'https://example.test/#/start?otp=synthetic',
    `https://example.test/${'a'.repeat(32_768)}`,
  ];
  for (const homePage of addresses) {
    const { session } = await collectSession(mockApi(), { source: 'chrome', selection: {}, homePage });
    assert.equal(Object.hasOwn(session, 'homePage'), false);
  }
});

test('reads the profile default zoom only when selected', async () => {
  const api = mockApi({ windows: [
    { id: 1, incognito: true, tabs: [tab(10, { url: 'https://private.example.test/' })] },
    { id: 2, tabs: [tab(20, { url: 'https://example.test/' })] },
  ] });
  const readTabIds = [];
  api.tabs = {
    async getZoomSettings(tabId) {
      readTabIds.push(tabId);
      return { defaultZoomFactor: 1.25, mode: 'automatic', scope: 'per-origin' };
    },
  };

  const unselected = await collectSession(api, { source: 'edge', selection: {} });
  assert.equal(Object.hasOwn(unselected.session, 'defaultZoomFactor'), false);
  assert.deepEqual(readTabIds, []);

  const selected = await collectSession(api, { source: 'edge', selection: { defaultZoom: true } });
  assert.equal(selected.session.defaultZoomFactor, 1.25);
  assert.deepEqual(readTabIds, [20]);
});

test('can read default zoom from the companion tab in a preferences-only export', async () => {
  const api = mockApi({ windows: [{ id: 2, tabs: [tab(20, { url: `${EXPORT_PAGE}#3` })] }] });
  const readTabIds = [];
  api.tabs = {
    async getZoomSettings(tabId) {
      readTabIds.push(tabId);
      return { defaultZoomFactor: 0.25 };
    },
  };
  const { session } = await collectSession(api, { source: 'chrome', selection: { defaultZoom: true } });
  assert.deepEqual(session.windows, []);
  assert.deepEqual(readTabIds, [20]);
  assert.equal(session.defaultZoomFactor, 0.25);
});

test('falls back to the companion tab after a zoom API failure on a web tab', async () => {
  const api = mockApi({ windows: [{ id: 2, tabs: [
    tab(10, { url: 'https://example.test/' }),
    tab(20, { url: EXPORT_PAGE }),
  ] }] });
  const readTabIds = [];
  api.tabs = {
    async getZoomSettings(tabId) {
      readTabIds.push(tabId);
      if (tabId === 10) throw new Error('Synthetic closed tab');
      return { defaultZoomFactor: 5 };
    },
  };
  const { session } = await collectSession(api, { source: 'chrome', selection: { defaultZoom: true } });
  assert.deepEqual(readTabIds, [10, 20]);
  assert.equal(session.defaultZoomFactor, 5);
});

test('omits an unavailable or invalid zoom factor without dropping other settings', async () => {
  const api = mockApi({ windows: [{ id: 2, tabs: [tab(20, { url: 'https://example.test/' })] }] });
  for (const defaultZoomFactor of [undefined, null, '1.25', NaN, Infinity, 0, 0.24, 5.01]) {
    api.tabs = { getZoomSettings: async () => ({ defaultZoomFactor }) };
    const { session } = await collectSession(api, {
      source: 'edge', selection: { defaultZoom: true }, searchEngine: 'Bing',
    });
    assert.equal(Object.hasOwn(session, 'defaultZoomFactor'), false);
    assert.equal(session.searchEngine, 'Bing');
  }
});

test('fails the export as a unit when a selected browser API fails', async () => {
  const api = mockApi();
  api.history = { search: async () => { throw new Error('Synthetic history failure'); } };
  await assert.rejects(collectSession(api, { source: 'chrome', selection: { history: true } }));
});

test('keeps valid UTF-8 titles and only exports addresses within Astra’s length limit', async () => {
  const api = mockApi({ windows: [{ id: 1, focused: true, tabs: [
    tab(1, { url: 'https://example.test/', title: '\ud800' + '界'.repeat(6_000) }),
    tab(2, { index: 1, url: `https://example.test/${'a'.repeat(32_768)}` }),
  ] }] });

  const result = await collectSession(api, { source: 'edge', selection: {} });
  assert.deepEqual(result.session.windows[0].tabs.map(({ url }) => url), ['https://example.test/']);
  const title = result.session.windows[0].tabs[0].title;
  assert.equal(title, '�' + '界'.repeat(5_460));
  assert.equal(result.counts.omittedUrls, 1);
});

test('clears structured sign-in data echoed in titles on ordinary addresses', async () => {
  const callbackTitle = String.raw` [{"login":{"\u0061ccess_token" : "synthetic-marker"}}]`;
  const regularTitle = '{"topic":"password managers"}';
  const url = 'https://example.test/docs';
  const api = mockApi({ windows: [{ id: 1, focused: true, tabs: [
    tab(1, { url, title: callbackTitle }),
    tab(2, { index: 1, active: false, url, title: regularTitle }),
  ] }] });

  assert.deepEqual(await listExportWindows(api, 'edge'), [{ id: 1, tabCount: 2, title: '' }]);
  const { session } = await collectSession(api, { source: 'edge', selection: {} });
  assert.deepEqual(session.windows[0].tabs.map(({ url, title }) => [url, title]), [
    [url, ''],
    [url, regularTitle],
  ]);
});

test('identifies Edge ahead of the shared Chrome user-agent component', () => {
  assert.equal(sourceBrowser('Mozilla/5.0 Chrome/144.0.0.0 Safari/537.36 Edg/144.0.0.0'), 'edge');
  assert.equal(sourceBrowser('Mozilla/5.0 Chrome/144.0.0.0 Safari/537.36'), 'chrome');
});

test('the manifest requests only tab, group, and explicitly selected optional permissions', async () => {
  const manifest = JSON.parse(await readFile(new URL('../manifest.json', import.meta.url), 'utf8'));
  assert.deepEqual(manifest.permissions, ['tabs', 'tabGroups']);
  assert.deepEqual(manifest.optional_permissions, selectedPermissions({ bookmarks: true, history: true, management: true }));
  assert.deepEqual(selectedPermissions({ bookmarks: true, history: false, unrelated: true }), ['bookmarks']);
  assert.equal(manifest.incognito, 'not_allowed');
  assert.equal(manifest.host_permissions, undefined);
  assert.equal(manifest.content_scripts, undefined);
  assert.match(manifest.content_security_policy.extension_pages, /connect-src 'none'/);
});
