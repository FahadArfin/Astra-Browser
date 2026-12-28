export const HISTORY_LIMIT = 5_000;
// Match the provider names in crates/model/src/navigation.rs.
export const SEARCH_ENGINES = Object.freeze(['Google', 'Bing', 'DuckDuckGo', 'Brave', 'Ecosia']);
// Match the version 1 limits in crates/migration/src/lib.rs.
export const MAX_EXPORT_BYTES = 16 * 1024 * 1024;
const MAX_TITLE_BYTES = 16_384;
const MAX_URL_BYTES = 32_768;
const utf8 = new TextEncoder();
const decodeUtf8 = new TextDecoder('utf-8', { ignoreBOM: true });

// Mirror crates/model/src/navigation/credentials.rs before creating a portable file.
const SENSITIVE_PARAMETERS = new Set([
  'accesstoken', 'apikey', 'apisecret', 'auth', 'authtoken', 'authcode', 'authorization',
  'clientassertion', 'clientsecret', 'code', 'codeverifier', 'credential', 'idtoken', 'jwt',
  'oauthcode', 'oauthtoken', 'oauthtokensecret', 'otp', 'passwd', 'password', 'privatekey',
  'pwd', 'refreshtoken', 'resettoken', 'samlrequest', 'samlresponse', 'session', 'sessionid',
  'sessiontoken', 'sig', 'signature', 'sso', 'token', 'tokenhash', 'xapikey', 'xamzcredential',
  'xamzsecuritytoken', 'xamzsignature', 'xgoogcredential', 'xgoogsecuritytoken', 'xgoogsignature',
  'authorizationcode', 'bearer', 'bearertoken', 'csrftoken', 'devicetoken', 'jsessionid',
  'logintoken', 'magictoken', 'oauthverifier', 'oobcode', 'passwordresettoken', 'phpsessid',
  'securitytoken', 'sessionkey', 'verificationtoken', 'xsrftoken',
  'apppassword', 'assertion', 'authenticitytoken', 'confirmationtoken', 'confirmpassword',
  'currentpassword', 'devicecode', 'newpassword', 'oauthsignature', 'oldpassword',
  'onetimepassword', 'passwordconfirmation', 'remembertoken', 'resetpasswordtoken',
  'signintoken', 'unlocktoken',
]);

export function sourceBrowser(userAgent) {
  return /\bEdg\//i.test(userAgent) ? 'edge' : 'chrome';
}

export function selectedPermissions(selection) {
  return ['bookmarks', 'history', 'management'].filter((permission) => selection[permission]);
}

function sensitiveName(name) {
  return SENSITIVE_PARAMETERS.has(name.toLowerCase().replace(/[^a-z0-9]/g, ''));
}

function sensitiveKey(name) {
  return sensitiveName(name) ||
    ((name.includes('[') || name.includes('.')) && name.split(/[\[\].]/).some(sensitiveName));
}

// Inspect duplicate and nested JSON keys without constructing a second copy
// of an entire redirect payload. Decode only escaped member names.
function sensitiveJsonKeys(input) {
  const text = input.trimStart();
  if ((text[0] !== '{' && text[0] !== '[') || !text.includes(':')) return false;
  let cursor = 0;
  while (cursor < text.length) {
    const start = text.indexOf('"', cursor);
    if (start === -1) break;
    let end = start + 1;
    while (end < text.length && text[end] !== '"') {
      end += text[end] === '\\' ? 2 : 1;
    }
    if (end >= text.length) break;
    cursor = end + 1;
    while (cursor < text.length && /\s/.test(text[cursor])) cursor += 1;
    if (text[cursor] !== ':') continue;
    let key = text.slice(start + 1, end);
    if (key.includes('\\')) {
      try {
        key = JSON.parse(text.slice(start, end + 1));
      } catch {
        continue;
      }
    }
    if (sensitiveKey(key)) return true;
  }
  return false;
}

// Check just the compact token envelope. A direct-encryption JWE can omit
// the encrypted key, leaving an empty second component.
function compactToken(value) {
  const token = /^bearer /i.test(value) ? value.slice(7).trimStart() : value;
  if (!token.startsWith('eyJ')) return false;
  const parts = token.split('.', 6);
  if ((parts.length !== 3 && parts.length !== 5) || parts[0].length < 8) return false;
  return parts.every((part, index) =>
    (parts.length === 5 && index === 1 && !part) || /^[A-Za-z0-9_-]+$/.test(part));
}

function routeSegments(path) {
  let previous = '';
  let payloadFollows = false;
  for (const part of path.split('/')) {
    if (!part) continue;
    const separator = part.indexOf(';');
    const segment = separator === -1 ? part : part.slice(0, separator);
    if (payloadFollows || compactToken(segment) || sensitiveJsonKeys(segment) ||
        ((segment.startsWith('(S(') || segment.startsWith('(F(')) && segment.endsWith('))'))) {
      return true;
    }
    const current = segment.toLowerCase();
    payloadFollows = /^(reset[-_]?password|password[-_]reset|magic[-_]?link)$/.test(current) ||
      (current === 'reset' && previous === 'password') ||
      (current === 'password' && previous === 'reset');
    previous = current;
  }
  return false;
}

function encodedRoute(path) {
  return routeSegments(path) || path.split(';').slice(1)
    .some((field) => sensitiveKey(field.split(/[=/&]/, 1)[0]));
}

function credentialRoute(path) {
  if (!path) return false;
  if (routeSegments(path)) return true;
  if (path.includes('%')) {
    for (const [key, value] of new URLSearchParams(path)) {
      if (encodedRoute(key) || encodedRoute(value)) return true;
    }
  }
  return false;
}

function sensitiveNested(value, depth) {
  if (!/[@?#;]/.test(value)) {
    return (value.includes('/') && credentialRoute(value)) ||
      ((/=|%[0-9a-f]{2}/i.test(value)) &&
        (depth === 0 || sensitiveFields(value, depth - 1)));
  }
  const assignment = value.indexOf('=');
  if (assignment !== -1 && sensitiveKey(value.slice(0, assignment))) return true;
  // Resolve relative callbacks without visiting them.
  try {
    const nested = new URL(value, 'https://redirect.invalid/');
    return depth === 0 || sensitiveUrl(nested, depth - 1);
  } catch {
    return false;
  }
}

function sensitiveFields(fields, depth) {
  if (!fields) return false;
  for (const [key, value] of new URLSearchParams(fields.replaceAll(';', '&'))) {
    if (compactToken(key) || compactToken(value) || sensitiveJsonKeys(key) ||
        sensitiveJsonKeys(value) || sensitiveKey(key)) {
      return true;
    }
    if (sensitiveNested(key, depth) || sensitiveNested(value, depth)) return true;
  }
  return false;
}

function sensitiveUrl(url, depth) {
  const fragment = url.hash.slice(1);
  const query = fragment.indexOf('?');
  return Boolean(url.username || url.password) ||
    credentialRoute(url.pathname) ||
    credentialRoute(query === -1 ? fragment : fragment.slice(0, query)) ||
    (url.pathname.includes(';') && url.pathname.split('/').some((segment) => {
      const separator = segment.indexOf(';');
      return separator !== -1 && sensitiveFields(segment.slice(separator + 1), depth);
    })) ||
    sensitiveFields(url.search, depth) ||
    sensitiveFields(fragment, depth) ||
    (query !== -1 && sensitiveFields(fragment.slice(query + 1), depth));
}

function portableUrl(value) {
  // Avoid building a byte buffer for each ordinary history address. UTF-8
  // takes at most three bytes per UTF-16 unit and at least one.
  if (typeof value !== 'string' || value.length > MAX_URL_BYTES ||
      (value.length * 3 > MAX_URL_BYTES && utf8.encode(value).length > MAX_URL_BYTES)) {
    return undefined;
  }

  let url;
  try {
    url = new URL(value);
  } catch {
    return undefined;
  }
  if (!['https:', 'http:'].includes(url.protocol) || sensitiveUrl(url, 3)) {
    return undefined;
  }

  return value;
}

export function portableHomePage(value) {
  return typeof value === 'string' ? portableUrl(value.trim()) : undefined;
}

function getTabUrl(tab, source) {
  const value = tab.url || tab.pendingUrl;
  const address = typeof value === 'string' ? value.toLowerCase() : '';
  const chromeNewTab = source === 'chrome' &&
    (address === 'chrome://newtab/' || address === 'chrome://new-tab-page/');
  const edgeNewTab = source === 'edge' &&
    (address === 'edge://newtab' || address === 'edge://newtab/');
  if (address === 'about:blank' || chromeNewTab || edgeNewTab) {
    // A blank page can be the placeholder for the tab's first navigation.
    // Transfer it as Astra's native Start tab if no web address is available.
    return portableUrl(tab.pendingUrl) ?? 'about:blank';
  }
  return portableUrl(value);
}

function regularWindow(window) {
  return !window.incognito && Number.isInteger(window.id);
}

function regularTab(tab) {
  return !tab.incognito && Number.isInteger(tab.id);
}

function readOpenWindows(api) {
  return api.windows.getAll({ populate: true, windowTypes: ['normal', 'popup'] });
}

export async function listExportWindows(api, source) {
  const windows = await readOpenWindows(api);
  return windows.filter(regularWindow).flatMap((window) => {
    const tabs = (window.tabs ?? []).filter((tab) => regularTab(tab) && getTabUrl(tab, source));
    if (tabs.length === 0) return [];
    const representative = tabs.find((tab) => tab.active) ?? tabs[0];
    return [{ id: window.id, tabCount: tabs.length, title: exportPortableTitle(representative.title) }];
  });
}

// A tab can already show a safe destination while its previous callback
// address remains in the title. Check the full label before truncation.
// For group and folder names, only screen complete URLs so that names
// using assignment syntax retain their original wording.
function exportPortableTitle(value, { checkInlineFields = true } = {}) {
  if (checkInlineFields && value && sensitiveJsonKeys(value)) return '';
  if (value && (value.includes('://') ||
      (checkInlineFields && (value.includes('=') || value.includes('eyJ'))))) {
    for (const [word] of value.matchAll(/\S+/g)) {
      const punctuation = '"\'()<>,';
      let start = 0;
      let end = word.length;
      while (start < end && punctuation.includes(word[start])) start += 1;
      while (end > start && punctuation.includes(word[end - 1])) end -= 1;
      const part = word.slice(start, end);
      if (part.includes('://')) {
        try {
          if (sensitiveUrl(new URL(part), 3)) return '';
          continue;
        } catch {
          // A partial address may still contain a credential assignment.
        }
      }
      if (checkInlineFields && (compactToken(part) ||
          (part.includes('=') && sensitiveFields(part, 3)))) return '';
    }
  }
  return exportTitle(value);
}

function exportTitle(value) {
  const title = value?.toWellFormed() ?? '';
  // Every UTF-16 code unit produces at most three UTF-8 bytes.
  if (title.length * 3 <= MAX_TITLE_BYTES) {
    return title;
  }

  const bytes = new Uint8Array(MAX_TITLE_BYTES);
  const { written } = utf8.encodeInto(title, bytes);
  return decodeUtf8.decode(bytes.subarray(0, written));
}

function windowBounds(browserWindow) {
  const { left, top, width, height } = browserWindow;
  const bounds = [left, top, width, height];
  const valid = bounds.every((value) => Number.isInteger(value) && value >= -2_147_483_648 && value <= 2_147_483_647);
  return valid && width > 0 && height > 0 ? bounds : undefined;
}

function collectWindows(windows, groups, source, focusedWindowId, selectedWindowIds, skipUrl) {
  const groupsById = new Map(groups.map((group) => [group.id, group]));
  const sessionWindows = [];

  for (const browserWindow of windows) {
    if (!regularWindow(browserWindow) || (selectedWindowIds && !selectedWindowIds.has(browserWindow.id))) {
      continue;
    }

    const tabs = [];
    const sessionGroups = new Map();
    for (const tab of browserWindow.tabs ?? []) {
      if (!regularTab(tab)) {
        continue;
      }

      const url = getTabUrl(tab, source);
      if (!url) {
        skipUrl(tab.url || tab.pendingUrl);
        continue;
      }

      let groupId = -1;
      const group = groupsById.get(tab.groupId);
      if (group?.windowId === browserWindow.id) {
        groupId = group.id;
        if (!sessionGroups.has(groupId)) {
          sessionGroups.set(groupId, {
            id: groupId,
            title: exportPortableTitle(group.title, { checkInlineFields: false }),
            color: group.color,
            collapsed: group.collapsed,
          });
        }
      }

      tabs.push({
        id: tab.id,
        url,
        title: url === 'about:blank' ? '' : exportPortableTitle(tab.title),
        active: tab.active,
        pinned: tab.pinned,
        muted: tab.mutedInfo?.muted ?? false,
        groupId,
        index: tab.index,
      });
    }

    if (tabs.length > 0) {
      const bounds = windowBounds(browserWindow);
      sessionWindows.push({
        id: browserWindow.id,
        focused: focusedWindowId === undefined ? browserWindow.focused : browserWindow.id === focusedWindowId,
        ...(bounds && { bounds }),
        tabs: tabs.sort((left, right) => left.index - right.index),
        groups: [...sessionGroups.values()],
      });
    }
  }

  return sessionWindows;
}

function collectBookmarks(nodes, skipUrl) {
  const bookmarks = [];
  let count = 0;
  let folders = 0;

  for (const node of nodes) {
    if (node.url === undefined) {
      const children = collectBookmarks(node.children ?? [], skipUrl);
      bookmarks.push({
        title: exportPortableTitle(node.title, { checkInlineFields: false }),
        children: children.bookmarks,
      });
      count += children.count;
      folders += 1 + children.folders;
      continue;
    }

    const url = portableUrl(node.url);
    if (!url) {
      skipUrl(node.url);
      continue;
    }

    bookmarks.push({ title: exportPortableTitle(node.title), url });
    count += 1;
  }

  return { bookmarks, count, folders };
}

function collectHistory(items, skipUrl) {
  const history = [];
  for (const item of items) {
    const url = portableUrl(item.url);
    if (!url) {
      skipUrl(item.url);
      continue;
    }

    if (Number.isFinite(item.lastVisitTime)) {
      history.push({ url, title: exportPortableTitle(item.title), lastVisitTime: Math.trunc(item.lastVisitTime) });
    }
  }
  return history;
}

async function readDefaultZoomFactor(api, tabId) {
  if (!Number.isInteger(tabId)) return undefined;

  try {
    const settings = await api.tabs?.getZoomSettings?.(tabId);
    const factor = settings?.defaultZoomFactor;
    if (Number.isFinite(factor) && factor >= 0.25 && factor <= 5) return factor;
  } catch {
    // An unavailable zoom setting should not block other selected data.
  }
  return undefined;
}

function findExportTab(windows, exportUrl) {
  for (const window of windows) {
    if (window.incognito) continue;
    const tab = window.tabs?.find((tab) => !tab.incognito &&
      (tab.url === exportUrl || tab.url?.startsWith(`${exportUrl}#`)));
    if (tab) return tab;
  }
  return undefined;
}

export async function collectSession(api, {
  source, focusedWindowId, selection, searchEngine, homePage, profileName, windowIds,
}) {
  const exportUrl = api.runtime.getURL('export.html');
  const [windows, groups, roots, historyItems, extensionItems] = await Promise.all([
    windowIds?.length === 0 && !selection.defaultZoom ? [] : readOpenWindows(api),
    windowIds?.length === 0 ? [] : api.tabGroups.query({}),
    selection.bookmarks ? api.bookmarks.getTree() : [],
    selection.history ? api.history.search({ text: '', startTime: 0, maxResults: HISTORY_LIMIT }) : [],
    selection.management ? api.management.getAll() : [],
  ]);

  let omittedUrls = 0;
  function skipUrl(url) {
    if (url && url !== exportUrl && !url.startsWith(`${exportUrl}#`)) {
      omittedUrls += 1;
    }
  }

  const selectedWindowIds = windowIds === undefined ? undefined : new Set(windowIds);
  const sessionWindows = collectWindows(windows, groups, source, focusedWindowId, selectedWindowIds, skipUrl);
  const { bookmarks, count: bookmarkCount, folders: bookmarkFolders } = collectBookmarks(
    roots.flatMap((root) => root.children ?? []), skipUrl,
  );
  const history = collectHistory(historyItems, skipUrl);
  const extensions = extensionItems
    .filter((item) => item.type === 'extension' && item.id !== api.runtime.id)
    .map(({ name, id, version, enabled }) => ({ name: exportTitle(name), id, version, enabled }));
  const session = { version: 1, source, windows: sessionWindows, bookmarks, history, extensions };
  const name = exportTitle(profileName?.trim());
  if (name) session.profileName = name;
  if (SEARCH_ENGINES.includes(searchEngine)) {
    session.searchEngine = searchEngine;
  }
  const home = portableHomePage(homePage);
  if (home) session.homePage = home;
  if (selection.defaultZoom) {
    // Use the default factor reported for a regular web tab when available.
    // The companion tab uses the regular profile's default storage partition.
    // Window selection does not change which profile supplies the preference.
    const webTab = sessionWindows[0]?.tabs.find((tab) => tab.url !== 'about:blank') ?? windows.filter(regularWindow)
      .flatMap((window) => window.tabs ?? []).find((tab) => {
        if (!regularTab(tab)) return false;
        const url = getTabUrl(tab, source);
        return url !== undefined && url !== 'about:blank';
      });
    const factor = await readDefaultZoomFactor(api, webTab?.id) ??
      await readDefaultZoomFactor(api, findExportTab(windows, exportUrl)?.id);
    if (factor !== undefined) session.defaultZoomFactor = factor;
  }

  return {
    session,
    counts: {
      windows: sessionWindows.length,
      tabs: sessionWindows.reduce((count, window) => count + window.tabs.length, 0),
      groups: sessionWindows.reduce((count, window) => count + window.groups.length, 0),
      bookmarks: bookmarkCount,
      bookmarkFolders,
      history: history.length,
      extensions: extensions.length,
      omittedUrls,
      unavailableWindows: selectedWindowIds ? selectedWindowIds.size - sessionWindows.length : 0,
    },
  };
}

export function countLabel(count, singular, plural = `${singular}s`) {
  return `${count.toLocaleString()} ${count === 1 ? singular : plural}`;
}

export function unavailableWindowsNotice(count) {
  return count > 0
    ? ` ${countLabel(count, 'selected window')} closed or had no exportable tabs.`
    : '';
}

export function downloadSummary(counts, selection, session, includeWindows) {
  const items = [];
  if (includeWindows) {
    items.push(`${countLabel(counts.tabs, 'tab')} in ${countLabel(counts.windows, 'window')}`);
    items.push(countLabel(counts.groups, 'tab group'));
  }
  if (selection.bookmarks) {
    items.push(`${countLabel(counts.bookmarks, 'bookmark')} and ${countLabel(counts.bookmarkFolders, 'bookmark folder')}`);
  }
  if (selection.history) items.push(countLabel(counts.history, 'history address', 'history addresses'));
  if (selection.management) items.push(countLabel(counts.extensions, 'extension'));
  if (session.searchEngine) items.push(`${session.searchEngine} as the search engine`);
  if (session.homePage) items.push('a home page');
  if (session.defaultZoomFactor !== undefined) {
    const zoom = session.defaultZoomFactor.toLocaleString(undefined, { style: 'percent', maximumFractionDigits: 2 });
    items.push(`${zoom} default web zoom`);
  }

  const omitted = counts.omittedUrls > 0
    ? ` Skipped ${countLabel(counts.omittedUrls, 'unsupported or sensitive address', 'unsupported or sensitive addresses')}.`
    : '';
  const zoomUnavailable = selection.defaultZoom && session.defaultZoomFactor === undefined
    ? ' The source browser’s default web zoom was unavailable.'
    : '';
  return `Download requested with ${items.join(', ')}.${unavailableWindowsNotice(counts.unavailableWindows)}${omitted}${zoomUnavailable}`;
}
