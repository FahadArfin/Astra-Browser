//! Native popup menus for the browser chrome. Positions are client pixels.

use crate::layout::group_title;
use model::{navigation, shortcuts, Action, BookmarkBarMode, RedditCommand, Settings, Tab, Window};
use std::ptr;
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetWindowLongPtrW, GWL_EXSTYLE, HMENU, MF_CHECKED,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN, WS_EX_TOPMOST,
};

mod glyphs;
mod render;

use glyphs::Icon;
pub use render::track_popup;

struct Popup(HMENU);

impl Popup {
    fn new() -> Option<Self> {
        let handle = unsafe { CreatePopupMenu() };
        if handle.is_null() {
            return None;
        }
        Some(Self(handle))
    }

    fn append(&self, flags: u32, id: usize, label: &str) -> bool {
        let wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
        unsafe { AppendMenuW(self.0, flags, id, wide.as_ptr()) != 0 }
    }

    fn attach(&self, label: &str, child: Self) -> bool {
        if !self.append(MF_POPUP, child.0 as usize, label) {
            return false;
        }
        // DestroyMenu on the parent also destroys its attached submenus.
        std::mem::forget(child);
        true
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

struct Menu<'a, T> {
    popup: Popup,
    commands: &'a mut Vec<Command<T>>,
    shortcut: &'a dyn Fn(T) -> Option<String>,
}

struct Command<T> {
    value: T,
    enabled: bool,
    icon: Option<Icon>,
}

impl<T: Copy> Menu<'_, T> {
    fn item(&mut self, label: &str, value: T) {
        self.command(label, value, MF_STRING, None);
    }

    fn when(&mut self, label: &str, value: T, available: bool) {
        self.command(
            label,
            value,
            if available { MF_STRING } else { MF_GRAYED },
            None,
        );
    }

    fn toggle(&mut self, label: &str, value: T, checked: bool) {
        self.toggle_when(label, value, checked, true);
    }

    fn toggle_when(&mut self, label: &str, value: T, checked: bool, available: bool) {
        let state = if checked { MF_CHECKED } else { MF_STRING };
        let availability = if available { MF_STRING } else { MF_GRAYED };
        self.command(label, value, state | availability, None);
    }

    fn command(&mut self, label: &str, value: T, flags: u32, icon: Option<Icon>) {
        let shortcut = (self.shortcut)(value);
        let caption = shortcut.as_ref().map(|key| format!("{label}\t{key}"));
        let id = self.commands.len() + 1;
        if self
            .popup
            .append(flags, id, caption.as_deref().unwrap_or(label))
        {
            self.commands.push(Command {
                value,
                enabled: flags & MF_GRAYED == 0,
                icon,
            });
        }
    }

    fn separator(&self) {
        unsafe { AppendMenuW(self.popup.0, MF_SEPARATOR, 0, ptr::null()) };
    }

    fn submenu(&mut self, label: &str, fill: impl FnOnce(&mut Menu<'_, T>)) {
        let Some(popup) = Popup::new() else { return };
        let first = self.commands.len();
        let mut child = Menu {
            popup,
            commands: self.commands,
            shortcut: self.shortcut,
        };
        fill(&mut child);
        if child.commands.len() > first && !self.popup.attach(label, child.popup) {
            child.commands.truncate(first);
        }
    }
}

#[derive(Clone, Copy)]
enum Placement {
    AtPoint(u32),
    BelowToolbar,
}

fn show<T: Copy>(
    hwnd: HWND,
    anchor: (i32, i32),
    placement: Placement,
    shortcut: impl Fn(T) -> Option<String>,
    icon: impl Fn(T) -> Option<Icon>,
    fill: impl FnOnce(&mut Menu<'_, T>),
) -> Option<T> {
    let mut anchor = POINT {
        x: anchor.0,
        y: anchor.1,
    };
    if unsafe { ClientToScreen(hwnd, &mut anchor) } == 0 {
        return None;
    }
    show_at_screen(hwnd, anchor, placement, shortcut, icon, fill)
}

fn show_at_screen<T: Copy>(
    hwnd: HWND,
    anchor: POINT,
    placement: Placement,
    shortcut: impl Fn(T) -> Option<String>,
    icon: impl Fn(T) -> Option<Icon>,
    fill: impl FnOnce(&mut Menu<'_, T>),
) -> Option<T> {
    let mut commands = Vec::new();
    let mut menu = Menu {
        popup: Popup::new()?,
        commands: &mut commands,
        shortcut: &shortcut,
    };
    fill(&mut menu);
    if menu.commands.is_empty() {
        return None;
    }
    let selected = unsafe {
        render::track(
            hwnd,
            menu.popup.0,
            anchor,
            placement,
            |id, submenu, label| {
                if submenu {
                    return glyphs::submenu(label);
                }
                id.checked_sub(1)
                    .and_then(|index| menu.commands.get(index as usize))
                    .and_then(|command| command.icon.or_else(|| icon(command.value)))
            },
        )
    };
    // USER32 consumes Escape and returns zero when the menu is dismissed.
    let selected = selected.checked_sub(1)?;
    let command = menu.commands.get(selected as usize)?;
    command.enabled.then_some(command.value)
}

pub struct HistoryRow<'a> {
    pub title: &'a str,
    pub icon_tab: Option<u64>,
}

#[derive(Clone, Copy)]
pub enum HistoryChoice {
    Visit(usize),
    Manage,
}

/// The anchor is the lower left of the Back or Forward button in screen pixels.
pub fn history_menu(
    hwnd: HWND,
    anchor: POINT,
    entries: Option<&[HistoryRow<'_>]>,
    back: bool,
    private: bool,
) -> Option<HistoryChoice> {
    use HistoryChoice::{Manage, Visit};
    show_at_screen(
        hwnd,
        anchor,
        Placement::AtPoint(TPM_LEFTALIGN),
        |_| None,
        |choice| match choice {
            Manage => glyphs::action(Action::History),
            Visit(i) => Some(
                entries?
                    .get(i)?
                    .icon_tab
                    .map_or(Icon::Glyph(0xe774), Icon::Site),
            ),
        },
        |menu| {
            if entries.is_none_or(|list| list.is_empty()) {
                let label = match entries {
                    None => "Page history is unavailable",
                    Some(_) if back => "No earlier pages",
                    Some(_) => "No later pages",
                };
                menu.when(label, Visit(0), false);
            }
            for (i, row) in entries.unwrap_or_default().iter().enumerate() {
                // Page titles are literal text, never keyboard accelerators or icon names.
                menu.item(&row.title.replace('&', "&&"), Visit(i));
            }
            menu.separator();
            menu.when("Manage history", Manage, !private);
        },
    )
}

/// Whether the requested tab can enter or leave split view from a browser menu.
pub fn can_split(window: &Window, tab: u64) -> bool {
    if window.split.is_some() && (window.active == tab || window.split == Some(tab)) {
        return true;
    }
    let eligible = window
        .tabs
        .iter()
        .filter(|tab| tab.workspace == window.workspace && navigation::allowed(&tab.url));
    (window.active == tab || eligible.clone().any(|item| item.id == tab))
        && eligible.take(2).count() == 2
}

/// Open the toolbar menu with its right edge aligned to the button.
fn bookmark_bar_choices(menu: &mut Menu<'_, Action>, settings: &Settings) {
    use BookmarkBarMode::{Always, Hidden, NewTabOnly};
    menu.item("Show or hide bookmarks bar", Action::ToggleBookmarkBar);
    menu.separator();
    for (label, mode) in [
        ("&Always", Always),
        ("Only on &new tabs", NewTabOnly),
        ("&Hidden", Hidden),
    ] {
        menu.toggle(
            label,
            Action::SetBookmarkBar(mode),
            settings.bookmark_bar == mode,
        );
    }
}

pub fn bookmark_bar(hwnd: HWND, anchor: (i32, i32), settings: &Settings) -> Option<Action> {
    show(
        hwnd,
        anchor,
        Placement::AtPoint(TPM_LEFTALIGN),
        |action| shortcuts::display(action, settings),
        glyphs::action,
        |menu| bookmark_bar_choices(menu, settings),
    )
}

#[allow(clippy::not_unsafe_ptr_arg_deref)] // HWND is an opaque window handle queried by USER32.
pub fn main_menu(
    hwnd: HWND,
    anchor: (i32, i32),
    w: &Window,
    s: &Settings,
    private: bool,
    reddit_commands: &[(&str, RedditCommand)],
    runtime_update: bool,
) -> Option<Action> {
    use Action::*;

    let active = w.tabs.iter().find(|tab| tab.id == w.active);
    let origin = active
        .map(|tab| navigation::origin(&tab.url))
        .unwrap_or_default();
    let web_page = !origin.is_empty();
    let grouped = active.is_some_and(|tab| tab.group.is_some());
    let zoom = s.page_zoom(&origin);
    let zoom_label = format!("&Zoom\t{:.0}%", zoom * 100.0);
    let topmost = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;

    show(
        hwnd,
        anchor,
        Placement::BelowToolbar,
        |action| shortcuts::display(action, s),
        glyphs::action,
        |menu| {
            menu.item("&New tab", NewTab);
            menu.item("New &window", NewWindow);
            menu.item("New p&rivate window", PrivateWindow);
            menu.separator();

            menu.submenu(&zoom_label, |items| {
                items.when("Zoom &in", ZoomIn, web_page);
                items.when("Zoom &out", ZoomOut, web_page);
                items.when("&Reset to default", ZoomReset, web_page);
                items.separator();
                items.when("&Enlarge image", ImageZoomIn, web_page);
                items.when("&Shrink image", ImageZoomOut, web_page);
                items.when("&Reset image size", ImageZoomReset, web_page);
            });
            menu.separator();

            menu.when("&Bookmarks", Bookmarks, !private);
            menu.when("&History", History, !private);
            menu.item("&Downloads", Downloads);
            menu.toggle_when("Side panel", SidePanel, w.side_panel.is_some(), !private);
            menu.submenu("&Tabs and workspaces", |tabs| {
                tabs.item("&Search tabs…", SearchTabs);
                if !private {
                    tabs.item("Recently &closed…", RecentlyClosed);
                    tabs.item("Sa&ved tab groups…", SavedGroups);
                }
                tabs.when("&Reopen last closed tab, group or window", Reopen, !private);
                tabs.when("Reopen closed &window", ReopenWindow, !private);
                tabs.separator();
                tabs.item("&Workspaces…", Workspace);
                tabs.item("Streaming workspace…", Streaming);
                tabs.when("Add tab to a &group…", Group, active.is_some());
                tabs.when("Remove tab from gr&oup", Ungroup, grouped);
                tabs.when("&Bookmark tab group", BookmarkGroup, grouped && !private);
                tabs.separator();
                tabs.item("&Organize tabs by site…", Organize);
                tabs.item("Find &duplicate tabs…", Duplicates);
            });
            menu.separator();

            menu.when("&Clear browsing data…", ClearData, !private);
            menu.when("Trans&late text…", Translate, !private);
            menu.when("Find in pa&ge…", Find, web_page);
            menu.submenu("&View", |view| {
                view.item("&Full screen", Fullscreen);
                view.toggle_when(
                    "&Split view",
                    Split,
                    w.split.is_some(),
                    can_split(w, w.active),
                );
                view.toggle("&Vertical tabs", Vertical, s.vertical);
                view.toggle_when(
                    "Collapse side&bar",
                    CollapseSidebar,
                    s.collapsed && s.vertical,
                    s.vertical,
                );
                view.toggle("&Compact mode", Compact, s.compact);
                if !private {
                    view.submenu("Bookmarks &bar", |bar| bookmark_bar_choices(bar, s));
                }
                view.toggle("Always on &top", Topmost, topmost);
            });
            menu.submenu("&Page", |page| {
                page.when("P&rint preview…", Print, web_page);
                page.when("Print using s&ystem dialog…", PrintSystemDialog, web_page);
                page.when("Print to &PDF…", PrintToPdf, web_page);
                page.when("&Save page as…", SavePage, web_page);
                page.item("Paste and &go", PasteGo);
                let shareable =
                    active.is_some_and(|tab| navigation::storable_url(&tab.url).is_some());
                page.when("Copy &clean link", CopyClean, shareable);
                page.when("Share with &QR code…", ShareQr, shareable);
                page.when("Open in &default browser", External, web_page);
                page.when(
                    "Install website as app…",
                    InstallSiteApp,
                    !private
                        && active.is_some_and(|tab| {
                            !tab.loading
                                && !tab.failed
                                && navigation::site_app_origin(&tab.url).is_some()
                        }),
                );
                page.when("Play in &native player…", NativePlayer, !private);
                page.when("&Bookmark this page", Bookmark, web_page && !private);
                page.when("&Site information", SiteInfo, web_page);
                page.toggle_when(
                    "&Mute site",
                    MuteSite,
                    s.muted_sites.contains(&origin),
                    web_page,
                );
                page.when("R&eader mode", Reader, web_page);
                page.when("Translate page…", TranslatePage, web_page && !private);
                page.toggle_when(
                    "Offer translation on foreign-language pages",
                    TogglePageTranslationOffers,
                    s.offer_page_translation,
                    !private,
                );
                page.when("Website appearance…", PageAppearance, web_page);
                page.when("Capture screensh&ot…", Screenshot, web_page);
                if !reddit_commands.is_empty() {
                    page.submenu("Reddit navigation", |reddit| {
                        for &(label, command) in reddit_commands {
                            reddit.item(label, Reddit(command));
                        }
                    });
                }
                page.separator();
                // Keep navigation reachable when the toolbar hides buttons to fit.
                page.when("Go bac&k", Back, active.is_some());
                page.when("Go for&ward", Forward, active.is_some());
                page.when("&Home", Home, active.is_some());
                if active.is_some_and(|tab| tab.loading) {
                    page.item("Stop &loading", Stop);
                } else {
                    page.when("Re&load", Reload, web_page);
                }
                page.when("Hard relo&ad", HardReload, web_page);
            });
            menu.submenu("T&ools", |tools| {
                tools.item("&Task manager", TaskManager);
                tools.when("&Developer tools", DevTools, web_page);
                tools.separator();
                tools.item("&Media controls", Media);
                tools.when("Play or p&ause video", PlayPause, web_page);
                tools.when("Playback &statistics", PlaybackStats, web_page);
                tools.when("&Float tab above other windows", Float, web_page);
                tools.when("&Picture-in-picture", Pip, web_page);
                let address = active.map_or("", |t| t.url.as_str());
                let player = model::player::local(address).is_some();
                let supported_player = player || model::player::from_site(address).is_some();
                if !private && model::player::supports_site(address) {
                    tools.toggle_when(
                        "Automatic native player for this site",
                        ToggleAutoNativeSite,
                        s.auto_native_player_for(address),
                        s.auto_native_player && !s.compatibility_mode(address),
                    );
                }
                tools.when(
                    if player {
                        "Return to full website"
                    } else {
                        "Lightweight player…"
                    },
                    LightweightPlayer,
                    supported_player,
                );
                if supported_player {
                    tools.when(
                        "Move video to WebRust2 and &unload tab…",
                        MoveVideoToServo,
                        !private
                            && (player || model::player::focused_website(address).is_some())
                            && w.split.is_none()
                            && active.is_some_and(Tab::can_unload),
                    );
                    tools.when(
                        "Unload video tab…",
                        UnloadTab,
                        w.split.is_none() && active.is_some_and(Tab::can_unload),
                    );
                }
                tools.separator();
                tools.when("&Extensions", Extensions, !private);
                tools.when("Open extension action…", OpenExtensionAction, !private);
                tools.when("Pass&words and autofill…", PasswordManagers, !private);
                tools.separator();
                tools.item("&GPU and memory…", GpuMemory);
                tools.item("Free memory now", FreeMemory);
                tools.toggle("Gaming m&ode", GamingMode, s.gaming_mode);
                tools.toggle("Lean streaming", LeanStreaming, s.lean_streaming);
                tools.toggle(
                    "Compact JavaScript (experimental)",
                    CompactJavascript,
                    s.compact_javascript,
                );
                tools.separator();
                tools.when("Open in WebRust2 (experimental)…", WebRust2, !private);
                tools.when("WebRust2 · Ser&vo MSE window…", WebRust2Mse, !private);
                tools.when(
                    "WebRust2 · MSE AppContainer (experimental)…",
                    WebRust2MseSandboxed,
                    !private,
                );
                tools.when("WebRust2 · Firefo&x Gecko window…", WebRust2Gecko, !private);
            });
            menu.separator();

            menu.when("Pro&files…", Profiles, !private);
            menu.when("Sign in to open sites…", SignIn, !private);
            menu.when("&Import browser data…", Import, !private);
            if !private {
                menu.item("Encrypted s&ync…", EncryptedSync);
            }
            menu.item("&Settings", Settings);
            menu.item("H&elp", Help);
            menu.item(
                if runtime_update {
                    "&About Astra — Update ready…"
                } else {
                    "&About Astra and updates…"
                },
                About,
            );
            menu.separator();
            menu.item("E&xit", Exit);
        },
    )
}

#[derive(Clone, Copy)]
pub enum SelectionCommand {
    Close,
    NewGroup,
    AddToGroup(u64),
    Ungroup,
    MoveWorkspace,
    MoveWindow,
    Bookmark,
}

/// Open bulk commands when the clicked tab is part of an explicit selection.
pub fn tab_selection_menu(
    hwnd: HWND,
    point: (i32, i32),
    window: &Window,
    selected: &[u64],
    private: bool,
) -> Option<SelectionCommand> {
    use SelectionCommand::*;

    let ids: std::collections::HashSet<_> = selected.iter().copied().collect();
    let selected_tabs: Vec<_> = window
        .visible_tabs()
        .filter(|tab| ids.contains(&tab.id))
        .collect();
    let common_group = selected_tabs
        .first()
        .and_then(|tab| tab.group)
        .filter(|&id| selected_tabs.iter().all(|tab| tab.group == Some(id)));
    let noun = if selected.len() == 1 { "tab" } else { "tabs" };
    show(
        hwnd,
        point,
        Placement::AtPoint(TPM_LEFTALIGN),
        |_| None,
        |command| {
            glyphs::action(match command {
                Close => Action::CloseTab,
                NewGroup => Action::NewGroup,
                AddToGroup(_) => Action::Group,
                Ungroup => Action::Ungroup,
                MoveWorkspace => Action::Workspace,
                MoveWindow => Action::Detach,
                Bookmark => Action::Bookmark,
            })
        },
        |menu| {
            menu.item(&format!("&Close {} selected {noun}", selected.len()), Close);
            menu.separator();
            menu.submenu("Move selected tabs to &group", |group| {
                group.item("&New group…", NewGroup);
                let mut destinations = window
                    .groups
                    .iter()
                    .filter(|destination| common_group != Some(destination.id))
                    .peekable();
                if destinations.peek().is_some() {
                    group.separator();
                }
                for destination in destinations {
                    group.command(
                        &literal_label(group_title(destination)),
                        AddToGroup(destination.id),
                        MF_STRING,
                        Some(glyphs::group_dot(&destination.color)),
                    );
                }
            });
            if selected_tabs.iter().any(|tab| tab.group.is_some()) {
                menu.item("Remove selected tabs from gro&up", Ungroup);
            }
            menu.item("Move selected tabs to &workspace…", MoveWorkspace);
            menu.when(
                "Move selected tabs to &new window",
                MoveWindow,
                selected.len() < window.tabs.len(),
            );
            if !private {
                let bookmarkable = selected_tabs
                    .iter()
                    .any(|tab| navigation::storable_url(tab.url.trim()).is_some());
                menu.when("&Bookmark selected tabs…", Bookmark, bookmarkable);
            }
        },
    )
}

/// Open the context menu for the clicked tab.
pub fn tab_menu(
    hwnd: HWND,
    x: i32,
    y: i32,
    tab: &Tab,
    window: &Window,
    preview: bool,
) -> Option<Action> {
    use Action::*;

    let web_page = navigation::allowed(&tab.url);
    let tab_group = tab
        .group
        .and_then(|id| window.groups.iter().find(|group| group.id == id));
    show(
        hwnd,
        (x, y),
        Placement::AtPoint(TPM_LEFTALIGN),
        |_| None,
        glyphs::action,
        |menu| {
            menu.when("&Refresh", Reload, web_page);
            menu.item("&Duplicate tab", Duplicate);
            menu.item("&Close tab", CloseTab);
            menu.separator();
            menu.toggle("&Pin tab", Pin, tab.pinned);
            menu.toggle("&Mute tab", Mute, tab.muted);
            menu.submenu("Move tab to &group", |group| {
                group.item("&New group…", NewGroup);
                let mut destinations = window
                    .groups
                    .iter()
                    .filter(|destination| tab.group != Some(destination.id))
                    .peekable();
                if destinations.peek().is_some() {
                    group.separator();
                }
                for destination in destinations {
                    group.command(
                        &literal_label(group_title(destination)),
                        AddToGroup(destination.id),
                        MF_STRING,
                        Some(glyphs::group_dot(&destination.color)),
                    );
                }
            });
            if let Some(group) = tab_group {
                menu.item("&Edit group…", EditGroup(group.id));
                menu.item("Remove tab from gro&up", Ungroup);
                let label = if group.collapsed {
                    "E&xpand group"
                } else {
                    "Co&llapse group"
                };
                menu.item(label, ToggleGroup(group.id));
            }
            if preview {
                menu.separator();
                menu.item("Show pr&eview", PreviewTab);
            }
        },
    )
}

fn literal_label(text: &str) -> String {
    const MAX_CHARS: usize = 96;
    let mut chars = text
        .chars()
        .filter(|c| !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c });
    let mut label: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    let label = label.trim();
    if label.is_empty() {
        "Untitled".to_owned()
    } else {
        label.replace('&', "&&")
    }
}

/// Return the original list index selected by the user.
pub fn choose(hwnd: HWND, x: i32, y: i32, items: &[String]) -> Option<usize> {
    show(
        hwnd,
        (x, y),
        Placement::AtPoint(TPM_LEFTALIGN),
        |_| None,
        |_| None,
        |menu| {
            for (index, item) in items.iter().enumerate() {
                menu.item(&literal_label(item), index);
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{can_split, literal_label};
    use model::Session;

    #[test]
    fn dynamic_labels_cannot_supply_mnemonics_or_shortcuts() {
        assert_eq!(
            literal_label("Cats & Dogs\tCtrl+Q\0\u{202e}"),
            "Cats && Dogs Ctrl+Q"
        );
        assert_eq!(literal_label(" \0\n\u{2066}"), "Untitled");
        assert_eq!(
            literal_label(&"ä".repeat(97)),
            format!("{}…", "ä".repeat(96))
        );
    }

    #[test]
    fn split_uses_two_web_pages_in_the_current_workspace() {
        let mut session = Session::default();
        let wid = session.new_window("https://one.invalid/".into());
        let first = session.window(wid).unwrap().active;
        let second = session.new_tab(wid, "https://two.invalid/".into(), false);
        session.move_to_workspace(second, "Other".into());
        let blank = session.new_tab(wid, String::new(), true);
        assert!(!can_split(session.window(wid).unwrap(), blank));
        assert!(!can_split(session.window(wid).unwrap(), second));

        session.move_to_workspace(second, String::new());
        assert!(can_split(session.window(wid).unwrap(), blank));
        assert!(can_split(session.window(wid).unwrap(), first));
        session.select(first);
        session.toggle_split(wid, second);
        session.tab_mut(second).unwrap().url.clear();
        assert!(can_split(session.window(wid).unwrap(), first));
        assert!(can_split(session.window(wid).unwrap(), second));
    }
}
