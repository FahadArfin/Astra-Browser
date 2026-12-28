chrome.action.onClicked.addListener((tab) => {
  const url = new URL(chrome.runtime.getURL('export.html'));
  if (Number.isInteger(tab.windowId)) {
    url.hash = String(tab.windowId);
  }

  // A separate window remains open when a browser permission prompt takes focus.
  chrome.windows.create({ url: url.href, type: 'popup', width: 440, height: 650 }, () => {
    // Consume the browser error without sending potentially sensitive text to the log.
    void chrome.runtime.lastError;
  });
});
