import {
  collectSession, countLabel, downloadSummary, listExportWindows, MAX_EXPORT_BYTES, portableHomePage,
  SEARCH_ENGINES, selectedPermissions, sourceBrowser, unavailableWindowsNotice,
} from './export-session.js';

const source = sourceBrowser(navigator.userAgent);
const browserName = source === 'edge' ? 'Edge' : 'Chrome';
const windowIdParameter = location.hash.slice(1);
const focusedWindowId = /^\d+$/.test(windowIdParameter) ? Number(windowIdParameter) : undefined;
const workspace = document.getElementById('workspace');
const profileNameInput = document.getElementById('profile-name');
const windowScope = document.getElementById('window-scope');
const windowChoices = document.getElementById('window-choices');
const windowList = document.getElementById('window-list');
const windowMessage = document.getElementById('window-message');
const options = document.getElementById('options');
const searchEngineInput = document.getElementById('search-engine');
const homePageInput = document.getElementById('home-page');
const download = document.getElementById('download');
const status = document.getElementById('status');
const pendingDownloads = new Map();

document.getElementById('introduction').textContent =
  `Export this ${browserName} profile. To export another profile, switch to it in ${browserName} and reopen Astra Migration.`;
for (const engine of SEARCH_ENGINES) {
  searchEngineInput.add(new Option(engine, engine));
}

function showStatus(message, state) {
  status.textContent = message;
  status.dataset.state = state;
}

function releaseDownload(objectUrl) {
  const timer = pendingDownloads.get(objectUrl);
  if (timer === undefined) return;
  pendingDownloads.delete(objectUrl);
  clearTimeout(timer);
  URL.revokeObjectURL(objectUrl);
}

window.addEventListener('pagehide', () => {
  for (const objectUrl of pendingDownloads.keys()) releaseDownload(objectUrl);
});

function downloadSession(file) {
  const date = new Date().toISOString().replace(/[:.]/g, '-');
  const link = document.createElement('a');
  link.download = `astra-${source}-${date}.json`;
  link.hidden = true;
  const objectUrl = URL.createObjectURL(file);
  pendingDownloads.set(objectUrl, setTimeout(() => releaseDownload(objectUrl), 30_000));
  try {
    link.href = objectUrl;
    document.body.append(link);
    link.click();
  } catch (error) {
    releaseDownload(objectUrl);
    throw error;
  } finally {
    link.remove();
  }
}

function addWindowChoice(window, index) {
  const choice = document.createElement('label');
  const input = document.createElement('input');
  input.type = 'checkbox';
  input.value = window.id;
  input.checked = true;

  const details = document.createElement('span');
  const name = document.createElement('strong');
  const current = window.id === focusedWindowId ? ' · Opened Astra Migration here' : '';
  name.textContent = `Window ${index + 1} · ${countLabel(window.tabCount, 'exportable tab')}${current}`;
  details.append(name);
  if (window.title) {
    const title = document.createElement('small');
    title.className = 'window-title';
    title.textContent = window.title;
    details.append(title);
  }
  choice.append(input, details);
  windowList.append(choice);
}

let windowRequest = 0;
windowScope.addEventListener('change', async () => {
  const request = ++windowRequest;
  const choosing = windowScope.value === 'selected';
  windowChoices.hidden = !choosing;
  download.disabled = choosing;
  showStatus('', '');
  windowList.replaceChildren();
  if (!choosing) return;

  windowMessage.textContent = 'Finding open windows…';
  try {
    const windows = await listExportWindows(chrome, source);
    if (request !== windowRequest) return;
    windows.forEach(addWindowChoice);
    windowMessage.textContent = windows.length > 0 ? '' : 'No open windows have exportable tabs.';
    download.disabled = false;
  } catch {
    if (request !== windowRequest) return;
    windowMessage.textContent = 'Could not list windows. Change the window selection to try again.';
  }
});

function getSelectedWindowIds() {
  if (windowScope.value === 'all') return undefined;
  if (windowScope.value === 'none') return [];
  return [...windowList.querySelectorAll('input:checked')].map((input) => Number(input.value));
}

download.addEventListener('click', async () => {
  const selection = Object.fromEntries(
    [...options.querySelectorAll('input[type="checkbox"]')].map((input) => [input.name, input.checked]),
  );
  const searchEngine = searchEngineInput.value;
  const homePage = homePageInput.value.trim();
  const profileName = profileNameInput.value;
  const windowIds = getSelectedWindowIds();
  if (homePage && !portableHomePage(homePage)) {
    showStatus('Enter an HTTP or HTTPS home page without sign-in information, using at most 32,768 UTF-8 bytes.', 'error');
    homePageInput.focus();
    return;
  }
  const permissions = selectedPermissions(selection);
  workspace.disabled = true;
  options.disabled = true;
  download.disabled = true;
  showStatus('', '');

  try {
    if (permissions.length > 0) {
      showStatus('Allow access in the browser prompt to continue.', 'progress');
      if (!await chrome.permissions.request({ permissions })) {
        showStatus('Access was declined. Update your selections or grant access and try again.', 'error');
        return;
      }
    }

    showStatus('Preparing your export…', 'progress');
    const { session, counts } = await collectSession(chrome, {
      source, focusedWindowId, selection, searchEngine, homePage, profileName, windowIds,
    });
    if (counts.tabs === 0 && session.bookmarks.length === 0 && counts.history === 0 &&
        counts.extensions === 0 && !session.searchEngine && !session.homePage && session.defaultZoomFactor === undefined) {
      const message = selection.defaultZoom
        ? 'The default web zoom was unavailable. Open a website in this profile and try again.'
        : 'This profile has no exportable data in the selected categories.';
      showStatus(message + unavailableWindowsNotice(counts.unavailableWindows), 'error');
      return;
    }

    const file = new Blob([JSON.stringify(session)], { type: 'application/json' });
    if (file.size > MAX_EXPORT_BYTES) {
      showStatus('The selection exceeds Astra’s 16 MB import limit. Choose fewer windows or clear optional categories and try again.', 'error');
      return;
    }

    downloadSession(file);
    showStatus(downloadSummary(counts, selection, session, windowScope.value !== 'none'), 'success');
  } catch {
    showStatus('The export could not be prepared. Reopen Astra Migration and try again.', 'error');
  } finally {
    workspace.disabled = false;
    options.disabled = false;
    download.disabled = false;
  }
});
