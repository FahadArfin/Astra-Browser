# Astra Migration Companion

Export open windows, tabs, and tab groups from a running desktop Chrome or Edge profile. Add bookmarks, browsing history, an extension inventory, and supported browser preferences as needed.

## Export a profile

1. Switch to the profile you want to export and open `chrome://extensions` or `edge://extensions` in that profile.
2. Turn on **Developer mode**, choose **Load unpacked**, and select this `extensions/companion` folder. [Chrome installation instructions](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world) · [Edge installation instructions](https://learn.microsoft.com/microsoft-edge/extensions/getting-started/extension-sideloading)
3. In the browser’s Extensions menu, select **Astra Migration Companion**. Enter an optional **Source profile label** to identify this export in Astra. Keep **All open windows**, choose individual windows, or select **No windows** to export only additional categories and preferences. Select **Download export** and approve access for the optional categories when the browser asks.
4. In Astra’s import wizard, choose the downloaded `astra-chrome-…json` or `astra-edge-…json` file. Select any exported preferences you want to apply to the destination profile, including **Home page** or **Default zoom**. Repeat for each source profile you want to migrate.

To migrate work and personal profiles, switch profiles using the Chrome or Edge profile menu and open Astra Migration from each profile. Download and import one file per profile. Window selection limits the exported tabs and groups. Optional bookmarks, history, inventory, and preferences apply to the whole source profile.

The JSON file contains personal browsing information. The source browser controls where the download goes. If its Downloads folder syncs or is shared, enable the browser’s prompt to choose where to save each download and select a private local folder. Delete the JSON file once you have verified the import. Removing the extension after use revokes its permissions. Open imported pages in Astra and follow each website’s sign-in flow.

The browser may label the tab-access permission as reading browsing history. The companion uses that permission to read the addresses of open tabs. Reading visited pages from browser history requires selecting **Browsing history** and granting the separate history permission. [Chrome permissions reference](https://developer.chrome.com/docs/extensions/reference/permissions-list)

## Export format and scope

- The version 1 JSON records the source browser, optional `profileName` entered in the companion, window focus, available window geometry, tab order, active, pinned and muted state, and each group’s name, color and collapsed state. Source window, tab and group IDs are specific to the export.
- Bookmark folders retain their nesting. History includes each address’s last visit time in milliseconds since the Unix epoch, up to the latest 5,000 addresses returned by the browser. The extension inventory includes name, ID, version, and enabled state for extensions other than the companion.
- Choose Google, Bing, DuckDuckGo, Brave, or Ecosia to include a `searchEngine` preference. **Keep Astra default** omits the preference. The dropdown uses your manual choice and needs no additional browser permissions.
- Paste your source browser’s home page into **Home page in Astra** to include `homePage`. Leave the field blank to skip it. The same address checks apply as for tabs, bookmarks, and history.
- Select **Default web zoom** to include `defaultZoomFactor` from the profile’s default page zoom. For example, a factor of `1.25` means 125%. The companion reports when the browser’s tab API cannot provide a supported value. This option needs no additional browser permissions.
- HTTP and HTTPS addresses are eligible. Blank tabs and the built-in New Tab pages from Chrome and Edge transfer as Astra’s native New Tab page. The exporter omits private windows, other non-web addresses, URLs containing user information, and URLs with recognized authentication parameters. It shortens unusually long titles and skips overlong addresses to fit Astra’s import limits. The download summary counts the records included in the file, skipped addresses, and selected windows that closed or had no eligible tabs by export time.
- The companion reads each selected category in the export window and creates a local browser download. The extension policy blocks network connections. Authenticated browsing sessions and saved sign-ins require the destination browser’s supported sign-in tools.

## Development checks

Run `node --test` from this directory with Node.js 20 or newer. The tests use synthetic browser API data and check the version 1 JSON fixture consumed by Astra’s importer.
